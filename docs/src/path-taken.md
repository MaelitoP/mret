# The path taken

I built mret one step at a time, one commit per step. The first half follows Stephen Marz’s course, *The Adventures of OS*, with changes where I wanted to try something else. The second half goes past it.

The other chapters describe the kernel as it is now. This one lists the steps in the order they happened.

## Foundations

| Step | Course chapter | Covered in |
|---|---|---|
| Boot from M-mode into S-mode | 1 | [Boot](boot.md) |
| UART output, then interrupt-driven input | 2 | [Timer and interrupts](timer-and-interrupts.md) |
| Physical page allocator | 3 | [Physical pages](physical-pages.md) |
| Sv39 page tables with an identity mapping | 3 | [Virtual memory](virtual-memory.md) |
| Traps and exceptions in S-mode | 4 | [Traps](traps.md) |
| PLIC, and a timer through Sstc | 5 | [Timer and interrupts](timer-and-interrupts.md) |
| First user-mode code and the `ecall` back | 6–7 | [Traps](traps.md) |
| Trap stack and a guard page under the kernel stack | | [Memory map](memory-map.md) |
| Interrupt-masking lock | | [Several harts](several-harts.md) |
| Kernel heap | | [Kernel heap](kernel-heap.md) |
| Device tree parsing | | [Device tree](device-tree.md) |

The main departure from the course is the privilege mode. Marz’s kernel does most of its work in machine mode. I moved to supervisor mode in the first step and used Sstc so the timer wouldn’t need a machine-mode handler.

## Processes

| Step | Course chapter | Covered in |
|---|---|---|
| A `Process` with its own address space | 6–8 | [Virtual memory](virtual-memory.md) |
| Context switch and a round-robin scheduler | 8 | [Scheduler](scheduler.md) |
| System call table with checked copies from user memory | 7 | [System calls](system-calls.md) |
| ELF loader for a program embedded in the kernel | | [User mode](user-mode.md) |
| Freeing a process’s memory on exit | | [Processes](processes.md) |

## Storage

| Step | Course chapter | Covered in |
|---|---|---|
| VirtIO block driver | 9 | [VirtIO block device](virtio-block.md) |
| Read-only filesystem | 10 | [Filesystem](filesystem.md) |
| `exec` from disk | 11 | [Processes](processes.md) |

Until this point the user program was bytes inside the kernel image. With `exec` from disk, the kernel image holds no user code at all.

## Past the course

| Step | Covered in |
|---|---|
| Input buffer, `read`, and a shell | [User mode](user-mode.md) |
| Page faults from user mode: lazy stack and `.bss` | [User mode](user-mode.md) |
| Copy-on-write `fork` | [Processes](processes.md) |
| Starting the other harts, with per-hart stacks and a real spinlock | [Several harts](several-harts.md) |
| Processes on every hart | [Scheduler](scheduler.md) |
| An interrupt between harts to wake an idle one | [Several harts](several-harts.md) |
| Moving the kernel to the upper half | [Virtual memory](virtual-memory.md) |

The upper-half move came last and touched the most. Until then the kernel was identity-mapped at `0x8000_0000` and user programs had to fit around it. Doing it earlier would have been cheaper.

## Tests, along the way

| Step | Covered in |
|---|---|
| CI with formatting, Clippy, and both builds | [Testing](testing.md) |
| Boot test comparing the console output | [Testing](testing.md) |
| Boot variants that must panic | [Testing](testing.md) |
| Host unit tests for the hardware-free crates | [Testing](testing.md) |
| In-kernel benchmarks under instruction counting | [Testing](testing.md) |
| Size budgets | [Testing](testing.md) |

The boot test went in right after the first user-mode code. Every later step changed the expected output in the same commit, which made each step’s effect visible in review.

## What isn’t there

The same gaps come up across the chapters. Most trace back to one decision: a single kernel stack per hart, which means nothing can sleep inside the kernel.

| Missing | Blocked by |
|---|---|
| Blocking `read`, `wait`, sleeping locks | No way to suspend a process mid-system-call |
| Asynchronous disk I/O | Same |
| Threads | No TLB shootdown |
| Files a process can open | No file descriptors |
| Writing to disk | A read-only driver and a write-once filesystem format |
| Signals | Exceptions other than page faults panic the kernel |
| A user heap | No `brk` or `mmap` |

A kernel stack per process would be the next step, and it would open up most of the first group.
