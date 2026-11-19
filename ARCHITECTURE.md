# Architecture

## Privilege levels

RISC-V has three privilege modes. mret uses all three:

| Mode | Level | Who runs there in mret |
|------|-------|------------------------|
| M (Machine) | 3 | `_start` in `src/boot.rs`: full hardware access, the "firmware" |
| S (Supervisor) | 1 | `kmain`, then the trap handler: the kernel |
| U (User) | 0 | one process (`src/process.rs`) running a hand-written program (`src/user.rs`) |

QEMU runs with `-bios none`, so no OpenSBI or other firmware runs first. mret does the machine-mode setup itself.

## Boot flow

1. **QEMU reset code** (at `0x1000`, M-mode) puts the hart id in `a0` and the device tree address in `a1`, then jumps to `0x8000_0000`.
2. **`_start`** (`src/boot.rs`, M-mode) is a naked function placed first in `.text` by the `.text.boot` section:
   1. Every hart except hart 0 parks in a `wfi` loop.
   2. Sets `sp` to `_stack_top` (from `linker.ld`).
   3. Zeroes `.bss` from `_bss_start` to `_bss_end`.
   4. Sets `mstatus.MPP = S` so that `mret` lands in supervisor mode.
   5. Sets `mepc = kmain` so that `mret` jumps there.
   6. Sets `satp = 0`, so paging is off and S-mode uses physical addresses until `kmain` turns paging on.
   7. Sets `medeleg` so that every exception raised in S/U-mode goes to the S-mode handler (`stvec`) instead of M-mode.
   8. Sets `mideleg.STI` and `mideleg.SEI` so that the supervisor timer and external interrupts also go to `stvec`.
   9. Sets `mcounteren.TM` and `menvcfg.STCE`, which let S-mode read `time` and program `stimecmp` (the Sstc extension). Without both, touching `stimecmp` in S-mode is an illegal instruction.
   10. Programs PMP entry 0 to give S/U-mode read/write/execute access to all physical memory. Without it, the first S-mode instruction fetch faults (`mcause = 1`).
   11. Runs `mret`. `a0` and `a1` are untouched, so they become `kmain`'s arguments.
3. **`kmain(hart_id, dtb)`** (`src/main.rs`, S-mode) sets up the trap vector, reads the device tree (`probe`, which sets up the UART and the test device as it finds them, see "Device tree"), prints what it found, fills the page allocator and demonstrates it, builds the kernel address space and turns paging on, creates the process (`Process::new`, see "Processes"), demonstrates the kernel heap, arms the timer, sets up the PLIC, then switches to the process's address space and drops to U-mode with `Process::run`. From then on the kernel only runs in the trap handler.

## Device tree

QEMU describes the machine in a flattened device tree, a blob it places in RAM and whose address it passes in `a1`. The kernel reads from it everything that depends on the machine: the RAM range, the timer frequency and the addresses of its three devices. What stays hardcoded is the link address of the kernel image (`ORIGIN` of `RAM` in `linker.ld`), and the UART's interrupt source and the PLIC context in `src/plic.rs`.

The blob has a header of big-endian 32-bit words (magic `0xd00dfeed`, `totalsize`, the offset and size of the two blocks below, the version), then:

- the structure block, a stream of tokens: `BEGIN_NODE` followed by the node's name, `PROP` followed by the value's length, the offset of the property's name in the strings block and the value, `END_NODE`, `NOP` and a final `END`. Names and values are padded to 4 bytes. All the properties of a node come before its first child;
- the strings block, the NUL-terminated property names.

`src/device_tree.rs` walks the blob in place, with no allocation:

- `DeviceTree::from_addr` checks the magic, then builds one byte slice of `totalsize` bytes. It is the only unsafe code: everything after it goes through checked slice accesses in `DeviceTree::from_bytes`, so a malformed blob is an `Error`, not undefined behavior in the parser. A blob older than version 17 (what QEMU and `dtc` write), or not backward compatible with it, is refused.
- `Nodes::next_node` returns the nodes one by one, parents first. A `Node` is a name, a depth and a position in the structure block: `Node::property` scans the node's properties for a name each time it is called.
- `Node::reg` decodes the first entry of the node's `reg` property into an address range. The number of 32-bit cells of the address and of the size is given by the parent node's `#address-cells` and `#size-cells` (2 and 1 when the parent has none), so `Nodes` keeps the pair of every open node, in an array of 16 levels (QEMU virt nests 5). One or two cells are supported.
- Three lookups, one pass over the tree each, built on `find`: `mmio(compatible)` returns the `reg` of the first node whose `compatible` list holds the string, `memory` the `reg` of the node with `device_type = "memory"`, and `timebase_frequency` the `timebase-frequency` of `/cpus`, which must not be 0.

The walk is a loop over an explicit array, not a recursion: it runs before paging is on, when a kernel stack overflow is silent.

`probe` in `src/main.rs` calls the lookups and returns a `Platform`, a plain struct that `kmain` keeps on its stack:

