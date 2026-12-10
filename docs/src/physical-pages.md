# Physical pages

Once `kmain` reads the RAM range from the device tree, it can set up the page allocator. The allocator manages RAM after the kernel image, reserving space for its own metadata and skipping pages that overlap the device tree blob.

`page::Allocator` hands out 4 KiB pages to the page tables, processes, and heap. It lives in `memory/src/page.rs`.

## Free list

The allocator stores the next pointer in the first word of each free page. It keeps the head of the list, a count of free pages, and the bounds of the managed range.

```mermaid
flowchart LR
    head["head"] --> a["Page at 0x8012_0000"]
    a -->|"next"| b["Page at 0x8012_1000"]
    b -->|"next"| c["Page at 0x8012_2000"]
    c -->|"next"| none["None"]
```

`Allocator::new` walks the range from high addresses to low and pushes each available page onto the list. The first allocations come back in ascending address order. Once pages start coming back, the most recently freed page is the first one reused.

Popping or pushing a page takes constant time. `alloc` also zeros the page before returning it. That keeps old process data out of new allocations and gives new page tables a full page of invalid entries.

```rust
struct FreePage {
    next: Option<NonNull<FreePage>>,
}

pub fn alloc(&mut self) -> Option<NonNull<u8>> {
    let page = self.head?;
    unsafe {
        self.head = page.read().next;
        page.cast::<u8>().write_bytes(0, PAGE_SIZE);
    }
    self.free_count -= 1;
    let page = page.cast();
    self.owner_counts[self.index(page)] = 1;
    Some(page)
}
```

## Owner counts

After a copy-on-write `fork`, two processes can reference the same physical page. The allocator keeps an owner count so the page stays allocated until the last owner releases it.

| Operation | Effect on the count |
|---|---|
| `alloc` | Sets it to 1 |
| `add_owner` | Increments it |
| `free` | Decrements it and puts the page back on the list if it reaches zero |

The count lives outside the page so its owners can use all 4 KiB. `Allocator::new` reserves space for the counts at the start of free RAM. Each count takes one byte. With 128 MiB of RAM, the array takes eight pages.

```rust
pub unsafe fn free(&mut self, page: NonNull<u8>) {
    let count = &mut self.owner_counts[self.index(page)];
    assert!(*count > 0, "free of a free page");
    *count -= 1;
    if *count == 0 {
        unsafe { self.push(page) };
    }
}
```

A page on the free list already has a count of zero. Calling `free` on it again trips the assertion.

## Global allocator

The heap, system calls, and page fault handler share one allocator behind a spinlock. The static in `src/page.rs` starts empty. `kmain` replaces it after `probe` returns the RAM range.

```rust
pub static ALLOCATOR: SpinLock<Allocator> = SpinLock::new(Allocator::empty());
```

The functions that build page tables or load programs take an `&mut Allocator` borrowed from the lock guard. Host tests can call the same functions with an allocator backed by a buffer.

When a process exits, the kernel compares `free_count` with the count from before the process was created and prints whether they match.

## Trade-offs

- **One page at a time.** The free list can hand out individual pages, but it can’t guarantee a contiguous run. The linker reserves space for the stacks, and the heap caps allocations at 4 KiB. Linux’s buddy allocator can merge adjacent free blocks to satisfy larger requests.
- **Zeroing on allocation.** Every allocation writes 4 KiB, even if the caller is about to overwrite it. Zeroing on `free` would move that cost and still leave the free-list pointer to clear on the next allocation. Linux zeroes pages for userspace and lets kernel callers request zeroed pages when they need them.
- **One byte per page.** The count tops out at 255, which is enough for mret’s limit of eight processes. Linux’s `struct page` stores reference counts alongside other page metadata.
- **One lock for all harts.** Every allocation goes through the same spinlock. Linux uses per-CPU page caches to reduce contention on the shared allocator.

## References

- xv6’s page tables chapter covers physical memory allocation. Its free list also stores links in the pages themselves. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/kalloc.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/kalloc.c)
- I started with Stephen Marz’s page allocator, which tracks pages in a descriptor array. [The Adventures of OS, chapter 3](https://osblog.stephenmarz.com/ch3.html)
- The Linux documentation covers the buddy allocator and `struct page`. [Linux memory management: physical memory](https://docs.kernel.org/mm/physical_memory.html)
