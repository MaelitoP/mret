# Processes

A `Process` holds an address space and the registers the kernel restores when it runs the process. A saved `TrapFrame` is enough to start a new program or resume one that was interrupted.

From `src/process.rs`

```rust
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
    is_shell: bool,
}
```

## Lifecycle

```mermaid
flowchart LR
    new["Created by kmain or fork"] --> ready["Ready"]
    ready -->|"Scheduled"| running["Running"]
    running -->|"Timer tick or yield"| ready
    running -->|"exec"| running
    running -->|"exit or fatal page fault"| gone["Freed"]
```

Every process in the table is either ready to run or running on a hart.

`kmain` starts two copies of `user`. When the last one exits, the kernel starts the shell. From there, `exec` can replace the shell with another program, and `fork` can add processes to the table.

## `exec`

`exec` loads a new program into a fresh address space, then swaps it into the caller’s slot. The old program stays in place until the new one is ready.

| Step | If it fails |
|---|---|
| Copy the filename from user memory | Return `BadAddress` |
| Look up the file | Return `NotFound` or `Io` |
| Create an address space and load the ELF file | Free the partial address space and return the error |
| Replace the process in its slot | The new program is ready to run |
| Free the old address space | Release its user pages and page tables |

If loading fails, the caller resumes with its old address space and gets the error in `a0`.

The new address space also needs the kernel mappings. The kernel’s own root table is local to `kmain`, so `exec` copies the caller’s root table and clears its user entry. All process roots have the same kernel entries.

## `fork`

`fork` makes a child that resumes at the same point as the parent. It copies the page tables and shares the physical pages. Writable pages become read-only in both processes until one tries to write to them.

| Page | Parent after `fork` | Child |
|---|---|---|
| Read-only or executable | Unchanged | Same mapping |
| Writable | Write bit cleared, copy-on-write bit set | Same mapping |
| Still unallocated | No mapping | No mapping |

The allocator adds an owner for each page mapped into the child. The copy-on-write flag uses bit 8 of the page table entry, one of two bits RISC-V leaves to supervisor software.

From `memory/src/paging.rs`

```rust
fn copy_on_write(self) -> Self {
    if self.0 & (PTE_WRITE | PTE_COPY_ON_WRITE) == 0 {
        return self;
    }
    Self(self.0 & !PTE_WRITE | PTE_COPY_ON_WRITE)
}
```

Both processes return from the same `ecall`. The child gets `0` in `a0`. The parent gets the child’s process number plus one, leaving `0` available to mark the child’s return even when the child occupies slot zero.

## Copy on write

A store to a copy-on-write page faults. The handler checks the flag and calls `unshare`. If the page still has another owner, `unshare` copies it, points the writer’s entry at the copy, and releases the writer’s share of the original. If the writer is the last owner, it just makes the existing mapping writable.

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

The hart then retries the store. The `fork` demo shows both cases the kernel cares about. The child writes `2` to a static and the parent still reads `1`. The child also deliberately writes to its own code. That page has no copy-on-write flag, so the kernel kills the child.

```text
> fork
process 1 forked process 0
child wrote 2 and reads 2
process 0 killed: store page fault at 0x40000120, sepc 0x40000244: bad address
process 0 returned every page it took but the ones still shared
parent still reads 1
process 1 exited with status 0
```

## `exit` and cleanup

When a process calls `exit` or takes a page fault the kernel can’t resolve, the scheduler removes it from the table. Before freeing the old address space, the hart switches `satp` and flushes its TLB. `AddressSpace::free` checks that `satp` no longer points at the space it’s about to free.

`AddressSpace::free` walks the user mappings, releases their pages, then frees the user page tables and the root. It skips the shared kernel entries. A shared user page returns to the allocator when its last owner releases it, so the parent and child can exit in either order.

The kernel compares the address space’s page count with how many pages the walk released and how many went back to the free list.

| Console output | Meaning |
|---|---|
| `returned every page it took` | All accounted-for pages went back to the allocator |
| `returned every page it took but the ones still shared` | All pages were accounted for, and some still have another owner |
| `did not return every page it took` | The counts disagree |

The boot test checks this output in CI.

## When the last process exits

The kernel loads the shell into the slot that just became free. If the last process was the shell itself, or if loading the shell fails, the kernel powers off QEMU. A shell crash therefore ends the run.

## Trade-offs

- **No `wait`.** The demos call `yield` in a loop until they’re the only process left. Waiting for a particular child and collecting its exit status would require tracking parent-child relationships and adding a sleeping state.
- **Explicit cleanup.** `Process::free` takes the page allocator from the caller. Using `Drop` to acquire the allocator lock could deadlock when the caller already holds it. Dropping a `Process` without calling `free` leaks its pages.
- **Code sharing after `fork`.** Parent and child keep sharing read-only code pages. Two independent loads of the same program get separate copies. Linux shares file-backed pages through the page cache.
- **Eight process slots.** The table is a static array. A `Process` takes about 500 bytes, and the heap caps a `Vec`’s backing allocation at one 4 KiB page.
- **User exceptions.** An unresolved page fault kills the process. An illegal instruction or breakpoint from user code still panics the kernel. Linux delivers signals for these exceptions.

## References

- The xv6 book introduces `fork` and `exec` in chapter 1. The accompanying lab walks through copy-on-write. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [MIT 6.1810 copy-on-write lab](https://pdos.csail.mit.edu/6.1810/2025/labs/cow.html)
- *Operating Systems: Three Easy Pieces* explains why Unix splits process creation into `fork` and `exec`. [Interlude: Process API](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-api.pdf)
- The Microsoft Research paper argues for moving away from `fork`. [A fork() in the road](https://www.microsoft.com/en-us/research/uploads/prod/2019/04/fork-hotos19.pdf)
- The RISC-V privileged specification defines the page table bits available to supervisor software. [Supervisor-level ISA](https://docs.riscv.org/reference/isa/priv/supervisor.html)