| Field | Node on QEMU virt | Found by | Used by |
|-------|-------------------|----------|---------|
| `uart` | `/soc/serial@10000000` | `compatible` holds `ns16550a` | `uart::init`, the identity mapping |
| `test_device` | `/soc/test@100000` | `compatible` holds `sifive,test0` | `test_device::init`, the identity mapping |
| `ram` | `/memory@80000000` | `device_type` is `memory` | `page::Allocator::new`, the identity mapping |
| `timebase_frequency` | `/cpus` | name and depth | `timer::init` |
| `plic` | `/soc/interrupt-controller@c000000` | `compatible` holds `riscv,plic0` | `plic::init`, the identity mapping |
| `device_tree` | | `dtb` and the header's `totalsize` | `page::Allocator::new`, which skips it |

The order matters. Until `uart::init` runs there is no console: `uart::print` drops its output, and until `test_device::init` runs `test_device::power_off` writes nothing. So `probe` looks the UART up first and sets it up at once, then the test device, then the rest. An error before the UART is found (bad header, no `ns16550a` node) panics silently. A missing test device is printed, but nothing can power QEMU off. An error in a later lookup is printed and, under `boot-test`, powers QEMU off.

The parser cannot check that the tree describes the machine it runs on: a well-formed tree with a wrong `reg` makes a driver write to that address. That is why `uart::init`, `plic::init` and `test_device::init` are unsafe, and why `probe` requires a tree that describes this machine.

The trap handler cannot reach `kmain`'s stack, and the panic handler must not take a lock, so each driver keeps the one value it needs in an atomic of its own, written once by its `init`: the base address in `uart`, `plic` and `test_device`, the frequency in `timer`.

Not handled, because QEMU virt does not need it:

- `ranges`: a child's `reg` is taken as a physical address. That is right under a bus whose `ranges` is empty, as `/soc` is.
- Several memory nodes, or several entries in one `reg`: only the first entry of the first memory node is used.
- The memory reservation block and `/reserved-memory`: the first is empty and the second absent. The only reserved range is the blob itself.
- Interrupt numbers and PLIC contexts (`interrupts`, `interrupts-extended`), still constants in `src/plic.rs`.

## Traps

A trap is the CPU leaving the current instruction stream: an exception (caused by the current instruction) or an interrupt (from outside). Exceptions and the supervisor timer and external interrupts are delegated to S-mode, so the hardware:

