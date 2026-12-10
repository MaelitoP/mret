# Processes: fork, exec, exit

A process is a running program: its memory and the state of its registers. The kernel creates processes, lets one turn into another program, lets one duplicate itself, and takes back the memory when one ends.

In mret a `Process` is small (`src/process.rs`):

```rust
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
    is_shell: bool,
}
```

The frame is the process’s registers while it isn’t running. A process that has never run and one that was interrupted look the same to the kernel. Both are a frame to restore.

## Lifecycle

```mermaid
flowchart LR
    new["Created by kmain or fork"] --> ready["Ready"]
    ready -->|"A hart picks it"| running["Running"]
    running -->|"Timer tick or yield"| ready
    running -->|"exec"| running
    running -->|"exit or fatal fault"| gone["Freed"]
```

There is no sleeping state. Every process in the table is either running on a hart or ready to.

`kmain` creates the first two processes from the file `user`. After they exit, there is one process, which runs the shell or whatever the shell replaced itself with, plus any children that program forks.

## exec

`exec` replaces the calling process’s program with another file’s. It doesn’t change the process in place. It builds a second `Process` with a fresh address space, loads the new program into it, and only then swaps it into the old one’s slot.

| Step | If it fails |
|---|---|
| Copy the file name from user memory | Return `BadAddress` |
| Look the file up | Return `NotFound` or `Io` |
| Build a new address space and load the file | Free the partial address space; return the error |
| Swap the new process into the slot | Can’t fail |
| Free the old process | Can’t fail |

A process is always entirely the old program or entirely the new one. When `exec` fails, the caller still has its memory and its registers, and gets the error in `a0`.

The new address space needs the kernel’s mappings. The kernel’s own address space is a local variable of `kmain` that the trap handler can’t reach, so `exec` copies the root table of the calling process and clears the user entry. Every process root holds the same kernel entries, so the result is the same.

## fork

`fork` creates a child that runs the same program from the same point, with a copy of the parent’s memory.

Copying every page would be wasteful. Most programs call `exec` right after `fork` and throw the copy away. So `fork` copies no page at all. It copies the page tables and makes both processes share the pages.

| Kind of page | Parent’s entry after `fork` | Child’s entry |
|---|---|---|
| Read-only or executable | Unchanged | Same as the parent’s |
| Writable | W cleared, copy-on-write bit set | Same as the parent’s |
| Not allocated yet | None | None |

For each shared page, the allocator’s owner count goes up by one. After the walk, neither process can write a page they share.

The copy-on-write marker is bit 8 of the entry, one of two bits the hart ignores and leaves to software (`memory/src/paging.rs`).

```rust
fn copy_on_write(self) -> Self {
    if self.0 & (PTE_WRITE | PTE_COPY_ON_WRITE) == 0 {
        return self;
    }
    Self(self.0 & !PTE_WRITE | PTE_COPY_ON_WRITE)
}
```

The child’s frame is the parent’s with 0 in `a0`. Both return from the same `ecall`. The parent gets the child’s number plus one, since 0 is a valid process number and also what the child sees.

## Copy on write

The first store to a shared page raises a page fault. The fault handler finds the copy-on-write bit and calls `unshare`.

```rust
unsafe fn unshare(pages: &mut page::Allocator, slot: NonNull<Entry>) -> Result<(), OutOfMemory> {
    let leaf = unsafe { slot.read() };
    let page = leaf.page();
    if !pages.is_shared(page) {
        unsafe { slot.write(leaf.writable_at(page)) };
        return Ok(());
    }
    let copy = pages.alloc().ok_or(OutOfMemory)?;
    unsafe {
        copy.copy_from_nonoverlapping(page, PAGE_SIZE);
        slot.write(leaf.writable_at(copy));
        pages.free(page);
    }
    Ok(())
}
```

If another process still owns the page, the writer gets a private copy and gives up its share of the original. If the writer is the last owner, the entry just becomes writable again and nothing is copied.

Then the hart runs the store again, and it succeeds.

The `fork` program on the disk checks this from user space. The child writes 2 to a static and reads 2 back. The parent waits for the child to be gone and still reads 1.

```text
> fork
process 1 forked process 0
child wrote 2 and reads 2
process 0 killed: store page fault at 0x40000120, sepc 0x40000244: bad address
process 0 returned every page it took but the ones still shared
parent still reads 1
process 1 exited with status 0
```

The child ends by storing to its own code, on purpose. That page is read-only without the copy-on-write bit, so the kernel ends the process.

## exit and freeing

A process ends when it calls `exit` or takes a fault the kernel can’t resolve. Either way the kernel takes it out of the scheduler’s table and frees its address space.

`AddressSpace::free` walks the user part of the tables. It gives up each user page, then each table, then the root. It never looks at the kernel entries of the root, so it can’t reach the tables every process shares.

A shared page only goes back to the free list when its last owner gives it up. A parent and child may exit in either order.

The kernel must not free an address space a hart is still using. The scheduler switches `satp` to the next process first, which also flushes the TLB, and only then hands the dead process back to be freed. `free` panics if `satp` still holds the space.

Each address space counts the pages it takes. After the walk, the kernel compares three numbers and prints a verdict.

| Verdict printed | Meaning |
|---|---|
| `returned every page it took` | The walk freed as many pages as the space counted, and all went back to the list |
| `returned every page it took but the ones still shared` | Same, but some pages still have another owner |
| `did not return every page it took` | The counts disagree; a kernel bug |

The boot test checks these lines, so a leak in the kernel fails CI.

## When the last process exits

With no process left, no hart has anything to run. The kernel loads the shell into the slot of the process that just exited, the same way `exec` would.

If the process that exited was the shell itself, or the shell can’t be loaded, the kernel powers QEMU off. A shell that crashes ends the run and isn’t restarted in a loop.

## Trade-offs

- **No `wait`.** A parent can’t wait for a particular child or read its exit status. The demos loop on `yield` until no other process exists. A real `wait` needs a parent link and a sleeping state.
- **`Process::free` is a method.** Rust’s `Drop` would be the natural place to release pages, but freeing needs the page allocator, which is behind a lock the caller often already holds. A process dropped without `free` leaks its pages silently.
- **Shared read-only pages.** After `fork`, code pages are shared for good with no copying, which is the main saving. The file’s pages aren’t shared between unrelated processes running the same program, though. Linux shares those through the page cache.
- **Eight processes.** The table is a fixed array in a static. A `Process` is about 500 bytes, and a `Vec` of them couldn’t grow past the one page the heap serves.
- **A fatal fault kills, but other exceptions panic.** A page fault ends the process. An illegal instruction or a breakpoint from user code still panics the kernel. Linux turns each into a signal for the process.

## References

- The xv6 book introduces `fork` and `exec` in chapter 1 and leaves copy-on-write as a lab exercise, which describes the mechanism well. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [MIT 6.1810 copy-on-write lab](https://pdos.csail.mit.edu/6.1810/2025/labs/cow.html)
- *Operating Systems: Three Easy Pieces* explains why Unix splits process creation into `fork` and `exec`. [Interlude: Process API](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-api.pdf)
- A paper from Microsoft Research argues that `fork` has aged badly. It’s a useful counterpoint. [A fork() in the road](https://www.microsoft.com/en-us/research/uploads/prod/2019/04/fork-hotos19.pdf)
- The privileged specification reserves two bits of each page table entry for supervisor software. [Supervisor-level ISA](https://docs.riscv.org/reference/isa/priv/supervisor.html)
