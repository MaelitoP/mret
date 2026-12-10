# Kernel heap

The page allocator only deals in 4 KiB pages. Most of what the kernel wants to allocate is much smaller: a process descriptor, a buffer, a vector of a few entries.

`src/heap.rs` registers a `#[global_allocator]`. That links Rust’s `alloc` crate, so kernel code can use `Box` and `Vec`. The heap takes whole pages from the page allocator and cuts them into blocks.

## Size classes

The heap has 10 classes of blocks, each twice the size of the previous one.

| Class | 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Block size in bytes | 8 | 16 | 32 | 64 | 128 | 256 | 512 | 1024 | 2048 | 4096 |

The smallest block is 8 bytes because a free block has to hold a pointer to the next one. A request goes to the class that fits the larger of its size and its alignment, rounded up to a power of two.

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

Each class has its own free list, threaded through the free blocks the same way the page allocator threads its list through free pages.

## Allocating and freeing

```mermaid
flowchart TD
    request["alloc(layout)"] --> fits{"Fits in a page?"}
    fits -->|"No"| null["Return null"]
    fits -->|"Yes"| empty{"Class list empty?"}
    empty -->|"No"| pop["Pop a block"]
    empty -->|"Yes"| page["Take a page and carve it into blocks"]
    page --> pop
```

When a class runs out, the heap takes one page and carves it into blocks of that class. Pages are aligned to 4096 bytes, so every block ends up aligned to its own size. That covers any alignment up to the block size without storing a header.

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

`dealloc` gets the layout back from the caller, so it recomputes the class and pushes the block on that list. The heap stores nothing per allocation.

## Limits

| Situation | Result |
|---|---|
| Request above 4 KiB, in size or alignment | Null pointer |
| No page left | Null pointer |
| Null pointer returned to `Box::new` or `Vec::push` | Panic through `handle_alloc_error` |
| Null pointer returned to `Vec::try_reserve` | An `Err` the caller can handle |

A `Vec` in the kernel can never grow past 4096 bytes. One of `kmain`’s demos checks that a `try_reserve_exact` of one page plus a byte fails.

Pages never go back to the page allocator, and a block never changes class. Memory freed in the 64-byte class is only reused for 64-byte requests.

## Trade-offs

- **Wasted space.** Rounding up to a power of two wastes up to half of each block. A 65-byte request takes 128 bytes. Linux’s slab allocator adds classes between the powers of two and dedicated caches for common structs.
- **No large allocations.** The limit follows from the page allocator, which can’t return adjacent pages. Linux has `vmalloc`, which maps scattered pages at contiguous virtual addresses.
- **Pages kept forever.** A burst of allocations in one class leaves that class holding its pages for good. Returning a page would mean finding out that all its blocks are free, which needs a count per page. The kernel’s allocations are few and long-lived, so I left it out.
- **One lock.** The heap’s lock is held across a refill, which takes the page allocator’s lock inside it. The order is always heap first, then pages.

## References

- The Rust documentation defines what a global allocator must guarantee. [`GlobalAlloc`](https://doc.rust-lang.org/core/alloc/trait.GlobalAlloc.html) · [`handle_alloc_error`](https://doc.rust-lang.org/alloc/alloc/fn.handle_alloc_error.html)
- Philipp Oppermann walks through bump, linked-list, and fixed-size block allocators for a Rust kernel. The last one is close to this heap. [Writing an OS in Rust: Allocator Designs](https://os.phil-opp.com/allocator-designs/)
- Jeff Bonwick’s paper introduced the slab allocator that Linux’s is descended from. [The Slab Allocator: An Object-Caching Kernel Memory Allocator](https://www.usenix.org/legacy/publications/library/proceedings/bos94/bonwick.html)