1. writes the cause to `scause` (bit 63 set for interrupts), the faulting PC to `sepc`, and extra detail to `stval` (bad address, or the illegal instruction's encoding);
2. records the interrupted mode in `sstatus.SPP` (0 for U-mode, 1 for S-mode) and clears `sstatus.SIE`, so no interrupt nests inside the handler;
3. jumps to `stvec`.

`trap::init` points `stvec` at `trap_entry` (direct mode: one handler for every cause). `trap_entry` (`global_asm!` in `src/trap.rs`) must find a valid stack before it can save anything: a trap from U-mode arrives with the user's `sp`, and a trap from the kernel may be the kernel stack overflowing. `sscratch` solves it: it holds the stack pointer the next trap starts on, the top of the trap stack (`_trap_stack_top`) while the kernel runs and the kernel stack pointer while U-mode runs.

1. `trap_entry` swaps `sp` and `sscratch`: `sp` is now the stack for this trap, with no test and no free register needed.
2. It pushes a `TrapFrame`: the 31 integer registers `x1` to `x31`, the interrupted `sp` (read back from `sscratch`) included. All of them are saved, not only the caller-saved ones, because they belong to the user program. It writes `_trap_stack_top` to `sscratch`: the hart is now in the kernel.
3. It calls the Rust `trap_handler` with a pointer to the frame.
4. If `sstatus.SPP` says the trap returns to U-mode, it puts the kernel stack pointer back in `sscratch`. It restores the 31 registers, `sp` last, and runs `sret`, which returns to `sepc` in the mode held in `SPP`.

Which stack a trap runs on follows from the rule:

| Trap taken from | Stack |
|-----------------|-------|
| U-mode | the kernel stack, at the depth `enter_user` left it |
| S-mode: `kmain`, or the handler of a U-mode trap | the trap stack, from its top |
| S-mode, already on the trap stack | the trap stack again, from its top: the outer frame and the outer handler's stack are overwritten |

A kernel stack overflow is a store page fault on the guard page (see "Memory map"), taken from S-mode: the handler runs on the trap stack and panics with the fault. Overwriting the outer frame in the last case loses nothing: the outer trap's `sepc` and `sstatus` are already gone, and every trap the handler can take panics (interrupts are masked and it never runs `ebreak`), so the outer trap is never resumed.

`sepc` and `sstatus` stay in their CSRs, not in the frame: a trap taken inside the handler never returns to it. Returning would need both, so the handler must never run an `ebreak` itself.

`trap_handler` handles:

- the supervisor timer interrupt: prints `tick` and re-arms the timer. `sepc` already points at the interrupted instruction, so it is left alone. With the `boot-test` feature it powers the machine off after the first `tick` instead (see "Boot test");
- the supervisor external interrupt: claims the source from the PLIC, runs its driver (`uart::handle_interrupt`), then completes it. See "External interrupts" below;
- breakpoints from S-mode: advances `sepc` past the `ebreak` (2 or 4 bytes, from the instruction's low bits). A breakpoint from U-mode panics, because the kernel cannot read a user page to measure the instruction;
- environment calls from U-mode (`scause` 8): prints the system call number from the saved `a7`, panics unless `satp` holds the current process's root table (see "Processes"), allocates and frees one page through `page::ALLOCATOR` to show that the handler reaches the allocator, and advances `sepc` by 4, past the `ecall`.

Every other cause panics with its name, `scause`, `sepc` and `stval`.

## User mode

`src/user.rs` holds a three-instruction program, written in `global_asm!` and linked into the kernel's `.rodata`: it loads 42 in `a7`, runs `ecall`, then loops forever. `user::load` maps two new pages into a process's address space with `map_user` and copies the program into the first one through its physical address:

| Virtual address | What | Permissions |
|-----------------|------|-------------|
| `0x4000_0000` (`user::ENTRY`) | code page | read, execute, user |
| `0x4000_1000` | stack page, `user::STACK_TOP` is its end | read, write, user |

The program runs at `user::ENTRY`, not at its link address, so it must stay position independent. The two pages only exist in the process's address space (see "Processes"): the kernel's own page tables do not map them.

`trap::enter_user(entry, stack_top)` never returns. It saves the kernel stack pointer in `sscratch`, clears `sstatus.SPP`, sets `sepc` to the entry point and `sp` to the user stack, zeroes every other register so that no kernel value leaks, runs `fence.i` so that instruction fetch sees the copied program, and runs `sret`. It does not touch `satp`: `Process::run` switches to the process's address space before calling it. The stack `kmain` ran on becomes the stack of every later trap from U-mode.

In U-mode the hart takes supervisor interrupts whatever `sstatus.SIE` holds, so the timer and the UART keep working while the user program loops, and the kernel never sets `SIE`.

## Processes

A `Process` (`src/process.rs`) is a user program and the address space it runs in: an `AddressSpace`, the entry point and the top of the user stack. There is one, and nothing schedules it yet.

`Process::new(kernel, pages)` builds the address space with `AddressSpace::process`, then calls `user::load` on it. A process's address space holds its user pages and every mapping of the kernel, so a trap from U-mode needs no `satp` switch: the trap vector, the kernel stack, the trap stack, the MMIO blocks and the free RAM behind `page::ALLOCATOR` are at the same addresses as in the kernel's own space, without the `U` bit, so U-mode faults on them.

The kernel's mappings are shared, not rebuilt. `AddressSpace::process` allocates a root table and copies the kernel root's 512 entries into it, so both roots point at the same lower-level tables. A process costs one root table plus what its user pages need (two tables and two pages today), not the tables of a whole identity mapping. Sharing rests on one split of the root table:

| Root entry | Virtual addresses | Holds | Tables owned by |
|------------|-------------------|-------|-----------------|
| 0 | `0x0..0x4000_0000` | the MMIO blocks | the kernel's address space |
| 1 (`USER_ROOT_INDEX`) | `0x4000_0000..0x8000_0000` | user pages | each process |
| 2 and above | `0x8000_0000..` | the kernel image and RAM | the kernel's address space |

`map` panics on a user mapping outside root entry 1 and on a kernel mapping inside it, and `AddressSpace::process` panics if the kernel root's entry 1 is in use. So a user page can never land in a table that another address space sees. The tables processes share with the kernel are not written after `AddressSpace::kernel` returns: `identity_map` is private, and `map_user` only writes under root entry 1, which is never shared. `kmain` binds the kernel's space without `mut`, so nothing maps a user page into it.

`process::CURRENT`, an `InterruptLock<Option<Process>>`, holds the process U-mode runs, where the trap handler can reach it. `Process::run` never returns. It:

1. activates the process's address space (`AddressSpace::activate`: `satp` and the two `sfence.vma`). The kernel is still running on the kernel stack, mapped at the same address in both spaces. `sstatus.SIE` is clear and `sscratch` still holds `_trap_stack_top`;
2. moves the process into `CURRENT`, in one statement, so the guard is gone before the next step;
3. calls `trap::enter_user` with the entry point and the stack top.

`satp` then keeps the process's root table: nothing switches back to the kernel's. The `ecall` arm of `trap_handler` panics unless `satp` holds the root table of `CURRENT` (`Process::satp`).

Not there yet: a second process and the switch between two, the trap frame saved in the `Process`, freeing a process (it would free its root and the tables under root entry 1, never a shared one).

## Timer

mret uses the Sstc extension: S-mode writes the deadline to `stimecmp`, and the hart raises the supervisor timer interrupt (`sip.STIP`) while `time >= stimecmp`. No M-mode code runs after boot. The older scheme, an M-mode handler that programs the CLINT's `mtimecmp` and forwards the interrupt to S-mode, is not needed.

`time` counts at the `timebase-frequency` of the device tree, 10 MHz on QEMU virt. `timer::init` receives it and stores it in `TICKS_PER_SECOND`, where the trap handler finds it.

- `timer::init` then arms the first deadline and enables `sie.STIE`. It must run before `trap::enter_user`: `stimecmp` holds an arbitrary value until the first write, so the interrupt may already be pending.
- `timer::arm` sets `stimecmp = time + TICKS_PER_SECOND`. Writing `stimecmp` also clears the pending interrupt, so the handler must re-arm before `sret` or it traps again immediately. A late tick shifts the next one instead of firing a burst to catch up.

## External interrupts

Devices do not interrupt the hart directly. Their lines go to the PLIC (platform-level interrupt controller), which raises the supervisor external interrupt (`sip.SEIP`) while an enabled source is pending. On QEMU virt the UART is source 10, and hart 0 has two PLIC contexts: 0 for M-mode, 1 for S-mode. mret only uses context 1.

- `uart::init` records the UART's address and sets `IER` bit 0, so the UART asserts its line while the receive FIFO holds data.
- `plic::init` records the PLIC's address, gives source 10 priority 1 (priority 0 means "never interrupt"), enables it for context 1, sets the context's threshold to 0 and enables `sie.SEIE`.
- In the trap handler, `plic::claim` reads the claim register: it returns the pending source and masks it until `plic::complete` writes the same number back. A claim of 0 means nothing is pending and is ignored. Any source other than the UART panics, since no other is enabled.
- `uart::handle_interrupt` reads bytes until the FIFO is empty and echoes each one. The line is level-triggered, so leaving a byte in the FIFO would re-raise the interrupt right after `complete`.

The echo translates two keys and keeps no state: Enter (`\r`) is echoed as `\r\n`, and Backspace (`0x7f` or `0x08`) as `\b \b`, which erases the previous character on the terminal. There is no input buffer yet, so the kernel sends the erase even when nothing was typed; the terminal stops at column 0, and kernel output always ends its line, so only the current line can be erased.

## Memory map

The device addresses, the end of RAM and the place of the device tree come from the device tree. The values below are those of QEMU virt with its default 128 MiB.

| Address | What |
|---------|------|
| `0x0000_1000` | QEMU reset code (ROM) |
| `0x0010_0000` | Test device (MMIO, 4 KiB): writing `0x5555` or `0x3333` powers QEMU off |
| `0x0c00_0000` | PLIC (MMIO, 6 MiB) |
| `0x1000_0000` | NS16550A UART (MMIO, 256 bytes) |
| `0x8000_0000` | Start of RAM; `_start` lives here, the address the kernel is linked at |
| | `.text`, `.rodata`, `.data`, `.bss`, in that order; `.rodata` and `.data` start on a page boundary |
| | `.trap_stack`: 16 KiB, grows down from `_trap_stack_top`; traps taken from S-mode run here |
| `_stack_guard_start` | `.stack` starts with the guard page: 4 KiB, never mapped, so once paging is on a kernel stack overflow is a store page fault |
| `_stack_guard_end` | The kernel stack (rest of `.stack`): 64 KiB, grows down from `_stack_top` |
| `_free_ram_start` | Free RAM, in 4 KiB pages, managed by `page::Allocator` |
| `0x87e0_0000` | Device tree blob, placed by QEMU 2 MiB below the end of RAM (passed in `a1`), inside free RAM but never allocated |
| `0x8800_0000` | End of RAM, with `-m 128M` |

`linker.ld` lays out the kernel image and defines `_text_start`, `_rodata_start` and `_data_start` (the bounds of the three permission zones), `_stack_guard_start` and `_stack_guard_end` (the guard page, on page boundaries), `_trap_stack_top` and `_stack_top`, and `_free_ram_start` (the first page boundary after the kernel stack). The `LENGTH` of its `RAM` region only bounds the size of the image at link time: the kernel learns where RAM ends from the device tree. `kmain` panics if the image is not inside the RAM the device tree describes.

## Physical memory

`page::Allocator` (`src/page.rs`) hands out the RAM between `_free_ram_start` and the end of RAM one 4 KiB page at a time. It is a free list threaded through the free pages themselves: the first word of each free page holds the address of the next one, and the allocator only stores the head and the bounds of free RAM. It needs no memory of its own, and `alloc` and `free` are O(1). It cannot allocate several contiguous pages, which is why the kernel heap refuses a request above one page.

- `Allocator::new(ram_end, reserved)` pushes every page of the range onto the list, from the top down so that pages come out in ascending order. It skips the pages that overlap `reserved`, the device tree blob, and remembers the range for `free`.
- `alloc` pops the head and zeroes the page. It returns `None` when RAM is exhausted.
- `free` pushes the page back, so the next `alloc` returns the page freed last. It panics on an address that is not a page boundary inside free RAM, but does not detect a page freed twice.

The allocator is a global, `page::ALLOCATOR`, behind an `InterruptLock` (see "Locking"), so `kmain` and the trap handler both reach it. A static is built at compile time and `Allocator::new` needs the end of RAM, so the global starts empty (`alloc` returns `None`) and `kmain` replaces it with `Allocator::new` through the lock. `paging`, `process` and `user` take the allocator by `&mut`, borrowed from the guard.

## Kernel heap

`src/heap.rs` registers a `#[global_allocator]`, which links the `alloc` crate: kernel code can use `Box` and `Vec`. The heap takes whole pages from `page::ALLOCATOR` and splits them into blocks.

- Size classes: 10 classes of blocks, from 8 bytes (one pointer, the smallest block that can hold a free list link) to 4096 bytes, each twice the previous one. A request is served from the class of `max(size, alignment)` rounded up to a power of two (`class_of`).
- Each class has a free list threaded through its free blocks, as in `page::Allocator`: the first word of a free block holds the address of the next one. `alloc` pops the head and `dealloc` pushes the block back, both O(1), so the block freed last is handed out first.
- Refill: when a class's list is empty, `alloc` takes one page from `page::ALLOCATOR` and carves it into blocks of that class. Pages are aligned to 4096, so every block is aligned to its own size, which covers any alignment up to the block size.
- A request above one page, in size or in alignment, gets a null pointer: pages from `page::Allocator` are not contiguous. A `Vec` can never hold more than 4096 bytes, and the `push` that would grow it past that fails.
- Pages never go back to `page::ALLOCATOR`, and a block never changes class: memory freed in one class is only reused by that class.
- Out of memory (a null pointer from `alloc`): `Box::new` and `Vec::push` call `handle_alloc_error`, which on stable Rust panics with `memory allocation of N bytes failed` through the kernel's panic handler. `Vec::try_reserve` returns the error instead.

The free lists sit behind their own `InterruptLock`. `alloc` takes it first and, on a refill only, takes `page::ALLOCATOR` inside it; `dealloc` takes only the heap's lock.

## Locking

`InterruptLock<T>` (`src/lock.rs`) wraps a value that both `kmain` and the trap handler use. It stores the value and a `held` flag.

- `lock` clears `sstatus.SIE` with one `csrrci`, which also returns the previous value, then sets `held`. It returns a guard that dereferences to the value.
- Dropping the guard clears `held`, then sets `sstatus.SIE` again only if it was set when the lock was taken. The kernel never sets `SIE` today, so no guard ever enables interrupts.
- The lock never waits. If `held` is already set, `lock` panics: on one hart the holder, whether the caller itself or the code a trap interrupted, cannot run again before `lock` returns, so waiting would never end. The panic message carries the location of the `lock` call. Interrupts are masked while the lock is held, so the only trap that can find it held is an exception raised inside the critical section.
- The guard cannot move to another hart or be shared: it restores the interrupt state of the hart that took it.

`held` is an atomic, so two harts can never both get the value: the second `lock` panics. That is what makes the global sound, but it is not a spinlock. Several harts need one that waits (roadmap D).

## Virtual memory

The kernel runs with Sv39 paging on: a virtual address is 39 bits, translated by three levels of 512-entry tables (9 bits of index per level, then a 12-bit page offset). Each table is one 4 KiB page. An entry holds a physical page number in bits 53:10 and flags in the low bits. An entry with `V` set and `R`/`W`/`X` all clear points to the next level's table; with any of them set it is a leaf. mret only creates leaves at the last level, so every mapping is a 4 KiB page.

`paging::AddressSpace` (`src/paging.rs`) owns a root table. `map` walks the three levels for one page, allocating the missing intermediate tables from `page::Allocator`, and writes the leaf. It returns `OutOfMemory` when the allocator is empty, and panics on an unaligned address, an address outside the lower half of Sv39, an address on the wrong side of the user range (see "Processes"), or a page that is already mapped. `map_user` allocates a new page, maps it the same way with the `U` bit set on the leaf, and returns it. Through its user virtual address the page is for U-mode only: S-mode faults on it unless `sstatus.SUM` is set, and can never execute it. The kernel reaches the page through its identity mapping instead. Leaves are written with the `A` and `D` bits set: a hart without Svadu raises a page fault on a leaf whose `A` bit (or `D` bit, on a store) is clear, instead of setting it.

`AddressSpace::kernel` builds the kernel's address space, an identity mapping (virtual address = physical address), from the linker symbols and the `Platform` read from the device tree:

| Range | Permissions |
|-------|-------------|
| `_text_start.._rodata_start` (`.text`) | read, execute |
| `_rodata_start.._data_start` (`.rodata`, `.eh_frame`) | read |
| `_data_start.._stack_guard_start` (`.data`, `.bss`, trap stack) | read, write |
| `_stack_guard_start.._stack_guard_end` (guard page) | not mapped |
| `_stack_guard_end..platform.ram.end` (kernel stack, free RAM, device tree) | read, write |
| `platform.uart` (one page) | read, write |
| `platform.plic` (6 MiB) | read, write |
| `platform.test_device` (one page) | read, write |

A device's range need not start or end on a page boundary: the mapping covers every page it touches. Mapping 128 MiB in 4 KiB pages takes 64 last-level tables, about 70 pages of tables in total; the count grows with the RAM size.

`AddressSpace::process` builds the address space of a process from the kernel's: see "Processes".

`AddressSpace::activate` writes `satp` (mode 8 for Sv39, plus the root table's physical page number) between two `sfence.vma` (the first orders the page table writes before the switch, the second flushes the TLB), then reads `satp` back and panics if the hart ignored the write. Because the mapping is the identity, the instruction after the `csrw`, the stack, `stvec` and every pointer the kernel already holds stay valid. It runs twice: `kmain` activates the kernel's address space before any interrupt can be taken, which turns paging on, and `Process::run` activates the process's. There are no ASIDs, so the second `sfence.vma` flushes every translation of the previous space. User pages are mapped before the process's space is activated, so no other `sfence.vma` is needed for them.

Any access outside these ranges, or against their permissions, raises a page fault (`scause` 12, 13 or 15), which `trap_handler` turns into a panic. A write to `.rodata` panics with `store page fault`.

## Source layout

| File | Role |
|------|------|
| `src/boot.rs` | `_start`: M-mode entry, the switch to S-mode |
| `src/main.rs` | `kmain`, `Platform` and `probe` (what the device tree says about the machine), the page and heap demonstrations, panic handler (interrupts off, print, halt; power-off with failure under `boot-test`), `halt` |
| `src/device_tree.rs` | Flattened device tree parser: `DeviceTree`, its `mmio` / `memory` / `timebase_frequency` lookups, `Nodes`, `Node::property` / `reg`, `Error` |
| `src/trap.rs` | Trap entry/exit (`trap_entry`), `TrapFrame`, `trap_handler`, cause names, `enter_user`, `disable_interrupts` |
| `src/lock.rs` | `InterruptLock`: a value reached with interrupts masked, one holder at a time |
| `src/page.rs` | `Allocator`: physical page allocator (free list), `alloc` / `free`, and the global `ALLOCATOR` |
| `src/heap.rs` | Kernel heap: the `#[global_allocator]`, size classes of blocks carved from pages of `page::ALLOCATOR` |
| `src/paging.rs` | `AddressSpace`: Sv39 page tables, the kernel's identity mapping (`kernel`), a process's space sharing it (`process`), `map_user`, `activate` (writes `satp`), `satp`, `USER_START` |
| `src/process.rs` | `Process`: an address space, an entry point and a user stack; `new`, `run` (switches `satp`, drops to U-mode), `satp`, and the global `CURRENT` |
| `src/user.rs` | The user program and `load`, which maps its code and stack pages into a process's address space |
| `src/timer.rs` | Supervisor timer: `init` (records the frequency), `arm` (programs `stimecmp`) |
| `src/plic.rs` | PLIC driver for hart 0's S-mode context: `init`, `claim`, `complete` |
| `src/uart.rs` | NS16550A driver: `init`, polling byte output, `println!`, `handle_interrupt` (echoes received bytes) |
| `src/test_device.rs` | QEMU's test device: `init`, and `power_off`, which ends the emulation with an exit code |
| `tests/boot.py` | Boot test: runs the kernel under QEMU, checks the console output and the exit code |
| `tests/boot.expected` | Console output the boot test expects, with every hexadecimal value masked as `0x?` |
| `linker.ld` | Memory layout and the `_text_start` / `_rodata_start` / `_data_start` / `_bss_*` / `_trap_stack_top` / `_stack_guard_*` / `_stack_top` / `_free_ram_start` symbols |
| `build.rs` | Passes `linker.ld` to the linker |
| `.cargo/config.toml` | Default target, QEMU runner, `cargo qemu-gdb` alias |
| `rust-toolchain.toml` | Pinned stable Rust, the bare-metal target, the components (`clippy`, `llvm-tools`, `rust-analyzer`, `rust-src`, `rustfmt`) |
| `.github/workflows/ci.yml` | CI: format, lint and build checks, then the boot test, on every push and pull request |

## Build pipeline

`cargo build` compiles for `riscv64gc-unknown-none-elf` (`no_std`, `no_main`, panic aborts) and links with Rust's built-in `rust-lld` using `linker.ld`. No GNU cross toolchain is involved. `cargo run` hands the ELF to `qemu-system-riscv64 -kernel`, which loads it at its link addresses.

## Boot test

`python3 tests/boot.py` boots the debug build in QEMU and fails unless the console output and the exit code are the expected ones; `python3 tests/boot.py --release` does the same for the release build. Any argument is passed to `cargo run`. The boot test takes no trap from S-mode, so it does not exercise the trap stack or the guard page.

The kernel never stops by itself, so the script builds it with the `boot-test` Cargo feature, which adds two power-offs through QEMU's test device (`src/test_device.rs`, one 32-bit register at the address the device tree gives, `0x10_0000`):

- the trap handler powers off with success right after printing the first `tick`. Writing `0x5555` makes QEMU exit with status 0;
- the panic handler powers off with failure after printing the message. Writing `0x3333 | 1 << 16` makes QEMU exit with status 1.

Without the feature neither happens: `cargo run` ticks until QEMU is quit, and a panic leaves the hart halted, where GDB can inspect it. Both call sites test `cfg!(feature = "boot-test")`, not `#[cfg]`, so the default build that CI lints still compiles them.

The script then checks three things:

- the output, compared with `tests/boot.expected` after replacing every hexadecimal value by `0x?`: the page addresses depend on the size of the kernel image, so they differ between the debug and release builds. The RAM size and the timer frequency are printed in decimal. The script runs QEMU with `-m 256M`, not the default 128 MiB, so the test fails if the kernel does not read the RAM size from the device tree;
- the exit code, which must be 0;
- that QEMU exits within 120 seconds, build included. After that the script kills QEMU and fails.

The first tick comes one second of guest time after `timer::init`, and the expected output has the user program's `ecall` line before it. The script runs QEMU with `-icount shift=10`, which advances guest time by 1024 ns per executed instruction instead of following the host clock: the tick always lands about a million instructions after the `ecall`, however slow the host is, and the test does not wait a real second.

When the expected output changes, edit `tests/boot.expected` by hand.

## CI

`.github/workflows/ci.yml` runs on every push and pull request, in one job on `ubuntu-26.04`:

1. `rustup toolchain install` installs the toolchain pinned in `rust-toolchain.toml`. `clippy` and `rustfmt` are listed there because the runner's rustup uses the minimal profile, which leaves them out.
2. `cargo fmt --check`
3. `cargo clippy -- -D warnings`, which denies rustc warnings as well as clippy's
4. `cargo build`
5. `cargo build --release`
6. `apt-get update`, then `apt-get install qemu-system-riscv`, which provides `qemu-system-riscv64` (QEMU 10.2)
7. `python3 tests/boot.py`
8. `python3 tests/boot.py --release`

The runner is pinned instead of `ubuntu-latest` so that neither the package name nor the QEMU version changes when the label moves to another Ubuntu release: on 24.04, `qemu-system-riscv64` is in `qemu-system-misc` (QEMU 8.2). The install skips the recommended packages (disk tools, display modules, UEFI and PXE firmware), which a `-nographic`, `-bios none` boot does not use.

## Invariants to keep in mind

- Only hart 0 runs Rust code. There is one kernel stack, one trap stack and no lock that waits (`InterruptLock` panics when it is held), so starting other harts needs both stacks per hart, a real spinlock and a lock around the UART.
- Everything the kernel touches must be in the identity mapping built by `AddressSpace::kernel`. A new MMIO device needs its block in `Platform` and mapped there, or its first access is a page fault.
- The kernel's page tables are shared by every process and are not written after `AddressSpace::kernel` returns. A kernel mapping added later would show up in every process if it falls under a root entry that was already in use, and in none of the existing ones if it needs a new root entry: that step must copy the entry into every process's root, and run an `sfence.vma`.
- User virtual addresses are `0x4000_0000..0x8000_0000` (root entry 1, from `paging::USER_START`) and the kernel maps nothing there: `map` panics on either side. A device or RAM that the device tree places in that gigabyte panics at boot.
- The kernel's `AddressSpace` is a local of `kmain`, which never returns. Creating a process from the trap handler will need it in a global. `Platform` is not needed for that: a process is built from the kernel's root table.
- Once `Process::run` has run, `satp` holds the process's root table, in U-mode and in the trap handler alike. The kernel's own address space is never active again.
- There is no console until `probe` finds the UART in the device tree: a print before that is dropped, and a panic before that halts without a message (and, under `boot-test`, without a power-off, so the boot test fails on its timeout with an empty output). Break on the panic handler with GDB to read the message.
- The device tree blob is only read by `probe`, before paging is on, and `Platform` holds values, not references into the blob. The page allocator still never hands out the blob's pages: later steps will read the tree again (interrupt numbers, other harts, VirtIO devices).
- A driver's base address is 0 until its `init` runs. `uart::print` and `test_device::power_off` test it, because the panic handler can run before `probe` is done. `plic` and `timer` do not: `plic::claim` and `timer::arm` only run in the trap handler, on an interrupt their own `init` enables.
- QEMU does not stop the hart inside the write that powers it off: it records a shutdown request, and the hart may run a little longer. `test_device::power_off` never returns, and its callers run with interrupts masked (the trap handler and the panic handler), so nothing reaches the console after the write.
- The permission zones rely on `linker.ld` starting `.rodata` and `.data` on a page boundary. A section placed between them inherits the zone it lands in.
- Page tables are never freed and mappings never removed. Removing or changing a mapping on a live address space will need an `sfence.vma`.
- The guard page under the kernel stack only exists once paging is on: an overflow before `kmain` activates the kernel's address space runs silently into the trap stack and the kernel image. It is one page, so a single stack frame larger than 4 KiB can step over it into the trap stack without faulting.
- The trap stack has no guard page. The panic path uses about 2 KiB of its 16 KiB in a debug build. An overflow would run into `.bss`, which holds `page::ALLOCATOR`, then fault on the read-only zone: the handler restarts at `_trap_stack_top` and panics with a store page fault whose `stval` is in the read-only zone.
- A trap handler that faults on every entry (the UART unmapped, say) restarts at `_trap_stack_top` each time and loops silently.
- `sscratch` holds the stack pointer the next trap starts on: `_trap_stack_top` while kernel code runs, the kernel stack pointer while U-mode runs. Two windows in S-mode break the rule: the start of `trap_entry`, where it holds the interrupted `sp` until the registers are saved, and the end of `trap_entry` and `enter_user`, from the write of `sscratch` to the `sret`. A trap taken in either window would pick the wrong stack, which is why `sstatus.SIE` must stay clear there.
- There is one kernel stack. A trap from U-mode always finds it at the depth `enter_user` left it, so nothing in `kmain`'s frame is overwritten. Nothing in that frame is reachable from the trap handler, so state the handler needs must be a global.
- The kernel never touches a user page through its user virtual address: `sstatus.SUM` is clear, so that access from S-mode is a page fault. It uses the identity mapping of the same physical page.
- The user program is trusted: any exception it raises other than `ecall` panics the kernel.
- `sstatus.SIE` is never set, so interrupts only land while U-mode runs, never in kernel code. `trap_entry` saves only integer registers. That is safe because `mstatus.FS` is Off after reset: a floating-point instruction would trap as illegal instead of corrupting state.
- The UART has no lock. Every print happens with `sstatus.SIE` clear, in `kmain` or in the trap handler, so no line is interrupted by another. The panic handler still calls `trap::disable_interrupts` before printing, so that it stays correct if kernel code later runs with interrupts on. It also clears `sie`: `wfi` wakes on any interrupt enabled in `sie` even with `sstatus.SIE` clear, and the unarmed timer stays pending, so `halt` would otherwise spin at full speed.
- An `InterruptLock` guard must be dropped before `trap::enter_user`, which never returns: the lock would stay held and the first `lock` in the trap handler would panic. `kmain` drops its `page::ALLOCATOR` guard before `Process::run` for that reason, and `Process::run` takes the `process::CURRENT` guard for one statement only.
- The panic handler must not take an `InterruptLock`. A panic can start while one is held, and no guard is dropped after it (the target aborts on panic, and the handler never returns), so the lock stays held. Nothing runs afterwards, so that is harmless as long as the handler only prints.
- `InterruptLock` guards must be dropped in the reverse order of their locks, which scoping does by default. There is no nesting count: with interrupts on, dropping the outer guard first would enable them while the inner lock is still held. Three locks exist, `page::ALLOCATOR`, the heap's and `process::CURRENT`, and the only nesting is the heap's lock, then `page::ALLOCATOR`, in `Heap::alloc`.
- Nothing may allocate from the heap (`Box`, `Vec`) while holding the `page::ALLOCATOR` guard: a refill would lock `page::ALLOCATOR` a second time and panic. `kmain` runs its heap demonstration after dropping the guard for that reason.
- The panic handler must not allocate, for the same reason it must not take an `InterruptLock`: a panic can start inside the heap, with its lock held. It formats the message straight to the UART, with no `format!` and no `String`.
- The trap handler does not use the heap yet. It could: interrupts only land while U-mode runs, so only an exception raised inside the heap can find its lock held, and every exception but an S-mode breakpoint panics.
- The kernel is linked at `0x8000_0000` and is not relocatable: RAM must start there, whatever its size. `-m` can change freely; a machine whose RAM starts elsewhere needs `ORIGIN` in `linker.ld` changed.
- A fault before `trap::init` runs (`stvec = 0`), or in M-mode (`mtvec = 0`), still loops silently at address 0. Use GDB to see where it started.

## Roadmap

One line is one commit. "Marz" is the chapter of Stephen Marz's course the step comes from.

Done:

- [x] Boot, M-mode → S-mode (Marz 1)
- [x] UART input: interrupt-driven echo, no input buffer yet (Marz 2)
- [x] Physical page allocator (Marz 3, first half)
- [x] Sv39 page tables, paging on: identity mapping, 4 KiB pages only (Marz 3, second half)
- [x] Traps and exceptions, S-mode version: `stvec`, `medeleg` (Marz 4)
- [x] External interrupts (PLIC, UART source only), timer via Sstc instead of the CLINT (Marz 5)
- [x] First U-mode code: user mappings (PTE `U` bit), trap frame, `sret` to U-mode, `ecall` back (Marz 6–7, first step)
- [x] CI on every push: `cargo fmt --check`, `cargo clippy` with warnings denied, debug and release builds
- [x] Boot test: the kernel powers QEMU off through the test device at `0x10_0000` with an exit code, and a script compares the console output with the expected one
- [x] Boot test in CI, for the debug and release builds
- [x] Dedicated trap stack and a guard page under the kernel stack
- [x] Interrupt-disabling lock, so the trap handler can reach the page allocator
- [x] Kernel heap: `GlobalAlloc` on top of `page::Allocator`, which brings in the `alloc` crate (`Box`, `Vec`)
- [x] Device tree parsing: RAM size, timer frequency, MMIO addresses

B. Processes (Marz 6–8):

- [x] `Process` with its own address space; the kernel is mapped in each one without the `U` bit
- [ ] Context switch and a round-robin scheduler on the timer tick
- [ ] System call table: `write`, `exit`, `yield`, with checked copies from user memory
- [ ] ELF loader for a user program embedded in the kernel image

C. Storage (Marz 9–11):

- [ ] VirtIO block driver (MMIO transport, virtqueue, PLIC interrupt)
- [ ] Read-only filesystem
- [ ] `exec` from disk

D. Beyond the course:

- [ ] UART input buffer, `read` system call, a small shell
- [ ] Handled page faults: lazy allocation, then copy-on-write `fork`
- [ ] SMP: start harts 1–3, a kernel stack and a trap stack per hart, a real spinlock
- [ ] Higher-half kernel

T. Tests and CI (interleaved with the chapters above):

- [ ] Fault boot tests: a boot variant that must panic with a given cause, starting with the kernel stack overflow
- [ ] Host unit tests (`cargo test`) for the logic that needs no hardware: Sv39 index and entry encoding, device tree parsing
- [ ] In-kernel benchmarks under QEMU's deterministic instruction counting, checked in CI: cost per operation against a committed baseline, and cost at N against 2N to catch a change of algorithmic complexity
- [ ] Size budgets in CI: kernel image size and boot instruction count must stay under a committed limit
