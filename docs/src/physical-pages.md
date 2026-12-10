# Physical pages

Once the kernel knows where RAM ends, everything between the end of its image and the end of RAM is free. Page tables, process memory, and the heap all need pieces of it.

`page::Allocator` hands that range out one 4 KiB page at a time. It lives in the `memory` crate (`memory/src/page.rs`).

## Free list

The allocator keeps free pages on a linked list. A free page holds nothing of value, so the link goes in the page itself: the first word of each free page is the address of the next one.

```mermaid
flowchart LR
    head["head"] --> a["Page at 0x8012_0000"]
    a -->|"next"| b["Page at 0x8012_1000"]
    b -->|"next"| c["Page at 0x8012_2000"]
    c -->|"next"| none["None"]
```

The allocator itself stores the head, the number of free pages, and the bounds of the range. `alloc` pops the head and `free` pushes a page back, so both take constant time and the page freed last is handed out next.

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

`alloc` zeroes every page it returns. A page that goes to a process must not carry another process’s data, and a page that becomes a page table must start with every entry invalid.

`Allocator::new` pushes the pages from the top of the range down, so the first allocations come out in ascending order. It skips the pages that overlap the device tree blob.

## Owner counts

Copy-on-write `fork` lets two processes share a page until one of them writes to it. The page can only go back to the list when the last process lets go, so the allocator counts owners.

| Operation | Effect on the count |
|---|---|
| `alloc` | Set to 1 |
| `add_owner` | Plus 1 |
| `free` | Minus 1; at 0 the page goes back on the list |

A page on the list has a count of 0, and `free` panics when it finds one. That catches a page freed twice.

The counts can’t live in the pages they describe. An allocated page belongs entirely to its owner, and a free page is about to be zeroed. They’re a separate array of one byte per page, which `Allocator::new` carves out of the first pages of free RAM. With 128 MiB, the array takes 8 pages.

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

## Global allocator

The kernel has one instance, `page::ALLOCATOR`, behind a spinlock (`src/page.rs`). The heap, the system calls, and the page fault handler all reach it there.

```rust
pub static ALLOCATOR: SpinLock<Allocator> = SpinLock::new(Allocator::empty());
```

A static is built at compile time, and the allocator needs the end of RAM, which only the device tree knows. So the static starts empty and `kmain` replaces it once `probe` has returned.

The functions that build page tables or load programs take the allocator as `&mut Allocator`, borrowed from the lock’s guard. The tests on the host give them an allocator built over an ordinary buffer.

The allocator also keeps `free_count`, the number of pages on the list. When a process exits, the kernel compares the count with the one from before the process was created and prints whether every page came back.

## Trade-offs

- **One page at a time.** The list can’t return two adjacent pages, so nothing in the kernel can ask for a contiguous range. That is why the stacks are reserved by the linker script and why the heap refuses requests above 4 KiB. Linux uses a buddy allocator, which merges free neighbors into blocks of 2, 4, 8 pages and up.
- **Zeroing on `alloc`.** Every allocation costs a 4 KiB write, even when the caller overwrites the page right after. Zeroing on `free` would cost the same and leave the link word to clear. Linux zeroes user pages on demand and hands kernel callers dirty ones unless they ask.
- **A byte per page.** The count caps at 255 owners, and mret runs at most 8 processes. The array is 1/4096 of RAM. Linux keeps a 64-byte `struct page` for every page, which holds the count along with much else.
- **One lock.** Every hart allocates through the same lock. Linux keeps a small per-CPU cache of pages in front of the shared lists.

## References

- The xv6 book describes the same free-list allocator in the chapter on page tables, under “Physical memory allocation”. [xv6: a simple, Unix-like teaching operating system](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/kalloc.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/kalloc.c)
- I followed Stephen Marz’s chapter on page-grained allocation, which uses a descriptor array where mret uses a list. [The Adventures of OS, chapter 3](https://osblog.stephenmarz.com/ch3.html)
- The Linux documentation covers the buddy allocator and `struct page`. [Linux memory management: physical memory](https://docs.kernel.org/mm/physical_memory.html)
