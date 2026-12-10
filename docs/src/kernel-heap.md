# Kernel heap

The page allocator hands out 4 KiB pages. The kernel often needs less than that for a process descriptor, a small buffer, or a few entries in a `Vec`.

The heap in `src/heap.rs` splits pages into smaller blocks. It’s registered as Rust’s `#[global_allocator]`, so kernel code can use `Box` and `Vec` from `alloc`.

## Size classes

The heap has ten size classes. Each block is twice the size of the one in the previous class.

| Class | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Block size in bytes | 8 | 16 | 32 | 64 | 128 | 256 | 512 | 1024 | 2048 | 4096 |

The allocator takes the larger of the requested size and alignment, then rounds up to a power of two. The minimum is 8 bytes, enough for a free block to hold a pointer to the next one.

```rust
fn class_of(layout: Layout) -> Option<usize> {
    let needed = layout.size().max(layout.align());
    if needed > PAGE_SIZE {
        return None;
    }
    let block_size = needed.next_power_of_two().max(MIN_BLOCK_SIZE);
    Some((block_size.ilog2() - MIN_BLOCK_SIZE.ilog2()) as usize)
}
```

Each class has its own free list. Like the page allocator, the heap stores the links in the free memory itself.

## Allocating and freeing

```mermaid
flowchart TD
    request["alloc(layout)"] --> fits{"Size and alignment fit in one page?"}
    fits -->|"No"| null["Return null"]
    fits -->|"Yes"| empty{"Free list empty?"}
    empty -->|"No"| pop["Take a block from the list"]
    empty -->|"Yes"| page{"Page available?"}
    page -->|"No"| null
    page -->|"Yes"| refill["Split the page into blocks"]
    refill --> pop
```

When a free list is empty, the heap takes a page and splits it into blocks for that class. The page starts on a 4 KiB boundary, and each block size divides 4 KiB evenly. That gives every block an address aligned to its own size.

```rust
unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    let Some(class) = class_of(layout) else {
        return ptr::null_mut();
    };
    let mut free_lists = self.free_lists.lock();
    if free_lists.heads[class].is_none() {
        let Some(page) = page::ALLOCATOR.lock().alloc() else {
            return ptr::null_mut();
        };
        unsafe { free_lists.carve(class, page) };
    }
    free_lists.pop(class).expect("a refilled list is not empty").as_ptr().cast()
}
```

The caller passes the original `Layout` to `dealloc`. The heap uses it to find the class and puts the block back on that list. Allocated blocks need no header.

## Limits

| Situation | Result |
|---|---|
| Size or alignment exceeds 4 KiB | The allocator returns null |
| The class needs a refill and the page allocator is out of pages | The allocator returns null |
| An allocation fails in `Box::new` or `Vec::push` | The failure goes through `handle_alloc_error` |
| An allocation fails in `Vec::try_reserve` | The caller gets an `Err` |

A heap-backed `Vec` can use at most one page for its buffer. One of the demos in `kmain` calls `try_reserve_exact` for 4097 bytes and checks that it fails.

## Trade-offs

- **Rounding.** A 65-byte request takes a 128-byte block. Linux’s slab allocator uses additional size classes between powers of two and dedicated caches for common types.
- **One page per allocation.** The page allocator hands out individual pages, so the heap caps each allocation at 4 KiB. Linux’s `vmalloc` can map separate physical pages into one contiguous virtual range.
- **Pages stay with their class.** A burst of small allocations can leave a class holding pages it rarely uses again. To return a page, the heap would need to track when all its blocks are free. The kernel makes few allocations, and most are long-lived, so I left that out.
- **One heap lock.** All classes share a lock. A refill takes the page allocator’s lock while holding it, so the order is always heap first, then pages.

## References

- Rust documents the global allocator contract and how allocation failures are handled. [`GlobalAlloc`](https://doc.rust-lang.org/core/alloc/trait.GlobalAlloc.html) · [`handle_alloc_error`](https://doc.rust-lang.org/alloc/alloc/fn.handle_alloc_error.html)
- Philipp Oppermann walks through three allocator designs for a Rust kernel. The fixed-size block allocator is close to this one. [Writing an OS in Rust: Allocator Designs](https://os.phil-opp.com/allocator-designs/)
- Jeff Bonwick’s paper introduces the slab allocator. [The Slab Allocator: An Object-Caching Kernel Memory Allocator](https://www.usenix.org/legacy/publications/library/proceedings/bos94/bonwick.html)
