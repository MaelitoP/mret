# Architecture

## Privilege levels

RISC-V has three privilege modes. mret uses all three:

| Mode | Level | Who runs there in mret |
|------|-------|------------------------|
| M (Machine) | 3 | `_start` in `src/boot.rs`, on every hart: full hardware access, the "firmware" |
| S (Supervisor) | 1 | `kmain` on hart 0 and `hart_main` on the others, then, on every hart, the idle loop and the trap handler: the kernel |
| U (User) | 0 | the processes (`src/process.rs`), two at boot and then the shell and the programs it runs, each running a program read from the disk (a binary of the `user` crate, an ELF executable loaded by `src/user.rs`), one per hart at a time (`src/scheduler.rs`), which ask the kernel for services through system calls (`src/syscall.rs`) |

QEMU runs with `-bios none`, so no OpenSBI or other firmware runs first. mret does the machine-mode setup itself.

## Boot flow

1. **QEMU reset code** (at `0x1000`, M-mode) puts the hart id in `a0` and the device tree address in `a1`, then jumps to `0x8000_0000`. Every hart runs it at the same time: with `-bios none` nothing holds the others back.
2. **`_start`** (`src/boot.rs`, M-mode) is a naked function placed first in `.text` by the `.text.boot` section:
   1. Reads `mhartid` into `tp`, where the kernel keeps the hart's id (see "Harts"). A hart whose id is not below `hart::MAX_HARTS` (8) has no stacks: it clears `mie` and parks in a `wfi` loop for good.
   2. Hart 0 zeroes `.bss` from `_bss_start` to `_bss_end` and takes `kmain` as the address `mret` will jump to.
   3. Every other hart waits to be released: it sets `mie.MSIE` and runs `wfi` until `mip.MSIP` is set, which `hart::start_others` does through the hart's `msip` register once hart 0 has built the kernel's address space (see "Harts"). It then takes `hart_main` as its address. It uses no stack and reads no memory until then.
   4. Sets `mepc` to that address plus `paging::PHYSICAL_MEMORY_OFFSET`, the address the function is linked at (see "The upper half" in "Virtual memory"), and clears `mie`: from S-mode, an interrupt enabled in `mie` traps to `mtvec`, which is 0, whatever `mstatus.MIE` holds, and the hart's software interrupt is still pending.
   5. Sets `sp` to the top of the hart's kernel stack, `_stacks_start + (id + 1) * hart::HART_STACKS_SIZE` (see "Memory map"), by repeated addition: the release build's assembler rejects `mul` in `_start` (it asks for the Zmmul extension), and the debug build's does not. Then it adds `PHYSICAL_MEMORY_OFFSET`, as for `mepc`.
   6. Sets `mstatus.MPP = S` so that `mret` lands in supervisor mode.
   7. Points `satp` at `paging::BOOT_ROOT`, the boot page table, and runs `sfence.vma`. M-mode does not translate, so `_start` goes on at the addresses it was loaded at, and the `mret` lands in the upper half with paging already on: S-mode never runs at a physical address, and no mapping of the lower half is needed to get there.
   8. Sets `medeleg` so that every exception raised in S/U-mode goes to the S-mode handler (`stvec`) instead of M-mode.
   9. Sets `mideleg.SSI`, `mideleg.STI` and `mideleg.SEI` so that the supervisor software, timer and external interrupts also go to `stvec`.
   10. Sets `mcounteren.TM` and `menvcfg.STCE`, which let S-mode read `time` and program `stimecmp` (the Sstc extension). Without both, touching `stimecmp` in S-mode is an illegal instruction.
   11. Programs PMP entry 0 to give S/U-mode read/write/execute access to all physical memory. Without it, the first S-mode instruction fetch faults (`mcause = 1`).
   12. Runs `mret`. `a0` and `a1` are untouched, so they become `kmain`'s arguments; `hart_main` takes none. Both read the hart's id from `tp`.

   Steps 4 to 12 are the same code for every hart: these registers all exist once per hart.

   `_start` is the only code that runs where the image is loaded, `0x8000_0000`, and not where it is linked. It takes every address with `lla`, which is relative to the program counter and so gives the load address: what M-mode needs for `.bss`, the stacks and the boot table, and what `satp` holds. The two values S-mode will use, `mepc` and `sp`, get the offset added.
3. **`kmain(hart_id, dtb)`** (`src/main.rs`, S-mode) sets up the trap vector, reads the device tree (`probe`, which sets up the UART and the test device as it finds them, see "Device tree"), prints what it found, fills the page allocator and demonstrates it, builds the kernel address space and activates it in place of the boot table, records that space, the timer's frequency, the PLIC and the SSWI for every hart, starts the other harts and waits for each of them (`hart::start_others`, see "Harts"), demonstrates the kernel heap, sets up the block device (see "Block device"), mounts the filesystem it holds and reads a file from it (see "Filesystem"), creates two processes from the file `user` (`Process::new`, see "Processes") and hands them to the scheduler, arms its timer, then calls `scheduler::run`, which takes the first process and drops to U-mode in it (see "Scheduler"). From then on the kernel only runs in the trap handler and, on a hart that has no process, in the idle loop. When the last process exits, the kernel runs the shell in its place, and when the shell exits it powers QEMU off (see "System calls"). Without a disk, without a filesystem on it, or when the file cannot be loaded, there is no program: `kmain` prints the reason, then `no program to run`, and powers QEMU off with success instead of arming the timer. The failure exit code stays for panics.
4. **`hart_main(hart_id)`** (`src/hart.rs`, S-mode) is where every hart but hart 0 arrives: it sets up its trap vector, activates the kernel's address space in place of the boot table, prints `hart N running in S-mode`, arms its timer, sets up its PLIC context, enables its software interrupt and calls `scheduler::run` as hart 0 does (see "Harts").

## Harts

QEMU's `-smp N` gives the machine N harts, numbered from 0. Hart 0 boots the kernel. The others reach it and say so, and from then on every hart is the same: it runs a process when one is ready and sleeps when none is. `cargo run` has one hart, `cargo run -- -smp 4` four.

### Starting them

Nothing starts a hart here: they all leave the reset code together, and `_start` holds every hart but hart 0 until the kernel wants it (see "Boot flow"). What releases one is its machine software interrupt, which is raised while the hart's `msip` register holds 1: one 32-bit register per hart, which are the whole of an ACLINT MSWI (`riscv,aclint-mswi` in the device tree, what QEMU has with `-machine virt,aclint=on`, as `tools/qemu.sh` runs it) and the start of a CLINT (`sifive,clint0`, what it has without). `probe` looks for the first, then for the second, and the kernel's address space maps the block. The interrupt is never taken, since `mstatus.MIE` is clear: it only ends the `wfi`, and `_start` tests `mip.MSIP` after it, so a `wfi` that resumes for another reason waits again. It is a level, so a hart that reaches its `wfi` after the write does not miss it. A parked hart that spun on a flag in memory instead would make the boot test's clock run several times faster (see "Boot test").

`hart::start_others(count, mswi)` runs on hart 0, from `kmain`, once the kernel's address space is active and `kmain` has recorded what a released hart uses (the timer's frequency and the PLIC's and the SSWI's addresses, then the kernel's `satp` value, with `hart::publish_kernel_satp`, whose store is what makes the others visible to the hart, see below), when the device tree has one of the two nodes. Without either, `Platform::mswi` is `None`: one hart boots as before, and with more `kmain` prints `no riscv,aclint-mswi or sifive,clint0: the other harts stay parked`. For each hart from 1 to `count - 1` that has stacks, writes 1 to its `msip`, waits until `ONLINE_HARTS`, the number of harts in the kernel, counts it, and writes 0 back. One hart at a time, so their lines come in the order of the harts whatever the host does (see "Boot test"). `count` is `Platform::hart_count`, the number of `device_type = "cpu"` nodes of the device tree. With more than `MAX_HARTS` of them, `kmain` prints `N harts, of which only 8 have stacks` and the rest stay parked.

The wait has no timeout: a hart that does not come up hangs the boot, silently. The boot test then fails on its own timeout.

`hart_main`, on the released hart:

1. calls `trap::init`, so that a fault from here on panics with its cause instead of jumping to address 0;
2. reads `KERNEL_SATP` until it is not 0, and activates that space with `paging::activate`;
3. prints its line, with the id it reads from `tp`;
4. arms its timer and enables its interrupt (`timer::init_hart`), sets up its PLIC context (`plic::init_hart`), and enables its software interrupt (`sswi::init_hart`);
5. adds one to `ONLINE_HARTS`, which lets hart 0 release the next hart, and from which `hart::online_count` tells the scheduler which harts it may wake: the harts `0..online_count()`, since they come in the order of their ids;
6. calls `scheduler::run`, which never returns (see "Scheduler"). No process exists yet, so it sleeps.

`KERNEL_SATP` is also what makes hart 0's earlier stores visible to the hart. The drivers keep their base address in atomics written once with `Relaxed` (see "Device tree"), which by itself promises another hart nothing. The store to `KERNEL_SATP` is a `Release` and the load an `Acquire`: a hart that reads the value has everything hart 0 wrote before storing it. That is why step 2 loops instead of trusting that the interrupt arrived after the store, and why no barrier is needed between the store and the write to `msip`.

### What is per hart

| What | Where |
|------|-------|
| The M-mode registers of the boot (`medeleg`, `mideleg`, `mcounteren`, `menvcfg`, PMP, `mie`) and `satp` | set by `_start` on each hart |
| A trap stack, a guard page and a kernel stack | `linker.ld`, see "Memory map" |
| `stvec` and `sscratch` | set by `trap::init` on each hart, see "Traps" |
| The hart's id | `tp`, see below |
| `satp` | the address space of the process the hart runs, the kernel's while it runs none |
| `sie`, `scounteren`, the timer (`stimecmp`), a PLIC context and the software interrupt (`sie.SSIE`, enabled, and `sip.SSIP`, pending) | set by `timer::init_hart`, `plic::init_hart` and `sswi::init_hart` on each hart, `sip.SSIP` by the hart that wakes it; the UART's source is only enabled in hart 0's context, the disk's in the context of the hart that reads |
| The process the hart runs | `Scheduler::current`, see "Scheduler" |

Everything else is shared: the kernel image and its statics, the page allocator, the heap, the page tables of the kernel's address space, the devices.

`hart::id()` returns the id of the hart that runs it, by reading `tp`. No CSR gives it to S-mode (`mhartid` is M-mode's), so `_start` copies `mhartid` there, and nothing in the kernel writes `tp` afterwards: the compiler never allocates it, and the kernel uses no thread-local storage. While a process runs, `tp` is the process's, so `trap_entry` saves it with the other registers and puts the hart's id back (see "Traps"). `SpinLock` is what needs it (see "Locking"). `trap_handler` starts by asserting that it is below `MAX_HARTS`, and the program `user` sets its `tp` to -1 (see "User mode"): a `trap_entry` that did not put the id back would panic at that program's first system call, where a process that leaves `tp` at 0 would hide it on hart 0.

### A process's address space and the harts

Nothing tells a hart that another hart changed a page table: the one interrupt between harts wakes an idle hart (see below) and carries nothing, so there is no TLB shootdown. The kernel does without one because a process's address space is only ever in the `satp` of one hart, the one that runs the process, and only that hart changes it:

- `Scheduler::current` names the process each hart runs. Whenever the lock on the scheduler is released, the `satp` of a hart holds the space of the process `current` names for it, or the kernel's when it names none (see "Scheduler"). A process is taken by one hart at a time, under that lock.
- A space changes in `resolve_fault` and in `fork`, which clears `W` in the parent's entries. Both run in a trap from the process itself, on the hart that runs it, and their `sfence.vma` flushes that hart, the only one that can hold a translation of the space. The child's space is in no `satp` yet.
- A space is freed by the hart that ran its process, after `satp` left it (`Scheduler::exit_current`, `Scheduler::replace_current`), and `AddressSpace::free` checks the `satp` of that hart. No other hart held the space meanwhile.
- A hart that has no process left does not keep the last one's space: `Scheduler::exit_current` puts the kernel's back in `satp`, with `hart::kernel_satp`. The process's root goes back to the allocator, and a hart whose `satp` still named it would walk a page that is something else by then.
- The kernel's space, which idle harts hold, is never freed and its tables are never written after `KernelSpace::new` returns, and its root has no user entry: nothing those harts cache can go stale.

A process may move from one hart to another: it runs on whichever hart takes it when it is ready. `satp` leaves its space on the first hart through `activate`, which flushes that hart's TLB (there are no ASIDs), and the second hart's `activate` starts from a flushed TLB too. Instruction fetch needs more, since `fence.i` only acts on the hart that runs it: `Process::resume` runs one on every resume, and `user::load` ends with a data `fence`, which is what the specification asks of the hart that wrote the code before another hart's `fence.i` covers those stores.

Every lock is now wanted by several harts at once, and the order they nest in is what keeps two harts from waiting for each other (see "Locking").

### Waking an idle hart

An idle hart sleeps in `wfi` (see "Scheduler"), and a hart that makes a process ready wakes it with the supervisor software interrupt, `sip.SSIP`. With `-bios none` no firmware offers a call for that, so the interrupt comes from a device: the ACLINT SSWI (`riscv,aclint-sswi`), one 32-bit `setssip` register per hart, where writing 1 sets that hart's `SSIP`. S-mode writes it directly, so no M-mode code runs after boot (see "Timer"). The other way, an M-mode handler that forwards the CLINT's `msip` as `SSIP`, would end that. QEMU only has an SSWI with `-machine virt,aclint=on`, which is why the runner asks for it.

`src/sswi.rs` is the driver, in the shape of `src/plic.rs`:

- `sswi::init(base)` records the address, on hart 0, before the other harts start. `_start` delegated the interrupt (`mideleg.SSI`).
- `sswi::init_hart` sets the hart's `sie.SSIE`: without it a pending `SSIP` does not end a `wfi`.
- `sswi::raise(hart)` writes 1 to the hart's `setssip`. The bit stays set until that hart clears it, so a hart that is not asleep yet does not miss it, and raising it twice is the same as once.
- `sswi::clear_pending` clears `sip.SSIP` on the hart that calls it.

The interrupt is a hint, not a message: it says "look at the table again", and the scheduler's table is what a hart believes. `Scheduler::wake_idle_harts` is the only sender, and `fork` its only caller, with the scheduler's lock held, once the child is in the table. It raises the interrupt of at most as many idle harts as there are ready processes: the first harts of `0..hart::online_count()` whose `current` is `None`. One fork wakes one hart; a second fork before that hart has claimed wakes it again, which changes nothing, and the next idle one. `Scheduler::add` does not wake anyone: `kmain` uses it for the two processes of the boot, which must stay on hart 0 (see "Boot test"), and neither does `switch`, which leaves as many processes ready as it found.

The idle loop clears the interrupt before it looks for a process, never after: one sent after the clear is either for a process the claim then finds, since the sender added it first under the same lock, or still pending when the hart runs `wfi`, which then ends at once. A woken hart may find nothing: the parent's hart switched to the child first, and the hart then takes the parent or, when that is running again too, sleeps. A hart may also claim a process with the interrupt still pending, sent between its clear and its claim. It is then taken as a trap at the first instruction in U-mode, where `trap_handler` clears it and returns (see "Traps"). The lock is what makes the sender's reading of `current` valid: once a hart has claimed, its `current` is not `None`, and nothing is sent to it until it idles again. The arm of `trap_handler` is what makes a late interrupt harmless: the lock orders memory, not a write to a device (see "Locking"), so on hardware a `setssip` could still land after the claim.

On a machine without an SSWI, `sswi::raise` does nothing and an idle hart takes the child at its next tick, as before: with several harts `kmain` prints `no riscv,aclint-sswi: an idle hart waits for its tick`. `cargo run -- -machine aclint=off -smp 4` is that machine, and `tests/boot.py --no-aclint` boots it.

Not there yet: a TLB shootdown, which a space active on two harts would need and which the software interrupt could carry; a wake-up for a process that becomes ready otherwise than by a `fork`: the two of the boot are left without one on purpose, and no process sleeps yet; hart ids read from the device tree (they are taken to be `0..count`, as QEMU numbers them).

## Device tree

QEMU describes the machine in a flattened device tree, a blob it places in RAM and whose address it passes in `a1`. The kernel reads from it everything that depends on the machine: the RAM range, the timer frequency, the addresses of its devices, the block device's interrupt source and the number of harts. What stays hardcoded is where the kernel image is loaded and linked (the two `ORIGIN`s in `linker.ld`), and the UART's interrupt source and the number of a hart's PLIC context in `src/plic.rs`.

The blob has a header of big-endian 32-bit words (magic `0xd00dfeed`, `totalsize`, the offset and size of the two blocks below, the version), then:

- the structure block, a stream of tokens: `BEGIN_NODE` followed by the node's name, `PROP` followed by the value's length, the offset of the property's name in the strings block and the value, `END_NODE`, `NOP` and a final `END`. Names and values are padded to 4 bytes. All the properties of a node come before its first child;
- the strings block, the NUL-terminated property names.

`src/device_tree.rs` walks the blob in place, with no allocation:

- `DeviceTree::from_addr` checks the magic, then builds one byte slice of `totalsize` bytes. It is the only unsafe code: everything after it goes through checked slice accesses in `DeviceTree::from_bytes`, so a malformed blob is an `Error`, not undefined behavior in the parser. A blob older than version 17 (what QEMU and `dtc` write), or not backward compatible with it, is refused.
- `Nodes::next_node` returns the nodes one by one, parents first. A `Node` is a name, a depth and a position in the structure block: `Node::property` scans the node's properties for a name each time it is called.
- `Node::reg` decodes the first entry of the node's `reg` property into an address range. The number of 32-bit cells of the address and of the size is given by the parent node's `#address-cells` and `#size-cells` (2 and 1 when the parent has none), so `Nodes` keeps the pair of every open node, in an array of 16 levels (QEMU virt nests 5). One or two cells are supported.
- Five lookups, one pass over the tree each: `find_mmio(compatible)` returns the `reg` of the first node whose `compatible` list holds the string, or `None` when there is no such node, for a device a machine may lack, `mmio(compatible)` the same with `Missing` as an error, `memory` the `reg` of the node with `device_type = "memory"`, `timebase_frequency` the `timebase-frequency` of `/cpus`, which must not be 0, and `hart_count` the number of nodes with `device_type = "cpu"`, which must not be 0 either.
- `mmio_device(compatible, matches)`, also built on `find`, is for a device that appears several times, as the VirtIO slots do: it returns the first node whose `compatible` list holds the string and whose `reg` the `matches` closure accepts, as an `MmioDevice` (the node's `reg` and its `interrupts`), or `None`. `interrupts` is only read on the node that is kept, and must be one cell, which is what the PLIC's `#interrupt-cells` says: the parser does not follow `interrupt-parent` to check. The number is not validated here: `plic::Source::new` does that.

The walk is a loop over an explicit array, not a recursion: it runs on the boot page table, under which a kernel stack overflow is silent.

`probe` in `src/main.rs` calls the lookups and returns a `Platform`, a plain struct that `kmain` keeps on its stack. Its ranges are physical addresses, as the tree gives them, and so is the address of the blob in `a1`: `probe` and `kmain` convert each one with `paging::physical_to_virtual` where they hand it to a driver, to the parser or to the page allocator, except the block device's slot, which `virtio_block::init` takes as the tree gives it and converts itself (see "The upper half" in "Virtual memory").

| Field | Node on QEMU virt | Found by | Used by |
|-------|-------------------|----------|---------|
| `uart` | `/soc/serial@10000000` | `compatible` holds `ns16550a` | `uart::init`, the kernel's mapping |
| `test_device` | `/soc/test@100000` | `compatible` holds `sifive,test0` | `test_device::init`, the kernel's mapping |
| `ram` | `/memory@80000000` | `device_type` is `memory` | `page::Allocator::new`, the kernel's mapping |
| `timebase_frequency` | `/cpus` | name and depth | `timer::init` |
| `hart_count` | `/cpus/cpu@0` and the following | `device_type` is `cpu` | `hart::start_others` |
| `plic` | `/soc/interrupt-controller@c000000` | `compatible` holds `riscv,plic0` | `plic::init`, the kernel's mapping |
| `mswi` | `/soc/mswi@2000000`, or `/soc/clint@2000000` without the ACLINT, or `None` | `compatible` holds `riscv,aclint-mswi`, or else `sifive,clint0` | `hart::start_others`, the kernel's mapping |
| `sswi` | `/soc/sswi@2f00000`, or `None` | `compatible` holds `riscv,aclint-sswi` | `sswi::init`, the kernel's mapping |
| `block_device` | one of `/soc/virtio_mmio@10001000` to `@10008000`, or `None` | `compatible` holds `virtio,mmio`, and the slot's registers say it is a block device | `virtio_block::init`, the kernel's mapping |
| `device_tree` | | `dtb` and the header's `totalsize` | `page::Allocator::new`, which skips it |

The order matters. Until `uart::init` runs there is no console: `uart::print` drops its output, and until `test_device::init` runs `test_device::power_off` writes nothing. So `probe` looks the UART up first and sets it up at once, then the test device, then the rest. For the block device it reads two registers of each VirtIO slot until the first that holds one (`virtio_block::is_block_device`, see "Block device"): the tree lists the eight slots whether or not a device sits behind them. No block device is not an error. An error before the UART is found (bad header, no `ns16550a` node) panics silently. A missing test device is printed, but nothing can power QEMU off. An error in a later lookup is printed and, under `boot-test`, powers QEMU off.

The parser cannot check that the tree describes the machine it runs on: a well-formed tree with a wrong `reg` makes a driver write to that address. That is why `uart::init`, `plic::init`, `sswi::init`, `test_device::init`, `virtio_block::is_block_device` and `virtio_block::init` are unsafe, and why `probe` requires a tree that describes this machine.

The trap handler cannot reach `kmain`'s stack, and the panic handler must not take a lock, so each driver keeps the one value it needs in an atomic of its own, written once by its `init`: the base address in `uart`, `plic`, `sswi` and `test_device`, the frequency in `timer`. Another hart sees them because it reads `KERNEL_SATP` first (see "Harts"). The block driver is the exception: its state is behind a `SpinLock` (see "Block device"), and the panic handler does not use it.

Not handled, because QEMU virt does not need it:

- `ranges`: a child's `reg` is taken as a physical address. That is right under a bus whose `ranges` is empty, as `/soc` is.
- Several memory nodes, or several entries in one `reg`: only the first entry of the first memory node is used.
- The memory reservation block and `/reserved-memory`: the first is empty and the second absent. The only reserved range is the blob itself.
- The harts' ids: a cpu node's `reg` is its hart id, with no size cell, which `Node::reg` does not read. The nodes are counted and the ids taken to be `0..count`.
- The UART's interrupt number and the PLIC contexts (`interrupts-extended`), still constants in `src/plic.rs`, and `interrupt-parent` and `#interrupt-cells`: an `interrupts` of one cell is taken as a PLIC source.

## Traps

A trap is the CPU leaving the current instruction stream: an exception (caused by the current instruction) or an interrupt (from outside). Exceptions and the supervisor software, timer and external interrupts are delegated to S-mode, so the hardware:

1. writes the cause to `scause` (bit 63 set for interrupts), the faulting PC to `sepc`, and extra detail to `stval` (bad address, or the illegal instruction's encoding);
2. records the interrupted mode in `sstatus.SPP` (0 for U-mode, 1 for S-mode) and clears `sstatus.SIE`, so no interrupt nests inside the handler;
3. jumps to `stvec`.

`trap::init` points `stvec` at `trap_entry` (direct mode: one handler for every cause). `trap_entry` (`global_asm!` in `src/trap.rs`) must find a valid stack before it can save anything: a trap from U-mode arrives with the user's `sp`, and a trap from the kernel may be the kernel stack overflowing. `sscratch` solves it: it holds the stack pointer the next trap starts on, the top of the hart's trap stack while the kernel runs and the kernel stack pointer while U-mode runs. Each hart has its own `stvec`, `sscratch` and stacks, and calls `trap::init` once.

Wherever a trap starts, the 16 bytes above it are the hart's slot: the value `sscratch` holds while that hart runs kernel code, then the hart's id. `trap::init` writes the slot at the very top of the hart's trap stack, with the slot's own address as the first word, and points `sscratch` at it: the top of the trap stack, for a trap, is the slot. `enter_user` pushes a copy of it on the kernel stack before it leaves for U-mode. So `trap_entry` finds both words at the same offset from its frame on either stack, with no test, and needs no register to know which hart it is on.

1. `trap_entry` swaps `sp` and `sscratch`: `sp` is now the stack for this trap, with no test and no free register needed.
2. It pushes a `TrapFrame`: the 31 integer registers `x1` to `x31`, the interrupted `sp` (read back from `sscratch`) included, then `sepc`. All the registers are saved, not only the caller-saved ones, because they belong to the user program. It loads the slot's two words from above the frame: the first goes to `sscratch`, the second to `tp`, which held the process's value and is saved in the frame (see "Harts"). The hart is now in the kernel.
3. It calls the Rust `trap_handler` with a pointer to the frame, which the handler may change.
4. If `sstatus.SPP` says the trap returns to U-mode, it puts the kernel stack pointer back in `sscratch`. It writes the frame's `sepc` back to the CSR, restores the 31 registers, `sp` last, and runs `sret`, which returns to `sepc` in the mode held in `SPP`.

Which stack a trap runs on follows from the rule:

| Trap taken from | Stack |
|-----------------|-------|
| U-mode | the kernel stack, at the depth `enter_user` left it |
| S-mode: `kmain`, or the handler of a U-mode trap | the trap stack, from its top |
| S-mode, already on the trap stack | the trap stack again, from its top: the outer frame and the outer handler's stack are overwritten, the slot above them is not |

A kernel stack overflow is a store page fault on the guard page (see "Memory map"), taken from S-mode: the handler runs on the trap stack and panics with the fault. Overwriting the outer frame in the last case loses nothing: the outer trap's `sstatus` is already gone, its `sepc` is only in the frame being overwritten, and every trap the handler can take panics (interrupts are masked and it never runs `ebreak`), so the outer trap is never resumed.

The frame is everything U-mode needs to resume, so the handler changes where a trap returns by writing the frame: it advances the frame's `sepc` to skip an instruction, writes `a0` to return a system call's result, and replaces the whole frame to return into another process (see "Scheduler"). `sstatus` stays in its CSR, not in the frame: every process runs in U-mode with the same `sstatus`, and a trap taken inside the handler never returns to it. Returning would need the outer `sstatus`, so the handler must never run an `ebreak` itself.

`trap_handler` handles:

- the supervisor software interrupt: clears it (`sswi::clear_pending`) and returns to the process. It was sent to wake the hart while it idled, and the hart took a process before it slept (see "Harts"): nothing is left to do;
- the supervisor timer interrupt: re-arms the hart's timer and switches to the next ready process (`Scheduler::switch`, see "Scheduler"). It prints nothing: a line every second would land in the middle of what the user types at the shell's prompt. It panics if the interrupt was taken in S-mode: the frame would be the kernel's, not a process's;
- the supervisor external interrupt: claims the source from the PLIC, runs its driver (`uart::handle_interrupt` or `virtio_block::handle_interrupt`), then completes it. See "External interrupts" below;
- breakpoints from S-mode: advances the frame's `sepc` past the `ebreak` (2 or 4 bytes, from the instruction's low bits). A breakpoint from U-mode panics, like every exception from the user program other than `ecall` and a page fault (see "Invariants to keep in mind");
- environment calls from U-mode (`scause` 8): panics unless `satp` holds the current process's root table (see "Processes"), advances the frame's `sepc` by 4, past the `ecall`, then runs the system call with `syscall::handle` (see "System calls"). `sepc` is advanced first because `yield` and `exit` replace the frame with the next process's, `exec` with the new program's, and `fork` copies it for the child;
- page faults from U-mode (`scause` 12, 13 and 15: an instruction fetch, a load, a store, with the address in `stval`): panics unless `satp` holds the current process's root table, then `user_page_fault` asks the process's address space to resolve the fault (`AddressSpace::resolve_fault`, see "Virtual memory"), with `scheduler::SCHEDULER` held and `page::ALLOCATOR` locked inside it. When it does, the handler returns without touching the frame: `sepc` still points at the instruction that faulted, and the `sret` runs it again. When it does not, the process is ended (see below). A page fault from S-mode panics.

Every other cause panics with the hart's id, the cause's name, `scause`, `sepc` and `stval`, and, when `stval` is in the guard page under that hart's kernel stack (`hart::stack_guard`), with `in the guard page of its kernel stack`: a kernel stack overflow reads as one, and the boot test checks it without reading an address (see "Boot test").

A trap usually ends with the frame of a process to return to. One does not: a process that exits, or is ended by a fault, while every other process runs on another hart leaves its hart with nothing to run. The arms of `trap_handler` say which with a `scheduler::Next`, `Resume` or `Idle`, which `syscall::handle` and `user_page_fault` return and `syscall::end_current` decides. On `Idle`, `trap_handler` calls `scheduler::run` instead of returning (see "Scheduler"). It does so itself, at its end, and not `end_current` where the decision is made: `run` abandons the stack, and a guard still alive in a frame between the two would never be dropped.

### A fault that ends a process

A page fault the kernel does not resolve is the program's bug, not the kernel's: an address in no region of the process, an access its region does not allow (a store to its code), or no page left for a page that is the process's. `user_page_fault` prints `process N killed: <cause> at <stval>, sepc <sepc>: <error>`, the error being `bad address` or `out of memory`, drops the scheduler's guard and calls `syscall::end_current(frame)`, the path `exit` takes after its own line (see "System calls"): the process is freed with the verdict on its pages, and the frame becomes the next ready process's, or the hart idles. There is no status: nothing reads one yet. The last process is replaced with the shell, as when it exits, so a program that faults is started again by nobody but the user; when it is the shell that faults, the kernel powers off. A last process ended for want of a page still holds every page it took when the shell is loaded in its place, so that load fails too and the kernel powers off: nothing caps what a process takes lazily yet.

## User mode

The user programs are the binaries of the `user` crate: `#![no_std]`, `#![no_main]` Rust programs, each built as an ordinary ELF64 executable and written to the disk image as a file (see "Build pipeline"). The kernel image holds none of them: the kernel reads a program from the disk when it creates a process and when a process calls `exec`. `user/linker.ld` links each one at `0x4000_0000` (`paging::USER_START`), with `.text`, `.rodata` and `.data` and `.bss` each starting on a page boundary, so the linker writes one loadable segment per permission: read-execute, read-only and read-write, the last two only when the program has such data. The crate's library (`user/src/lib.rs`) holds what the programs share: the system calls, and the panic handler, which exits with status 2. `write`, `read`, `yield_now`, `fork`, `exec` and `exit` are safe functions, over slices where they take memory. They decode `a0` with `abi::Error`'s `TryFrom<isize>`: `write` and `read` return a `Result<usize, Error>`, `exec`, which only returns when it fails, returns the `Error`, as `std`'s `CommandExt::exec` does, and `fork` returns a `Result<Fork, Error>`, `Fork::Parent { child }` with the child's number or `Fork::Child`, so that the value 0 is not a number a caller can mistake for a process's. `yield_now` returns whether another process got the processor. A negative value that is no error of the ABI means a kernel from another build, and panics. Under them, `system_call(number, arguments)` is the bare `ecall`, and unsafe: with `read` the kernel writes the memory the arguments name, behind any reference to it.

The two processes of the boot start in the program `user` (`user/src/main.rs`), told apart by their arguments: `_start(text, length)` receives the address of the process's text in `a0` and its length in `a1`. It first sets `tp` to -1, which is no hart's id (see "Harts"). It writes the text and yields, twice, so the lines of the two processes alternate. Then it makes eleven system calls that must fail. Eight go through `system_call`, since no slice can name their arguments:

- a `write` of 16 bytes from 8 bytes below the top of its stack: the range starts on its first stack page and runs into the page above it, which is in no region. The program finds the top of its stack from its arguments: the text ends there;
- a `write` of 16 bytes from `0xffff_ffc0_8000_0000`, where `linker.ld` links the kernel image: refused as every address outside the lower half is, before any table is read;
- a `write` of 8 bytes from the first stack page's last 8 bytes with bit 63 set: a non-canonical address whose Sv39 index bits are those of a mapped user page (see "Virtual memory");
- system call 0 (`abi::UNASSIGNED`);
- an `exec` of a name of `usize::MAX` bytes, longer than the kernel's buffer for a name;
- an `exec` whose name is at that same address of the kernel's, which the process cannot read;
- a `read` of 16 bytes into its own code, at `_start`: a user page the process can read and not write, which a check of the `R` bit alone would accept;
- a `read` of 16 bytes from 8 bytes below the top of its stack: the range starts on a writable page and ends on one in no region, and nothing has been received, so only a check of the whole range before the copy refuses it.

and three through `exec`:

- the name `missing`, which no file has;
- `hello.txt`, a text;
- `truncated`, the first 4096 bytes of the program's own file: the headers without the segments they describe.

It compares each result with the error it expects. If all eleven match, it calls `exec` with the name `second`, which only returns when it fails: the program exits with status 1 if a result did not match or if that `exec` returned (2 if it panics). The round counter is a static with an initial value and the count of unexpected results a zeroed static, so the program has a `.data` and a `.bss`: it only behaves if the kernel copied the first and zeroed the second. `.bss` starts on a page of its own, so the read-write segment is two pages, the second with no byte in the file: the loader does not map it, and the first read of the count is a load page fault that the kernel resolves with a zeroed page (see "The ELF loader"). Each process of the boot takes that fault once. The alignment also keeps the layout valid for a program with no `.data`. The system call numbers and the error values come from the `abi` crate, which the kernel and the program both depend on. The registers only survive the other process's turn because the kernel saves and restores them. Started from the shell, the program receives an empty text: it writes nothing, and the rest is the same.

`second` (`user/src/bin/second.rs`) is the program `user` replaces itself with. It writes `hello from the second program` and exits with status 0. It receives an empty text, which it does not read.

`faults` (`user/src/bin/faults.rs`) shows the two kinds of page fault, and is run from the shell. It finds the top of its stack in `a0`, where a program started by `exec` has its empty text, and knows the stack is 16 pages, a constant it repeats from the kernel. It first calls `exec` with a name of one byte, 8 pages below the top, on a page it has not touched: the kernel must allocate the page to read the name, a zero byte, which no file has. Then it has an array of three pages on its stack, writes a byte to each page and reads them back: the stack pointer starts in the only stack page the loader mapped, so the array reaches below it, and its pages are allocated by store page faults. It writes `touched its stack below the first page` when the sum of the bytes is right. Then it stores to the lowest byte of the stack's region and writes `touched the lowest page of its stack`, and stores to the byte under it, on the page that is in no region: the kernel ends it there (see "Traps"), and the `exit(1)` after the store is never reached.

`harts` (`user/src/bin/harts.rs`) keeps two processes ready for as long as the user likes, which is what lets a second hart take one (see "Scheduler"). It forks. The parent writes `two processes until a key is pressed`, then polls `read` and yields, as the shell does at its prompt, and exits with status 0 once a byte has arrived. The child yields until it is the only process, as the parent of `fork` below does, and exits with status 0. With one hart the two take turns on it. With more, the `fork` wakes an idle hart, which takes one of them at once: the kernel prints `hart N runs process M`. The parent's buffer for the byte is on its stack, a page it shares with the child since the `fork`, so the kernel's write goes to a copy (see "Virtual memory").

`fork` (`user/src/bin/fork.rs`) shows a process that creates another, and is run from the shell too. It has a static, `VALUE`, that holds 1, in `.data`, and calls `fork`:

- the child writes 2 to `VALUE`, and writes `child wrote 2 and reads 2` when it reads 2 back. Then it stores a byte to its own code, at `_start`, a page of a region it may read and execute: the kernel ends it (see "Traps");
- the parent first waits for the child to be gone, with `while yield_now() {}`: `yield` returns 0 once the parent is the only process (see "System calls"). It then reads `VALUE`, and writes `parent still reads 1` when it does: the child's store went to a page of the child's own. Last it writes 3 to `VALUE` and reads it back, a store to a page it is the last owner of, and exits with status 0.

The wait is what orders the lines: the parent prints nothing while the child exists, so the output is the same wherever the timer switches the two. It is the minimum that shows `fork` without `wait`: it waits for every other process, not for the child, which is the same thing while the shell runs one program at a time.

### The shell

`shell` (`user/src/bin/shell.rs`) is another program on the disk. The kernel runs it when the last process exits (see "System calls"). It writes the prompt `> `, reads a line and calls `exec` with the line as a file's name:

- the program of that name replaces the shell in its process. When it exits or is ended by a fault, it is the last process again, and the kernel runs the shell again: that is how the shell gets the processor back without calling `fork` or having a `wait`. A shell is therefore always a new one, and keeps nothing from one command to the next;
- when `exec` returns, there is no such program: the shell writes `<name>: <error>`, with the text of `abi::Error::as_str`, and prompts again;
- an empty line prompts again, and the line `exit` ends the shell with status 0, which powers the kernel off.

The whole line is the name: there are no arguments. The console is raw (see "External interrupts"), so the shell does the line editing. `read_line` reads one byte at a time: `read` returns 0 when nothing has arrived, and the shell then calls `yield` and tries again. Enter is `\r` from a terminal and `\n` from a pipe, and both end the line. Backspace (`0x08` or `0x7f`) erases the last byte and writes `\b \b`, and does nothing on an empty line. A printable ASCII byte is kept and echoed while the line has room, 48 bytes (`mretfs::NAME_SIZE`), the longest name a file can have. Every other byte is dropped without an echo, so the escape sequence of an arrow key cannot end up in a name unseen, though its printable bytes do.

Not there yet: arguments, a search path, a way to wait at the prompt without spinning (see "Scheduler").

### The ELF loader

A program's file comes from the disk, and the kernel treats it as untrusted: nothing says that the build of this kernel wrote it. No buffer can hold a whole file (see "Filesystem"), so the loader never has one: it reads the headers from the start of the file, checks them, then reads each segment from the file into the pages it maps.

`Elf::parse(prefix, file_size, allowed)` (`src/elf.rs`) is given the file's first 1024 bytes (`elf::PREFIX_SIZE`), or the whole file when it is shorter, and the file's size. It reads nothing else and does no I/O, so it can run on the host with a slice (roadmap T). It reads the prefix in place, as `src/device_tree.rs` reads the device tree: every field is read with `from_le_bytes` from a checked slice, never through a struct cast, and a bad file is an `elf::Error`, not a panic. It checks everything before anything is mapped, and returns an `Elf`: the entry point and at most 8 `Segment`s (an address, the offset and the size of its bytes in the file, a size in memory, permissions). The ELF header and the program header table must end inside the prefix. 1024 bytes hold the header and 17 program headers, and the programs here have 4 or 5. The prefix is a buffer on the kernel stack: a whole page there would make a frame large enough to step over the guard page.

| Check | Error |
|-------|-------|
| the file starts with `\x7fELF` | `BadMagic` |
| 64-bit, little-endian, program headers of 56 bytes each | `UnsupportedFormat` |
| `e_type` is `ET_EXEC`: no position-independent executable, no relocation | `UnsupportedType` |
| `e_machine` is `EM_RISCV` | `UnsupportedMachine` |
| the header and the program header table end inside the file, and each segment's `p_offset + p_filesz` does not overflow and is at most the file's size | `Truncated` |
| the program header table, when it is inside the file, ends inside the prefix | `ProgramHeadersPastPrefix` |
| no `PT_INTERP`, `PT_DYNAMIC` or `PT_TLS` program header | `UnsupportedSegment` |
| `p_flags` is read, read-write or read-execute: nothing writable is executable, and a page table entry cannot say write-only | `BadPermissions` |
| `p_filesz <= p_memsz`, `p_vaddr + p_memsz` rounded up to a page does not overflow, `p_vaddr` and `p_offset` are congruent modulo the page size | `MalformedSegment` |
| every page the segment touches is inside `allowed` | `SegmentOutOfRange` |
| the segments come by ascending address and no two share a page | `Overlap` |
| at most 8 loadable segments that take memory | `TooManySegments` |
| `e_entry` is inside a read-execute segment | `BadEntry` |

Only `PT_LOAD` program headers become segments. One with `p_memsz` 0 is skipped, and every other type is ignored (the linker writes `PT_GNU_STACK` and `PT_RISCV_ATTRIBUTES`). The ELF specification requires loadable segments in ascending order, so comparing each one with the end of the previous one is the whole overlap check, and two segments on one page are refused instead of mapped with the union of their permissions. Section headers are never read.

The kernel no longer shows a refusal by itself: the program `user` does, through `exec` (see above). `hello.txt` is refused with `BadMagic` and `truncated` with `Truncated`, and both reach the process as `NotExecutable`. `Truncated` is the check this step rewrote: a segment's bytes used to be a slice of the file, and are now an offset and a size compared with the file's size. Without that check the load of `truncated` would fail later, on a read past the end of the file, and the process would get `Io`, which the program counts as an unexpected result. The other errors are not exercised until the parser has host unit tests (roadmap T), `SegmentOutOfRange` included, the check that keeps a segment off the stack.

`user::load(space, pages, file, text)` loads the program in `file`, a `filesystem::File`, into a process's address space and returns the frame it starts from. It fails with a `user::Error`: `File` (a `filesystem::Error`), `Format` (an `elf::Error`) or `OutOfMemory`.

- it reads the prefix with `File::read_exact_at` and calls `Elf::parse` with `user::SEGMENT_RANGE`, so nothing is mapped for a file that is refused;
- for each segment, it records the pages the segment touches as a region of the address space, with the segment's permissions (`AddressSpace::add_region`, see "Virtual memory"), maps a new page with `map_user` at each of them, and reads the part of the segment's bytes that lands in that page from the file straight into the page, through the kernel's own mapping of it (`File::read_exact_at`). Pages come zeroed from the allocator, so the bytes from `p_filesz` to `p_memsz` (`.bss`) and the rest of the last page read as zero;
- a page of a writable segment with no byte in the file is not mapped: it is allocated, zeroed, when the program first touches it (see "Lazy allocation" below). Such a page of a read-only or executable segment is mapped at once;
- it records the stack as a region of 16 pages (`STACK_PAGE_COUNT`), maps the first one, the highest, and copies `text` to its top;
- it runs a data `fence`. The code was written through the kernel's mapping of the pages, and a page may have held another program's code before: instruction fetch is only guaranteed to see those stores after a `fence.i`, which the hart that runs the program executes in `Process::resume`, and which only covers another hart's stores once that hart has run a data fence.

| Virtual address | What | Permissions |
|-----------------|------|-------------|
| `0x4000_0000..` | the program's segments, where its ELF file places them, inside `user::SEGMENT_RANGE` (`0x4000_0000..0x7ffe_e000`) | those of each segment, user |
| `0x7ffe_e000` | one page in no region, never mapped | |
| `0x7ffe_f000..0x7fff_f000` | the stack's region, 16 pages from `user::STACK_LIMIT` to `user::STACK_TOP`; the highest page is mapped by the loader, with the text at its top and the stack growing down from below it, the others at their first touch | read, write, user |
| `0x7fff_f000` | the last page of the user range, in no region, never mapped | |

The stack sits at the top of the user range, away from the addresses a program is linked at, and `user::SEGMENT_RANGE` stops one page below its limit: a segment that would overlap the stack is outside the allowed range. The page above the stack is in no region so that a range running past the top of the stack is refused, and the page below its limit so that a stack that grows past 64 KiB faults on an address that is not the process's, which ends it, instead of running into a segment. It is one page: a single frame larger than 4 KiB can step over it.

### Lazy allocation

A process does not get all its memory when it is loaded. The loader maps what the file fills and the first stack page, and records the rest as regions: the first access to a page of a region that is not mapped is a page fault, which `AddressSpace::resolve_fault` resolves by mapping a zeroed page with the region's permissions (see "Virtual memory"). Two kinds of page are left to that first touch, both zero-filled: the 15 stack pages below the first, and the pages of a writable segment that hold no byte of the file, `.bss` beyond the page it shares with `.data`. A process that never touches them never takes them, and `page::Allocator` zeroes a page when it hands it out, so the program cannot tell.

Nothing is read from the disk at a fault: a page with bytes in the file is always mapped by the loader. That would make the fault handler wait for the block device inside a trap, and the programs here are a few pages. A page of a read-only or executable segment is never left to the first touch either: the first touch of an executable page can be a fetch, and a page the kernel has just zeroed needs a `fence.i` before U-mode executes it.

The frame is `TrapFrame::at_entry` with the program's entry point, the stack pointer just below the text and 16-byte aligned, and the text's address and length as the two arguments. The kernel hands the text over on the process's own stack, where `write` can read it, the way arguments will be passed later. A program started by `exec` receives an empty text: its address is `user::STACK_TOP` and its length 0. `load` panics if the text is larger than half a page, to leave room for the stack in its first page.

The program runs at the addresses it was linked at, so it need not be position independent. Its pages only exist in the process's address space (see "Processes"): the kernel's own page tables do not map them. When loading fails, `Process::new` and `Process::replacement` free what was already mapped (see "Processes").

`trap::enter_user(frame)` never returns. It pushes the hart's slot, `sscratch` and `tp`, on the kernel stack (see "Traps"), saves the kernel stack pointer in `sscratch`, clears `sstatus.SPP`, sets `sepc` from the frame, points `sp` at the frame and jumps to `trap_return`, the end of `trap_entry`, which restores `sepc` and the 31 registers from the frame and runs `sret`. It runs each time a hart leaves its idle loop with a process (see "Scheduler"). The frame it is given is the process's: the one `TrapFrame::at_entry` built for a process that has not run, with the entry point, the stack pointer, the two arguments, and zero in every other register, so no kernel value leaks, or the one a trap saved. It does not touch `satp`: the idle loop switches to the process's address space before calling it. The hart's kernel stack, from where the idle loop left it, becomes the stack of every trap from U-mode until the hart idles again.

In U-mode the hart takes supervisor interrupts whatever `sstatus.SIE` holds, so the timer and the UART keep working while the user program runs, and the kernel never sets `SIE`. `timer::init_hart` clears `scounteren`, so every counter (`cycle`, `time`, `instret`) is closed to U-mode: reading one is an illegal instruction, which panics the kernel, as every exception but a page fault still does.

## Processes

A `Process` (`src/process.rs`) is a user program, the address space it runs in and its state while it does not run: an `AddressSpace` and a `TrapFrame`. `kmain` creates two, which the scheduler runs in turn (see "Scheduler"); once they have exited there is one, which runs the shell or the program the shell replaced itself with, and the processes that program creates with `fork`.

`Process::new(kernel, pages, file, text)` builds the address space with `AddressSpace::process` and calls `user::load` on it with `file`, the program's file on the disk, which returns the frame the process starts from (see "User mode"). The address space counts the pages it takes from the allocator, here and at each later fault, which `Process::free` checks. `kmain` looks the file `user` up once and gives each process that file and its own text from `PROCESS_TEXTS`, so the file is read from the disk once per process. A process that has never run and one that was interrupted are the same thing, a frame to restore.

A process's address space holds its user pages and every mapping of the kernel, so a trap from U-mode needs no `satp` switch: the trap vector, the kernel stack, the trap stack, the MMIO blocks and the free RAM behind `page::ALLOCATOR` are at the same addresses as in the kernel's own space, without the `U` bit, so U-mode faults on them.

The kernel's mappings are shared, not rebuilt. `AddressSpace::process` allocates a root table and copies the kernel root's 512 entries into it, so both roots point at the same lower-level tables. A process costs one root table plus what its user pages need (three tables, one page per page of the program's segments that the file fills, three or four today, and the first stack page, then one page per page it touches for the first time), not the tables of the whole mapping of physical memory. Both processes map their pages at the same user addresses, each under its own root. Sharing rests on one split of the root table:

| Root entry | Virtual addresses | Holds | Tables owned by |
|------------|-------------------|-------|-----------------|
| 0 | `0x0..0x4000_0000` | nothing | |
| 1 (`USER_ROOT_INDEX`) | `0x4000_0000..0x8000_0000` | user pages | each process |
| 2 to 255 | the rest of the lower half, up to 2^38 | nothing | |
| 256 to 511 | `0xffff_ffc0_0000_0000..`, the upper half | physical memory at `PHYSICAL_MEMORY_OFFSET`: the MMIO blocks under entry 256, the kernel image and RAM from entry 258 | the kernel's address space |

The lower half is the processes' and the upper half the kernel's (see "The upper half" in "Virtual memory"). The user range is still the one gigabyte of root entry 1: the rest of the lower half is free for it to grow into, and nothing uses it yet.

`map` panics on a user mapping outside root entry 1 and on a kernel mapping below the upper half, and `AddressSpace::process` panics if the kernel root holds an entry in the lower half. So a user page can never land in a table that another address space sees. The tables processes share with the kernel are not written after `KernelSpace::new` returns: `direct_map` is private, and `map_user` only writes under root entry 1, which is never shared. The kernel's space is a type of its own, `KernelSpace`, which has no `map_user`, so nothing maps a user page into it.

Two methods are all the scheduler needs. `Process::suspend(frame)` copies the frame of the trap that interrupted the process into it. `Process::resume` activates the process's address space (`AddressSpace::activate`: `satp` and the two `sfence.vma`), runs a `fence.i`, since another hart may have loaded the program or run it last, and returns the saved frame, so `satp` never changes without the frame that goes with it. `Process::satp` is the value `satp` holds while the process runs, `Process::read_user`, `Process::write_user` and `Process::prepare_write_user` reach the process's memory for a system call, and `Process::resolve_fault` resolves a page fault of the process (see "Virtual memory").

### Replacing a process's program

`exec` does not change a process in place. It builds a second `Process` and puts it in the first one's slot, so a process is the old program or the new one, never a mix of both, and a failure leaves the old one untouched. `Process::replacement(pages, file, is_shell)` builds that second process as `new` does, with its own regions and its own count of pages, except for where the root table comes from: `AddressSpace::empty_sibling` copies the root of the process that calls `exec` and empties root entry 1. Every process root holds the kernel root's entries outside entry 1, so the copy is what `AddressSpace::process` would build, and the kernel's `KernelSpace` stays a local of `kmain`, which the trap handler cannot reach. `Scheduler::replace_current` then puts the new process in the slot and activates its space, and `exec` frees the old process (see "Scheduler" and "System calls"). `is_shell` is kept in the process and returned by `Process::is_shell`: the caller says whether the file is the shell, and `exit` reads it to tell the shell from the programs it runs. A process `kmain` created is never the shell.

### Forking a process

`fork` gives a process a child: a second `Process` that runs the same program from the same point, in an address space of its own that starts as a copy of the parent's. `Process::fork(pages, frame)` builds it from `AddressSpace::fork` and from the frame of the parent's system call, with 0 in `a0`; it is the shell when its parent is.

No page is copied then. `AddressSpace::fork` builds a root with `empty_sibling`, copies the regions, and walks the parent's user leaves once. For each, it finds the entry's place in the child (`level0_slot_or_alloc`, which allocates the child's tables), writes the entry there, tells the allocator that the page has one more owner (`page::Allocator::add_owner`), and writes the entry back in the parent. The entry is the parent's own for a page that was not writable, code and constants: both processes read the same page for ever. For a page that was writable it is `Entry::copy_on_write`: `W` cleared and `PTE_COPY_ON_WRITE` set, bit 8 of the entry, one of the two the hart leaves to software. So after `fork` neither process can write a page they share, and the first store to one is a page fault that `resolve_fault` resolves with a copy (see "Virtual memory"). A page not allocated yet is in neither: each process takes its own at its first touch.

The walk ends with an `sfence.vma`: the parent's space is the one this hart's `satp` holds, and no other hart's, the hart may have cached its entries with `W`, and the parent must not write a shared page through such a translation. The child's first run activates its space, which flushes.

A child costs a root and as many tables as the parent has, three for the programs here. When no page is left for one of them, `AddressSpace::fork` frees the child, which gives back its tables and its hold on each page it shared, and fails with `OutOfMemory`. The parent's entries that the walk had already marked stay marked, on pages that have one owner again: its first store to each takes a fault that sets `W` back without a copy. The parent is as U-mode saw it, with a few faults to come. That failure is not exercised.

### Freeing a process

A process that exits gives its memory back. `Process::free(pages)` consumes the process, calls `AddressSpace::free` and returns a `Freed`, from three numbers. `AddressSpace::page_count` is the pages the space owns, alone or with another: `AddressSpace` adds one for its root, one for each table `level0_slot_or_alloc` allocates and one for each user leaf, a page `map_user` maps at the load or at a fault, or one `fork` shares. `AddressSpace::free` returns how many pages its walk gave up. The allocator's count of free pages says how many of those went back to the list.

| `Freed` | When | Printed |
|---------|------|---------|
| `All` | the walk gave up `page_count` pages, and all went back | `returned every page it took` |
| `AllButShared` | the walk gave up `page_count` pages, and fewer went back: the others still have another owner, which nothing checks | `returned every page it took but the ones still shared` |
| `Miscounted` | the walk gave up another number of pages | `did not return every page it took` |

`AddressSpace::free` gives up every page the space owns, with `page::Allocator::free`, which returns a page to the list when its last owner gives it up:

1. it reads root entry 1 and, when it is in use, walks the table it points to with `free_table`: at level 0 each valid entry's page is given up, above it each valid entry's table is walked the same way, and a table is freed after its entries were read, since `free` overwrites a page's first word;
2. it frees the root.

No other root entry is read, so the tables shared with the kernel cannot be reached, and the kernel's own space cannot be freed at all: it is a `KernelSpace`, which has no `free`. Each page is given up once by each of its owners: `map` only writes leaves at level 0, every table under root entry 1 was allocated by `level0_slot_or_alloc` for this root alone (`AddressSpace::process` and `AddressSpace::empty_sibling` start a root with that entry empty), and each user leaf is a page `map_user` allocated for it, by the loader or at a fault, or a page `fork` counted this space as an owner of. A parent and its child may exit in either order: the pages they still share go back with the second. The walk still asserts that an entry above level 0 is a table and that a leaf has the `U` bit: `page::Allocator::free` accepts any page of free RAM, the kernel's tables and the heap's pages included. It recurses, two calls deep, on the kernel stack.

`free` panics if `satp` holds the space. After boot, `satp` only changes in `activate`, whose second `sfence.vma` flushes the translations of the space it leaves, so a space `satp` does not hold has no translation left in the TLB of this hart, the only one that held the space since its process last ran there (see "Harts"). `Scheduler::exit_current` therefore activates the next process, or the kernel's space, first and hands the exited one back, and `exit` frees it (see "System calls"). `Scheduler::replace_current` does the same with the process `exec` replaces. The last process is not freed by `exit`: when it runs a program, the shell replaces it and is freed as `exec` frees, and when it runs the shell, `satp` still holds its root when the kernel powers off, and there is no other space to switch to.

It is a method that takes the allocator, not a `Drop`: `kmain` creates the processes while it holds the `page::ALLOCATOR` guard, where a `Drop` that locked it would panic, the hart holding it already. A process or a space dropped without `free` leaks its pages silently. `Process::new` and `Process::replacement` call it when `user::load` fails, so a failed load leaves nothing behind: `map` links each new table into its parent before the next allocation, `map_user` frees its page when `map` then fails, so every page taken is the root, under root entry 1, or already freed. The boot exercises the path with a root and nothing else: the `exec` of `hello.txt` and of `truncated` fail before a page is mapped, and the private `Process::load` asserts that the allocator's count is back where it was. A failure with pages mapped (a disk error, no memory left) is not exercised.

Not there yet: a process that waits, for its child among other things (see "Scheduler"), a link from a process to its parent, and unmapping one page of a live address space.

## Scheduler

`scheduler::SCHEDULER` (`src/scheduler.rs`), a `SpinLock<Scheduler>`, holds every process in an array of 8 `Option<Process>` (`MAX_PROCESSES`), and `current`, the index of the process each hart runs, `None` for a hart that idles, where the trap handler can reach them: `current` and `current_mut` return the process of the hart that calls them. A process no hart runs is ready. A process's index is its number in the console output; when it exits its slot becomes `None`, so the numbers of the others do not change. `Scheduler::add` puts a process in the first empty slot and returns its number, so a number is used again once its process is gone. `kmain` adds the two processes of the boot with it, and `fork` each child. It is unsafe: the caller promises that the process was built from the kernel's address space, or from a process that was. That promise is what lets any hart activate any of them later.

One rule holds whenever the lock is released: the `satp` of each hart holds the address space of the process `current` names for it, or the kernel's when it names none. Every method that changes `current` moves `satp` before it returns, and a process is only ever named for one hart. It is what makes a process's space safe to change and to free without telling the other harts (see "Harts").

`scheduler::run` is where a hart runs processes, and never returns. `kmain` and `hart_main` end with it, and `trap_handler` calls it when its hart has no process left. It first points `sp` at the top of the hart's kernel stack: whatever was on that stack, `kmain`'s frame or the frames of a trap, is abandoned, so that the stack does not grow each time the hart idles. It is unsafe for that reason: a guard alive in an abandoned frame is never dropped, and its lock never released. Then it loops, in `idle`:

1. it arms the hart's timer: a tick that came while the hart slept is still pending and would end the next `wfi` at once, and a process taken at the next step gets a whole turn;
2. it clears the hart's software interrupt (`sswi::clear_pending`), before the next step and not after it (see "Harts");
3. in one statement, so that the guard is gone before the next step, it locks the scheduler and calls `claim_ready`, which names the first ready process as this hart's and calls `Process::resume` on it;
4. with a process, it prints `hart N runs process M` and calls `trap::enter_user` with the process's frame. `sstatus.SIE` is clear and `sscratch` holds the hart's slot at the top of its trap stack;
5. without one, it waits with `trap::wait_for_interrupt` (see "External interrupts"), and starts again.

What wakes an idle hart is its own timer, a second later at most, an external interrupt of its PLIC context, as a byte on the UART is for hart 0, or the software interrupt another hart sends it when a `fork` has made a process ready (`Scheduler::wake_idle_harts`, see "Harts"). So a child is taken at once when a hart idles, and waits for its parent's hart to switch when none does. On a machine without an SSWI nothing is sent, and the child waits for that switch or for an idle hart's next tick, whichever comes first.

A hart that has a process keeps going from one to the next without passing through `idle`: a process runs until it yields, exits, is ended by a fault or is interrupted by the hart's timer. On each timer interrupt, and on each `yield`, the trap handler calls `Scheduler::switch(frame)` with the frame `trap_entry` pushed, which:

1. suspends the hart's process with the frame;
2. resumes the next ready process: the first slot after that one, back to 0 after the last, whose process no hart runs (`next_ready`). The process just suspended is still named for the hart there, so it is not a candidate: when none is ready, the hart keeps it and the switch does nothing: no frame is copied and `satp` is not written. Otherwise `satp` now holds the root table of the process it resumes, which is now the hart's, and its saved frame is copied over the one on the kernel stack.

`trap_handler` returns, and `trap_entry` restores the registers and `sepc` from the frame as after any trap: the `sret` lands in the other process. So is the program an `exec` loads entered, with the frame `Process::replacement` built.

`exit` and a fault that ends a process call `Scheduler::exit_current(frame)` (through `syscall::end_current`), which takes the process out of its slot, now `None`, without suspending it: the frame on the kernel stack is its last state, and nothing resumes it. It returns the exited `Process`, whose address space `satp` no longer holds, for the caller to free (see "Processes"), and a `Next`:

- `Resume` when another process was ready: it is the hart's now, resumed as `switch` does;
- `Idle` when the others all run on other harts: the hart has no process, `satp` holds the kernel's address space, and the frame is stale. The trap handler then calls `scheduler::run`.

When no other process exists at all it changes nothing and returns `NoOtherProcess`: the hart still runs the process, and `exit` replaces it with the shell or powers QEMU off (see "System calls"). With one hart that is the only case in which nothing is ready, so the hart never idles after its first process.

`exec` calls `Scheduler::replace_current(process, frame)`, which puts the new process in the current slot, so it keeps the number and the turn of the one it replaces, resumes it on the same hart (`satp` moves to its address space, and the frame it starts from is written over the one on the kernel stack) and returns the old `Process` for the caller to free. It is unsafe for the reason `add` is. The trap handler runs on the old space's root until then, and on the new one's after: that is safe for the reason a switch is, the kernel's mappings being the same in both.

There is one kernel stack per hart, and the frame is copied, not the stack pointer switched. That is enough while a switch only happens at the end of a trap handler: the handler's own stack frames are gone by the `sret`, so nothing of the outgoing process is left on the kernel stack. The cost comes with a process that must wait inside the kernel, in the middle of a system call: its kernel stack frames would have to survive while another process traps onto the same stack. That step needs a kernel stack per process and a switch of stack pointers.

The switch does not touch `sstatus`: both processes were interrupted in U-mode, so `SPP` is already clear. The second `sfence.vma` of `activate` flushes the outgoing process's translations, which matters here: both processes use the same user addresses, and there are no ASIDs.

The table is in the static, not on the heap: a `Process` is about 500 bytes with its regions and its frame, a `Vec` of them could not grow past the one page the heap serves, and `fork` would have to allocate from the trap handler. Its size is the limit on processes: `add` panics when no slot is empty, since a process it could not keep would have to be freed, not dropped, so `fork` asks `Scheduler::is_full` before it builds the child and fails with `TooManyProcesses`. `exec` and the shell the kernel starts both reuse the slot of the process they replace, so the shell and every program it runs are process 1, which the last process of the boot left, and the first child of such a program takes slot 0, which the first one left.

`fork` does not switch: the parent keeps the processor, and the child runs when the idle hart that `fork` woke takes it or when its turn comes on the parent's hart, whichever comes first, from the frame `Process::fork` gave it.

Not there yet: a process that waits (every process in the table is always ready or running, so the shell polls `read` and yields in a loop, and QEMU uses a whole host core at an idle prompt), priorities, a hart a process prefers, `wait`. A `read` that waits needs no kernel stack per process if the call restarts: the kernel rewinds `sepc` to the `ecall`, marks the process as waiting and resumes it when a byte arrives.

## System calls

A process asks the kernel for a service with `ecall`: the system call number in `a7`, the arguments from `a0`, and the result back in `a0` when the `sret` returns to the instruction after the `ecall`. Every other register comes back unchanged. `syscall::handle` (`src/syscall.rs`) dispatches on `a7`:

| Number | Call | Arguments | Result in `a0` |
|--------|------|-----------|----------------|
| 1 (`WRITE`) | `write` | address in `a0`, length in `a1` | the number of bytes printed |
| 2 (`YIELD`) | `yield` | | 1 when another process exists, 0 when the caller is the only one |
| 3 (`EXIT`) | `exit` | status in `a0` | does not return |
| 4 (`EXEC`) | `exec` | address of a file's name in `a0`, its length in `a1` | does not return when it succeeds |
| 5 (`READ`) | `read` | address in `a0`, length in `a1` | the number of bytes received, 0 when none has arrived |
| 6 (`FORK`) | `fork` | | the child's number plus one in the parent, 0 in the child |

0 (`UNASSIGNED`) is never assigned. The numbers are constants of the `abi` crate (`abi/src/lib.rs`), which the kernel and the user programs both depend on, so there is one definition.

A call that fails returns a negative value in `a0`, the discriminant of `abi::Error`:

| Value | Error | When |
|-------|-------|------|
| -1 | `BadAddress` | a byte of a `write` range, or of the name given to `exec`, is not one the process may read, or a byte of a `read` range is not one it may write (see "Virtual memory") |
| -2 | `UnknownSystemCall` | the number is not in the table |
| -3 | `NotFound` | `exec`: no file has the name |
| -4 | `NotExecutable` | `exec`: `Elf::parse` refused the file |
| -5 | `Io` | `exec`: the disk or the filesystem failed while the file was looked up or read |
| -6 | `OutOfMemory` | `exec`: no page left for the new program; `write`, `read`, `exec`: no page left for a page of the range that the process had not touched yet, or for its copy of a page it shares; `fork`: no page left for the child's page tables |
| -7 | `TooManyProcesses` | `fork`: the scheduler's table is full |

A negative value never reads as a count of bytes. `abi` decodes it too: `Error`'s `TryFrom<isize>` returns the error whose discriminant is the value, or the value itself when there is none, and leaves what to do with that to the caller (see "User mode"). The process is not killed and the kernel does not panic: it prints `process N: system call M failed: <error>` and returns to the process. A call that succeeds prints nothing of its own, except `exit`, `exec` and `fork`. Only a page fault ends a process against its will (see "Traps").

- `write(address, length)` copies at most 256 bytes (`WRITE_BUFFER_SIZE`) into a buffer on the kernel stack with `Process::read_user` (see "Virtual memory"), then prints them to the UART, turning `\n` into `\r\n` as `println!` does. It returns how many it printed: a longer `write` is a short write, and the program calls again for the rest. A length of 0 prints nothing and returns 0 without checking the address. Copying first means a range that is bad anywhere in its first 256 bytes prints nothing; a bad byte past them is reported by the next call, which starts there. The scheduler lock is held for the copy only, with `page::ALLOCATOR` locked inside it since the copy may allocate a page the process has not touched yet, and the bytes are printed after the guards are dropped.
- `yield` calls `Scheduler::switch`, as the timer interrupt does: the process gives up the rest of its turn, and the next ready process runs at once on that hart. It returns 1, or 0 when there is no other process (`Scheduler::has_several`), ready or running on another hart, and the call did nothing. A 1 does not say that another process got the processor: the others may all be running on other harts. a process that loops until it gets 0 has waited for every other process to be gone, which is how a parent waits for its child until there is a `wait` (see "User mode"). The result is written before the switch, which replaces the frame.
- `exit(status)` prints `process N exited with status S`, with the status read as signed, and calls `end_current(frame)`, which a fault that ends a process calls too (see "Traps"). `end_current` calls `Scheduler::exit_current`: the process never runs again. With the scheduler's guard still held, it locks `page::ALLOCATOR`, frees the process with `Process::free` and prints `process N returned every page it took`, the same with `but the ones still shared` when another process still owns some of them, or `did not return every page it took` (see "Freeing a process"): a verdict, since the number of pages differs between the debug and release builds. The guard is held that long for the console: a process on another hart that waits for this one to be gone, with `yield`, sees it gone only once its last line is printed, so the order of the lines does not depend on the harts. `end_current` returns the `Next` of `exit_current`, which tells the trap handler whether the hart still has a process (see "Scheduler"). When it was the last process, no hart has anything to run, so `end_current` runs the shell in its place: it prints `no process left, starting shell` and replaces the process's program with the file `shell`, as `exec` does and with the line `exec` prints. The exited process is the caller whose root `empty_sibling` copies, which is how the kernel creates a process from the trap handler with no parent. When the last process is the shell itself (`Process::is_shell`), or when the shell cannot be loaded (`shell: <error>`), the kernel prints `no process left` and powers QEMU off with success through the test device, in every build. `cargo run` ends there too. A shell that crashes therefore ends the run instead of being started again for ever.
- `exec(name, length)` replaces the program of the calling process with the one in the file of that name. The name is bytes, not a `&str`: `exec` copies them with `Process::read_user`, as `write` does, into a buffer of 48 bytes (`mretfs::NAME_SIZE`) on the kernel stack. A longer length is `NotFound` without a read of user memory, since the file table cannot hold such a name. The rest is `replace_program(name, frame)`, which `end_current` also calls with the shell's name. It copies the `Filesystem` out of `filesystem::FILESYSTEM` and looks the file up with `find`. Then, with the scheduler's guard held and `page::ALLOCATOR` locked inside it, it builds the new process with `Process::replacement`, which reads the file from the disk (see "Processes"), and tells it whether the name is `shell`. Everything that can fail is done by then: `Scheduler::replace_current` makes the new process current, and the frame the `sret` returns from is the new program's first one, with an empty text. It drops the scheduler's guard, the allocator's being gone since the load, frees the old process with `Process::free` and prints `process N replaced its program and returned every page of the old one`, with `but the ones still shared` or `did not return` in the same cases: the verdict `exit` gives. When it fails, the process keeps its program, its memory and its frame, every page the new program took is freed, and the error comes back in `a0` like any other. `src/syscall.rs` maps the kernel's errors: a `filesystem::Error` is `NotFound` or `Io`, an `elf::Error` is `NotExecutable`. Nothing is passed to the new program yet.
- `read(address, length)` moves bytes the UART received into the process's memory, at most 256 (`READ_BUFFER_SIZE`), oldest first, and returns how many. It never waits: with nothing received it returns 0, which here means "nothing yet" and not the end of a file, the console having none. With the scheduler's guard held and `page::ALLOCATOR` locked inside it, it first makes every byte of the range, up to those 256, writable (`Process::prepare_write_user`: each must be one the process may write, and a page not touched yet is allocated), then takes the bytes from the input buffer into a buffer on the kernel stack (`uart::read_input`), then copies them out with `Process::write_user`. Preparing the whole range first makes the result the same whether or not a byte has arrived, and a call that fails takes nothing from the buffer. The price is two walks of the page table for the bytes that are copied, and a page allocated for a range in which nothing arrived. A length of 0 returns 0 without checking the address, as `write` does.
- `fork()` creates a process that runs the caller's program from the instruction after the `ecall`, with a copy of its memory (see "Forking a process"). With the scheduler's guard held, it fails with `TooManyProcesses` when the table is full, before anything is built, then builds the child with `Process::fork`, `page::ALLOCATOR` locked inside, adds it to the table and prints `process N forked process M`. The parent gets the child's number plus one, since 0 is a process's number and also what the child gets: the child's frame is the parent's with 0 in `a0`, so the child returns from the same `ecall` when its turn comes. Nothing is switched: before it drops the guard, `fork` wakes an idle hart to take the child (`Scheduler::wake_idle_harts`, see "Harts").

## Timer

mret uses the Sstc extension: S-mode writes the deadline to `stimecmp`, and the hart raises the supervisor timer interrupt (`sip.STIP`) while `time >= stimecmp`. No M-mode code runs after boot. Every hart arms its own: `stimecmp` exists once per hart. The older scheme, an M-mode handler that programs the CLINT's `mtimecmp` and forwards the interrupt to S-mode, is not needed, and neither is one for the interrupt between harts (see "Harts").

`time` counts at the `timebase-frequency` of the device tree, 10 MHz on QEMU virt. `timer::init` receives it and stores it in `TICKS_PER_SECOND`, where every hart finds it: hart 0 calls it before it starts the others.

- `timer::init_hart` arms the hart's first deadline, clears its `scounteren` so that U-mode reads no counter (see "User mode"), and enables its `sie.STIE`. Each hart calls it once, before `scheduler::run`: `stimecmp` holds an arbitrary value until the first write, so the interrupt may already be pending.
- `timer::arm` sets the `stimecmp` of the hart that calls it to `time + TICKS_PER_SECOND`. The trap handler calls it on a tick, and the idle loop before each sleep (see "Scheduler"). Writing `stimecmp` also clears the pending interrupt, so the handler must re-arm before `sret` or it traps again immediately. A late tick shifts the next one instead of firing a burst to catch up.

## External interrupts

Devices do not interrupt the hart directly. Their lines go to the PLIC (platform-level interrupt controller), which raises the supervisor external interrupt (`sip.SEIP`) while an enabled source is pending. On QEMU virt the UART is source 10, the VirtIO slots are sources 1 to 8, and each hart has two PLIC contexts, M-mode's then S-mode's: 0 and 1 for hart 0, `2n` and `2n + 1` for hart `n`, which `src/plic.rs` takes for granted. A source interrupts the harts whose S-mode context has it enabled, and the first of them to claim it handles it. mret enables each source for one hart only: the UART's for hart 0, for good, and the disk's for the hart that waits for it, for the length of a request (see "Block device").

- `uart::init` records the UART's address and sets `IER` bit 0, so the UART asserts its line while the receive FIFO holds data.
- A source is a `plic::Source`, a number from 1 to 1023: `Source::new` refuses anything else, so a number read from the device tree cannot index outside the PLIC's registers. `Source::UART` is the constant 10.
- `plic::enable(source)` gives the source priority 1 (priority 0 means "never interrupt") and sets its bit in the enable words of the context of the hart that calls it, 32 sources per word. `plic::disable(source)` clears the bit. A hart only writes the words of its own context, so the read and the write of a word need no lock.
- `plic::init` records the PLIC's address and enables the UART's source, on hart 0, before the other harts start. `plic::init_hart`, which `kmain` calls next and each other hart from `hart_main`, sets the threshold of the hart's context to 0 and enables its `sie.SEIE`.
- `trap::external_interrupt` calls `plic::claim`, which reads the claim register of the hart's context: it returns the pending source and masks it until `plic::complete` writes the same number back. A claim of 0 means nothing is pending and is ignored. The UART's source runs `uart::handle_interrupt`, the one `virtio_block::interrupt_source` returns runs `virtio_block::handle_interrupt`, and any other panics, since no other is enabled.
- `uart::handle_interrupt` reads bytes until the FIFO is empty and puts each one in the input buffer. The line is level-triggered, so leaving a byte in the FIFO would re-raise the interrupt right after `complete`.

The input buffer is `INPUT` in `src/uart.rs`: a `SpinLock` around a ring of 256 bytes (`INPUT_CAPACITY`) in the kernel image, with the index of the oldest byte and a count. It never grows. A byte that arrives when it is full is dropped: the handler must still read it out of the FIFO, and has nowhere to keep it. `uart::read_input(destination)` moves the oldest bytes out, as many as `destination` holds or as there are, and is all the `read` system call uses (see "System calls"). The lock is an innermost one, as the block driver's `DEVICE` is: the handler takes it and nothing else, `read_input` is called with `scheduler::SCHEDULER` held and takes nothing inside, and neither waits while holding it.

The output has a lock too, `OUTPUT`, which owns the `Uart` that `print` formats into: `print` and `print_bytes` hold it for the whole text they are given, so a line of one hart never lands inside another's. The panic handler does not take it (`uart::print_from_panic`, see "Locking").

The console is raw: the kernel does not echo, and knows nothing of lines. A byte is echoed by the process that reads it, when it reads it, so what is typed ahead of a prompt appears after the prompt, and the place of the echo in the output does not depend on when the interrupt came. The shell does the echo and the line editing (see "User mode"). A process that reads nothing leaves the keys without an echo.

`external_interrupt` runs in two ways. While U-mode runs, the interrupt is a trap and `trap_handler` calls it. Kernel code that must wait, for a device or, in the idle loop, for a process, calls `trap::wait_for_interrupt` instead: a `wfi`, then `external_interrupt`. `sstatus.SIE` is clear in the kernel, so the interrupt is never taken as a trap there, but `wfi` resumes as soon as an interrupt enabled in `sie` is pending, whatever `SIE` holds, and the claim then finds the source. The line stays pending until it is claimed, so an interrupt raised between the caller's last check and the `wfi` is not lost. The function may return without having handled anything (`wfi` may resume for no reason, or for the timer once it is armed, in which case the caller's loop spins until the device answers): the caller loops on its own condition.

## Block device

`src/virtio_block.rs` drives one VirtIO block device, QEMU's `virtio-blk-device`, through the MMIO transport, and reads one sector at a time. It follows the VirtIO 1.x specification.

### Finding it

QEMU virt has eight VirtIO MMIO slots of 4 KiB, from `0x1000_1000`, all in the device tree as `virtio,mmio` nodes whether or not a device is plugged in. `probe` walks them with `DeviceTree::mmio_device` and keeps the first one for which `virtio_block::is_block_device` holds: the magic register reads `virt` and the device id is 2 (an empty slot has id 0). QEMU plugs a single device into the last slot, `0x1000_8000`, source 8, which is why the interrupt source is read from the tree. With no disk, `Platform::block_device` is `None`, `kmain` prints `no virtio block device` and has no program to run (see "Boot flow").

The transport has two versions, and the driver only speaks the modern one (version 2): the runner, `tools/qemu.sh`, runs QEMU with `-global virtio-mmio.force-legacy=false`, since QEMU's default is still the legacy one. Legacy wants the three parts of a queue contiguous, at offsets it fixes, across more than one page, which `page::Allocator` cannot provide; modern takes three independent addresses. A legacy device is refused with `UnsupportedVersion`.

### Setting it up

`virtio_block::init` runs once, from `kmain`, after the kernel's address space is active and `plic::init` has run. It returns the disk's size in sectors, or an `Error`, which `kmain` prints before going on as it does without a disk. The sequence is the specification's:

1. the version register must read 2;
2. reset: write 0 to the status register and read it back until it is 0;
3. set `ACKNOWLEDGE`, then `DRIVER`;
4. features: the device must offer `VIRTIO_F_VERSION_1` (bit 32), and the driver accepts that bit and nothing else, so no indirect descriptors, no event indexes, no packed ring. The drive is read-only, but `VIRTIO_BLK_F_RO` need not be accepted by a driver that never writes;
5. set `FEATURES_OK` and read the status back: the device clears the bit when it refuses the set;
6. queue 0: it must not be ready already and must allow 8 entries (`QueueNumMax`). The driver allocates the queue's page and the request's page, writes the descriptors, the queue size and the three addresses, and sets `QueueReady`;
7. set `DRIVER_OK`.

A version other than 2 is refused before the device is touched. On an error after the reset the driver adds `FAILED` to the status. Then it reads the capacity from the configuration space, in two 32-bit halves, again if `ConfigGeneration` changed between them, and stores the `Device` in the global `DEVICE`. It does not enable the device's source in the PLIC: each read does, for its hart.

### The queue and the request

The driver and the device share memory. The driver gives the device physical addresses, since the device knows nothing of `satp`: each of the kernel's pointers less `PHYSICAL_MEMORY_OFFSET` (`virtio_block::physical_address`), for the three parts of the queue and in the three descriptors. Two pages from `page::ALLOCATOR`, never freed:

| Page | Holds |
|------|-------|
| `Queue` | the descriptor table (8 descriptors of 16 bytes: address, length, flags, next), the available ring (flags, index, 8 descriptor numbers), the used ring (flags, index, 8 pairs of descriptor number and length) |
| `Request` | the header (type, reserved, sector: 16 bytes), the sector's 512 bytes, the status byte |

The driver has one request in flight at most, so the descriptors never change: `write_descriptors` chains descriptor 0 (the header, which the device reads), 1 (the data) and 2 (the status byte), both of which the device writes. Descriptors 3 to 7 are unused.

`read_sector(sector, buffer)` holds the lock `REQUEST` from start to end, since the device has one request: a hart that wants a sector while another hart's read is in flight waits there. Under it, it enables the device's source in its hart's PLIC context, does the read (`submit_and_wait`, below) and disables the source again. Only the hart that waits can therefore claim the interrupt. Were the source enabled for another hart too, that hart could claim it and complete the request just before the first one runs its `wfi`, which nothing would end then.

1. refuses a sector at or past the capacity (`SectorOutOfRange`);
2. writes the type (0, a read) and the sector to the header, puts descriptor 0 in the next slot of the available ring, then increments the ring's index, and writes the queue's number to `QueueNotify`. Two barriers keep the order the specification asks for: a `fence` between the ring entry and the index, and a `fence w, o` between the index, a store to memory, and the notification, a store to a device;
3. waits: until `Device::completion` holds a result, it calls `trap::wait_for_interrupt` (see "External interrupts");
4. copies the 512 bytes out of the request page into `buffer`, or returns the error.

`handle_interrupt` is the other half, and the only code that reads what the device wrote in the queue. It reads `InterruptStatus` and writes it to `InterruptACK`, which lowers the device's line before `plic::complete`. If the status register holds `DEVICE_NEEDS_RESET`, the device found a request it could not make sense of and will answer nothing: the completion is `NeedsReset`, and every later read fails the same way, since `read_sector` tests the bit before it submits. Otherwise, if the used ring's index moved, the request is over: the status byte makes the completion `Ok` or `RequestFailed`. That turns a bug in the driver's own descriptors into a message instead of a wait that never ends.

The read completes through the interrupt, not by polling: nothing looks at the used ring until the PLIC claim returns the disk's source. Without the interrupt (the source not enabled, say), `read_sector` never returns.

`read_sector` is synchronous: it returns when the device has answered. That is what one kernel stack per hart allows (see "Scheduler"), and it works from `kmain` and from a system call alike, on any hart, since neither sets `sstatus.SIE`. A process that sleeps until its request completes comes with a kernel stack per process.

### Unsafe code and shared memory

The device writes the two pages behind the compiler's back. The driver never makes a reference or a slice into them: `Queue`, `Request` and their parts are `#[repr(C)]` types used for their layout only, reached through raw pointers (`&raw mut (*queue).available.index`) with volatile reads and writes. The fields are in the device's byte order, little-endian, which is the hart's. `read_sector` copies the data into the caller's buffer once the device is done, so no caller holds memory the device writes.

The registers are behind `Registers`, whose `read` and `write` are safe: one only exists for a slot that the caller of the unsafe `is_block_device` or `init` vouched for.

The state is `DEVICE`, a `SpinLock<Option<Device>>`: the registers, the interrupt source, the two pages, the capacity, the driver's copies of the two ring indexes, and `completion`. Nothing but the UART's `OUTPUT` is locked while it is held, and it is never held across a wait: `read_sector` locks to submit, unlocks, and locks again after each interrupt, and `handle_interrupt` and `interrupt_source` lock from `external_interrupt`. `REQUEST`, a `SpinLock<()>`, is the one that is held across the wait: no interrupt handler takes it.

### The disk image

`build.rs` writes `disk.img` in its `OUT_DIR`: 256 sectors (128 KiB) that hold a filesystem (see "Filesystem") and zeroes after it. The size is fixed so that the sector count the kernel prints is the same in every build. The image holds the user programs, which differ between the debug and release builds, and `OUT_DIR` is one directory per profile and set of features: each kernel has the image that the run of `build.rs` which built it wrote.

A build script cannot know where cargo puts the kernel's ELF file, and the runner is only given that file's path. They meet through the environment: `build.rs` prints `cargo::rustc-env=DISK_IMAGE=<path>`, and cargo sets the variables a package's build script declares that way when `cargo run` starts the package's binary, here the runner. Nothing depends on the layout of the target directory, or on a build directory configured apart from it. Cargo documents that run-time behavior and discourages it for executables, which it ties to cargo; the runner only ever runs under cargo. `OUT_DIR` itself is documented as set during compilation only, which is why the script does not read it.

The runner is `tools/qemu.sh`, which cargo calls with the kernel's path: it attaches the image `DISK_IMAGE` names, read-only (`-drive file=...,readonly=on` and `-device virtio-blk-device`), so `cargo run` and the boot test use the disk of the kernel they boot and neither can change it. `cargo run` works from any directory of the repository. The `MRET_DISK` environment variable names another image, or is `none` to boot without a disk; started by hand, without cargo, the script needs it.

After the filesystem's demonstration, `kmain` asks the driver for sector 256, the first one past the end, and prints the refusal.

Not there yet: writes, more than one request in flight, a block cache, a timeout (a device that never answers hangs the kernel), the other VirtIO device types, the legacy and PCI transports.

## Filesystem

The disk holds a read-only filesystem of mret's own, mretfs: a flat table of named files. `build.rs` writes it and the kernel reads a file from it by name. The programs the processes run are files on it.

### On disk

Every integer is little-endian. The superblock, the table and each file's data start on a sector boundary.

| Sectors | Holds |
|---------|-------|
| 0 | the superblock: the magic `mretfs\0\0` (8 bytes), the version (`u32`, 1), the number of entries (`u32`), then zeroes |
| 1.. | the file table: 8 entries of 64 bytes per sector, zero-filled after the last one |
| then | the data of each file, zero-filled up to the next sector |

An entry is a name (48 bytes: the name is the bytes before the first NUL, or all 48), the file's first sector (`u64`) and its size in bytes (`u64`). There are no directories, permissions or timestamps, and nothing records which sectors are free: the image is written once, by the build.

A custom format, not a tar archive: `ustar` stores its numbers as octal text and checksums every header, which both the writer and the kernel would have to implement, has no superblock, and finds a file by walking the headers one by one across the disk. What it would give is `tar tf` on the host.

The layout is the `mretfs` crate (`mretfs/src/lib.rs`), which the kernel depends on and `build.rs` build-depends on, so there is one definition for the reader and the writer, as `abi` is for system calls. It holds the offsets, `Superblock` and `Entry`, each with `encode` and `parse`, `Name`, and the two sums the writer and the reader must agree on: `Superblock::data_start_sector`, the first sector after the table, and `Entry::end_sector`, the sector after the file's last one, `None` when it overflows. `parse` takes an array of the right size (`&[u8; 512]`, `&[u8; 64]`), so a short input cannot be expressed and the fields are read at constant offsets: nothing on the disk can make it panic. `Superblock::parse` refuses a bad magic or a version other than 1; `Entry::parse` cannot fail, and says nothing about whether the file is inside the disk. `Name::new`, which `build.rs` uses, refuses a name that is empty, longer than 48 bytes or that holds a NUL. A `Name` read from a disk is any 48 bytes: it is compared as bytes, and printed escaped.

`build.rs` puts eight files in the image: `hello.txt`, the text `hello from the disk`; `user`, `second`, `shell`, `faults`, `fork` and `harts`, the ELF files of the six user programs; and `truncated`, the first 4096 bytes of `user`, which `exec` must refuse (see "User mode").

### In the kernel

`src/filesystem.rs` reads the disk through `virtio_block::read_sector`, and treats what it reads as untrusted.

- `Filesystem::mount(sector_count)` reads sector 0, parses the superblock and checks that the file table it announces fits in the disk's `sector_count` sectors, which `virtio_block::init` returned. A `Filesystem` is two numbers, the disk's size and the number of files, and is `Copy`. `kmain` stores the one it mounted in the global `filesystem::FILESYSTEM`, a `SpinLock<Option<Filesystem>>`, where `exec` finds it: the lock is held to copy the value out, never across a read.
- `Filesystem::files` returns a `Files`, a walk over the table in order: `Files::next_file` returns `Result<Option<(Name, File)>, Error>`, as `device_tree::Nodes::next_node` does, and reads a table sector each time it reaches one. Nothing is cached: every walk reads the table again.
- `Filesystem::find(name)` returns the first file with that name, compared as bytes, or `NotFound`. An error met in the table before that file is returned instead, so a bad entry hides the files after it. A name the table cannot hold (empty, longer than 48 bytes, with a NUL) is `NotFound` without a read: a blank entry would otherwise match the empty name.
- A `File` is a first sector and a size, and only exists once `first sector + ceil(size / 512)` was checked, without overflow, to be inside the disk. Every sector it reads later is therefore one the driver accepts. Nothing else is checked: a file may lie over the superblock, the table or another file, and two entries may have the same name.
- `File::read_exact_at(buffer, offset)` fills `buffer` from any offset of the file, or fails with `ReadPastEnd` without reading anything when the range does not end inside the file. It reads each sector into a buffer on the stack and copies the part it needs: one path for whole and partial sectors, at the cost of one copy.

| Error | When |
|-------|------|
| `Format(BadMagic)` | sector 0 does not start with the magic: the disk holds no filesystem |
| `Format(UnsupportedVersion)` | the version is not 1 |
| `TableOutsideDisk` | the file table does not fit in the disk |
| `FileOutsideDisk` | an entry's sectors do not fit in the disk |
| `NotFound` | no entry has the name |
| `ReadPastEnd` | a read does not end inside the file |
| `Io` | the driver's error for a sector |

Reading at an offset, into the caller's buffer, is what the kernel's memory allows: the heap serves at most one page, `page::Allocator` hands out single pages, and the user program is larger than a page, so no buffer can hold the whole file. The loader does not need one: it reads the headers from the start of the file, then each page of a segment straight into the page it maps (see "User mode").

Reading takes no lock of its own. `REQUEST` and `DEVICE` are locked inside `read_sector` only. A file of N sectors is N requests, each waiting for its interrupt (see "External interrupts"), with no timeout. From `kmain` that happens before hart 0's timer is armed, though the other harts' are by then. `exec` reads from a system call, after it: 5 sectors for `second`: one of the file table, read by `find` with no lock held, then two for the prefix and one per segment, read with the scheduler's and the page allocator's guards held, which no external interrupt handler takes. Every other hart that traps meanwhile waits for the scheduler's lock until the load is over: correct, since the disk's interrupt goes to the hart that holds it, and coarse. Once a timer tick is pending, each wait spins until the device answers instead of sleeping, which is correct and slower.

### The demonstration

`mount_disk` mounts the filesystem and prints the number of files and their names, the size and the text of `hello.txt`, and the error for the name `missing`, then returns the filesystem to `kmain`. The programs are checked by running them: a process only prints its line if the sectors of its program were read right.

A disk that holds no filesystem is not an error for the boot: `kmain` prints `no filesystem: bad magic` (or the other mount errors), as it prints `no virtio block device` without a disk. Either way it has no program to run, says so and powers off (see "Boot flow"). An error after the mount is printed as `filesystem: <error>`.

Not there yet: file descriptors, `open` and a `read` of a file from a process (`read` only reads the console), directories, writes, a cache of the table (every `exec` reads it again).

## Memory map

The device addresses, the end of RAM and the place of the device tree come from the device tree. The values below are those of QEMU virt with its default 128 MiB. They are physical addresses: the kernel reaches each one at that address plus `0xffff_ffc0_0000_0000` (`paging::PHYSICAL_MEMORY_OFFSET`, see "The upper half" in "Virtual memory"), so RAM starts at `0xffff_ffc0_8000_0000` for it.

| Address | What |
|---------|------|
| `0x0000_1000` | QEMU reset code (ROM) |
| `0x0010_0000` | Test device (MMIO, 4 KiB): writing `0x5555` or `0x3333` powers QEMU off |
| `0x0200_0000` | ACLINT MSWI (MMIO, 16 KiB): one `msip` register per hart. Without `aclint=on`, a CLINT (64 KiB) that starts with the same registers |
| `0x02f0_0000` | ACLINT SSWI (MMIO, 16 KiB): one `setssip` register per hart. Only with `aclint=on` |
| `0x0c00_0000` | PLIC (MMIO, 6 MiB) |
| `0x1000_0000` | NS16550A UART (MMIO, 256 bytes) |
| `0x1000_1000` | Eight VirtIO MMIO slots of 4 KiB each, up to `0x1000_8000`, where the disk is |
| `0x8000_0000` | Start of RAM; `_start` lives here, the address the kernel image is loaded at |
| | `.text`, `.rodata` (with `.eh_frame`), `.data`, `.bss`, in that order; `.rodata` and `.data` start on a page boundary |
| `_stacks_start` | `.stacks`: the stacks of 8 harts (`hart::MAX_HARTS`), 84 KiB each (`hart::HART_STACKS_SIZE`), 672 KiB in all, whatever the number of harts. For hart `n`, from `_stacks_start + n * 84 KiB` up: |
| | its trap stack: 16 KiB, grows down from the 16 bytes of the hart's slot at its top (see "Traps"); traps taken from S-mode run here |
| | its guard page: 4 KiB, never mapped in the kernel's address space, so once the hart has activated it a kernel stack overflow is a store page fault |
| | its kernel stack: 64 KiB, grows down from the end of the hart's 84 KiB |
| `_free_ram_start` | Free RAM, in 4 KiB pages, managed by `page::Allocator` |
| `0x87e0_0000` | Device tree blob, placed by QEMU 2 MiB below the end of RAM (passed in `a1`), inside free RAM but never allocated |
| `0x8800_0000` | End of RAM, with `-m 128M` |

`linker.ld` has two regions: `RAM`, from `0x8000_0000`, where the image is loaded, and `DIRECT_MAP`, from `0xffff_ffc0_8000_0000`, where it is linked. Every section is placed with `> DIRECT_MAP AT> RAM`, so the symbols and every address in the code are of the upper half, while the load addresses of the ELF segments, which are what QEMU reads, stay in RAM. `.eh_frame` is listed in `.rodata` for that: left to the linker, it gets a load address in the upper half, and QEMU refuses the image (`Not enough memory to place DTB after kernel/initrd`). The script ends with an `ASSERT` that the distance between the two `ORIGIN`s is `paging::PHYSICAL_MEMORY_OFFSET`, which `src/paging.rs` exports as the symbol `_physical_memory_offset`: the number is written in both files, and a build in which they differ does not link.

It lays out the kernel image and defines `_text_start`, `_rodata_start` and `_data_start` (the bounds of the three permission zones), `_stacks_start` and `_stacks_end` (the stacks of every hart, on page boundaries), and `_free_ram_start` (the first page boundary after them). The script only knows the total size of the stacks: how a hart's share is split is in `src/hart.rs`, which `_start`, `trap::init` and `KernelSpace::new` take it from, and `kmain` panics if the script does not reserve `MAX_HARTS * HART_STACKS_SIZE` bytes (`hart::assert_stacks_reserved`). The stacks are not in `.bss` and are not zeroed. They are in the script and not taken from `page::ALLOCATOR`, which hands out single pages that need not be contiguous, after the kernel's page tables, which would have to leave the guard pages out, are built. The `LENGTH` of its `RAM` region only bounds the size of the image at link time: the kernel learns where RAM ends from the device tree. `kmain` panics if the image is not inside the RAM the device tree describes.

## Physical memory

`page::Allocator` (`src/page.rs`) hands out the RAM between `_free_ram_start` and the end of RAM one 4 KiB page at a time. It is a free list threaded through the free pages themselves: the first word of each free page holds the address of the next one, and the allocator stores the head, the number of pages on the list and the bounds of free RAM. `alloc` and `free` are O(1).

Next to the list it keeps a count of owners per page, `owner_counts`: one byte for each page of free RAM, 0 for a page on the list. A page has several owners when `fork` shares it between address spaces (see "Processes"), at most one per process, so 8, which a byte holds. A free page cannot hold its own count, an allocated one being all the owner's, so the counts are an array indexed by page number, which `Allocator::new` carves out of the first pages of free RAM: 16 pages for the 256 MiB of the boot test. Those pages are never on the list, and free RAM starts after them. It cannot allocate several contiguous pages, which is why the kernel heap refuses a request above one page.

- `Allocator::new(ram_end, reserved)` takes the pages of the counts, zeroes them, and pushes every other page of the range onto the list, from the top down so that pages come out in ascending order. It skips the pages that overlap `reserved`, the device tree blob, and remembers the range for `free`. Both arguments are addresses as the kernel sees them, like every page it hands out. It panics if `reserved` starts below the pages it hands out: in the counts, or a physical address given by mistake, which would be below all of free RAM and skip nothing, so that the blob's pages would be handed out. A blob past the end of the range is fine: nothing of it is there to skip.
- `alloc` pops the head, zeroes the page and sets its count to 1. It returns `None` when RAM is exhausted.
- `add_owner` adds one to the count of an allocated page.
- `free` takes one off the count: one owner gives the page up. At 0 it pushes the page back, so the next `alloc` returns the page freed last. It panics on an address that is not a page boundary inside free RAM, and on a page whose count is already 0: a page freed twice.
- `is_shared` says whether a page has more than one owner.
- `free_count` is the number of pages on the list, kept by `alloc` and `free`. `Process::free` reads it to tell whether the pages an exited or replaced process gave up all went back, and a failed load asserts on it that nothing was kept.

The allocator is a global, `page::ALLOCATOR`, behind a `SpinLock` (see "Locking"), so `kmain`, the heap, the system calls and the page fault handler all reach it. A static is built at compile time and `Allocator::new` needs the end of RAM, so the global starts empty (`alloc` returns `None`) and `kmain` replaces it with `Allocator::new` through the lock. `paging`, `process` and `user` take the allocator by `&mut`, borrowed from the guard.

## Kernel heap

`src/heap.rs` registers a `#[global_allocator]`, which links the `alloc` crate: kernel code can use `Box` and `Vec`. The heap takes whole pages from `page::ALLOCATOR` and splits them into blocks.

- Size classes: 10 classes of blocks, from 8 bytes (one pointer, the smallest block that can hold a free list link) to 4096 bytes, each twice the previous one. A request is served from the class of `max(size, alignment)` rounded up to a power of two (`class_of`).
- Each class has a free list threaded through its free blocks, as in `page::Allocator`: the first word of a free block holds the address of the next one. `alloc` pops the head and `dealloc` pushes the block back, both O(1), so the block freed last is handed out first.
- Refill: when a class's list is empty, `alloc` takes one page from `page::ALLOCATOR` and carves it into blocks of that class. Pages are aligned to 4096, so every block is aligned to its own size, which covers any alignment up to the block size.
- A request above one page, in size or in alignment, gets a null pointer: pages from `page::Allocator` are not contiguous. A `Vec` can never hold more than 4096 bytes, and the `push` that would grow it past that fails.
- Pages never go back to `page::ALLOCATOR`, and a block never changes class: memory freed in one class is only reused by that class.
- Out of memory (a null pointer from `alloc`): `Box::new` and `Vec::push` call `handle_alloc_error`, which on stable Rust panics with `memory allocation of N bytes failed` through the kernel's panic handler. `Vec::try_reserve` returns the error instead.

The free lists sit behind their own `SpinLock`. `alloc` takes it first and, on a refill only, takes `page::ALLOCATOR` inside it; `dealloc` takes only the heap's lock.

## Locking

`SpinLock<T>` (`src/lock.rs`) wraps a value that several harts, or both `kmain` and the trap handler, use, as `scheduler::SCHEDULER` and the block driver's `DEVICE` are. It stores the value and `owner`: the id of the hart that holds it, or `usize::MAX` (`UNLOCKED`), which is no hart's id, when none does.

- `lock` clears `sstatus.SIE` with one `csrrci`, which also returns the previous value, then writes its hart's id in `owner` if `owner` is `UNLOCKED`, in one atomic step (`compare_exchange_weak`). It returns a guard that dereferences to the value.
- While another hart holds the lock, `lock` waits: it tries again in a loop, with interrupts masked. A critical section never sleeps, so the wait ends; the long ones are a disk read, which `REQUEST` is held across, and the load of a program by `exec`, which holds the scheduler's lock across its reads.
- Before each try it reads `PANICKING`, a flag the panic handler sets with `lock::enter_panic`: once a hart has panicked, `lock` halts its hart instead of returning (see below).
- If the hart that calls `lock` is the one in `owner`, it panics. The holder, whether the caller itself or the code a trap interrupted, cannot run again before `lock` returns, so that wait would never end. The panic message carries the location of the `lock` call. Interrupts are masked while the lock is held, so the only trap that can find it held by its own hart is an exception raised inside the critical section. A lock taken twice is a message, not a hang.
- Dropping the guard writes `UNLOCKED` to `owner`, then sets `sstatus.SIE` again only if it was set when the lock was taken. The kernel never sets `SIE` today, so no guard ever enables interrupts.
- The guard cannot move to another hart or be shared: it restores the interrupt state of the hart that took it.

It needs the hart's id, `hart::id()`, which reads `tp` (see "Harts"): a lock must not be taken where `tp` is not the kernel's, which is nowhere in Rust code.

Eight locks exist, and with several harts each is wanted by more than one at a time: `page::ALLOCATOR`, the heap's, `scheduler::SCHEDULER`, `filesystem::FILESYSTEM`, the block driver's `REQUEST` and `DEVICE`, and the UART's `INPUT` and `OUTPUT`. The order they nest in, which is what keeps two harts from waiting for each other for ever, is in "Invariants to keep in mind".

The lock orders memory, not devices: its release is an atomic store, which does not order a write to a device register before the next holder's. QEMU performs a device write at once, so nothing shows. On hardware, the last byte one hart writes to the UART under `OUTPUT` could come after the next hart's first without a `fence o, w` before the release, as `virtio_block` needs its own barriers.

The panic handler takes none of them: a panic can start while its hart holds any lock, `OUTPUT` included (a `Display` that panics inside a `println!`), and taking it again would panic inside the panic. It prints with `uart::print_from_panic`, which formats to the UART without `OUTPUT`: its message can land inside a line another hart is printing.

It stops the other harts through the locks. Nothing can interrupt them, so the handler calls `lock::enter_panic` before it prints, and every hart halts at the next lock it takes or is waiting for (`hart::halt`: `sie` cleared, then `wfi` for good). A hart reaches a lock at its next trap, so within a tick, and before it prints anything more: the message is the last text on the console, apart from a line that was being printed. The locks the panicking hart held are never released, which no longer matters. Under `boot-test` the power-off ends them all anyway.

## Virtual memory

The kernel runs with Sv39 paging on: a virtual address is 39 bits, translated by three levels of 512-entry tables (9 bits of index per level, then a 12-bit page offset). Each table is one 4 KiB page. An entry holds a physical page number in bits 53:10 and flags in the low bits. An entry with `V` set and `R`/`W`/`X` all clear points to the next level's table; with any of them set it is a leaf. mret only creates leaves at the last level, so every mapping is a 4 KiB page, outside the table of the boot (see "The upper half").

`paging::AddressSpace` (`src/paging.rs`) is a tree of page tables that owns its root. A process's address space is one; the kernel's is a `paging::KernelSpace`, which holds one in a private field and only offers `new`, `activate` and `satp`, so regions, `map_user`, `read_user`, `write_user` and `free` cannot reach it. `map` walks the three levels for one page, allocating the missing intermediate tables from `page::Allocator`, and writes the leaf. It returns `OutOfMemory` when the allocator is empty, and panics on an unaligned address, a user mapping outside the user range, a kernel mapping below the upper half (see "Processes"), or a page that is already mapped. `map_user` allocates a new page, maps it the same way with the `U` bit set on the leaf, and returns it. Through its user virtual address the page is for U-mode only: S-mode faults on it unless `sstatus.SUM` is set, and can never execute it. The kernel reaches the page through its own mapping of it, in the upper half, instead. Leaves are written with the `A` and `D` bits set: a hart without Svadu raises a page fault on a leaf whose `A` bit (or `D` bit, on a store) is clear, instead of setting it.

### The upper half

Sv39 addresses are sign-extended from bit 38, so there are two halves: the lower one, up to 2^38, and the upper one, from `0xffff_ffc0_0000_0000`. The kernel is in the upper half of every address space and the lower half is the processes' (see "Processes").

The kernel maps physical memory once, at a fixed offset: a kernel pointer is a physical address plus `paging::PHYSICAL_MEMORY_OFFSET`, `0xffff_ffc0_0000_0000`, the start of the upper half. That holds for the kernel image, for RAM and for the devices alike, and the image has no second mapping: it is linked where that rule puts it, at `0xffff_ffc0_8000_0000` (see "Memory map"). The upper half is 256 GiB, so physical addresses up to 2^38 fit.

Two functions convert, and nothing else adds or subtracts the offset in Rust: `paging::physical_to_virtual` and `paging::virtual_to_physical`. Both check: the first panics on a physical address past the upper half, the second on an address of the lower half, which is what a physical or a user address given for a kernel pointer would be. What is physical is short:

- the ranges of `Platform` and the device tree's address, as the tree and QEMU give them, which `probe` and `kmain` convert for the drivers, the parser and the page allocator, and `virtio_block::init` for its own slot;
- what a page table entry and `satp` hold, which `Entry` and `AddressSpace::satp` convert;
- what the block device is given (see "Block device").

Everything else is a pointer of the kernel's: a page from `page::Allocator`, a block of the heap, a driver's base address, a stack, a linker symbol.

#### The boot table

Rust code cannot run where the image is loaded: its statics hold the addresses it was linked at. So paging is on from the first instruction in S-mode, with `paging::BOOT_ROOT`, which `_start` puts in `satp` (see "Boot flow"). It is a root table built at compile time, in `.rodata`: its 256 upper entries are 1 GiB leaves that map all 256 GiB of physical addresses at `PHYSICAL_MEMORY_OFFSET`, readable, writable and executable for S-mode, with `A` and `D` set so that the hart never writes it, and its lower half is empty. It can be a constant because a leaf holds a number: an entry that pointed at another table would need that table's address, which is not known when a constant is evaluated.

It is not the kernel's address space, and it is the only place with a page larger than 4 KiB. A hart holds it from `_start` until it activates the kernel's space: `kmain` up to `KernelSpace::activate`, which covers `probe` and the first use of the page allocator, and `hart_main` up to `paging::activate`. The kernel's space maps the same memory at the same addresses, so the switch is an ordinary `satp` write. Under the boot table nothing is protected: the kernel's code is writable, and the guard pages are mapped. A trap or a panic there works as under the kernel's space, since the trap stack, the UART and the code are at the same addresses in both: the panic handler needs nothing of the lower half.

### Regions and page faults

An address space knows which user addresses are the process's whether or not a page is mapped there: `regions`, a fixed array of 9 `Region`s (`MAX_REGIONS`: the 8 segments `Elf::parse` allows, and the stack), each a range of whole pages and its `Permissions`. `user::load`, which asserts at compile time that the array holds them, fills it with `add_region`, and nothing changes it afterwards. It is an array in the `AddressSpace`, not a `Vec`: the loader and the fault handler hold the `page::ALLOCATOR` guard, under which nothing may allocate from the heap. The kernel's own space has none.

`AddressSpace::resolve_fault(pages, vaddr, access)` is given an access that the page table refused, an `Access`: `Read`, `Write` or `Execute`. It finds the region that holds `vaddr`. When the region allows the access and the page is not mapped, it maps a zeroed page there with the region's permissions (`map_user`). When the access is a store and the page is mapped with `PTE_COPY_ON_WRITE`, a page `fork` shared (see "Forking a process"), it makes the entry writable again (`unshare`): if the page still has another owner (`page::Allocator::is_shared`), on a new page that it fills with a copy, giving up its hold on the old one; if it is the last owner, on the page itself, with no copy. Either way it then runs `sfence.vma`, since the hart may cache an entry as it was, a missing one included: this hart, the only one whose `satp` holds the space (see "Harts"). The `sfence.vma` is the one for every address, not for the page: `map` may have linked a new table, and the form for one address only covers leaf entries. Otherwise it fails with an `AccessError`: `BadAddress` when no region holds the address, when the region does not allow the access or is executable (see "Lazy allocation"), or when the page is mapped and the store is not one to a shared page, so that the entry itself refused the access; `OutOfMemory` when no page is left, for the page or for the copy. It has two callers: the trap handler, for a page fault from U-mode (see "Traps"), and `user_chunk`, for a system call that reaches a page the process has not touched yet, or writes a page it shares.

### Reading and writing user memory

`AddressSpace::read_user(pages, source, destination)` is how a system call reads a process's memory; `sstatus.SUM` stays clear. For each page the range touches, `translate_user` walks the space's own tables, without allocating, and accepts only a level 0 leaf with `V`, `U` and the permission the access needs (`R` for a read); the copy then reads that part of the page through the kernel's mapping of free RAM, where `map_user` took the page from: `translate_user` returns that pointer. When `translate_user` refuses, `user_chunk` calls `resolve_fault` and translates again, so a system call may use any address the process itself may: a `write` from a stack page not touched yet prints zeroes, and allocates the page. Anything else fails with `BadAddress`:

- an address in no region, or a page mapped for the kernel only (no `U`), such as the kernel image every process maps;
- an entry above level 0 that is not a table. `map` never writes one, but the walk does not rely on it: it is the check between a user pointer and kernel memory;
- an address at or above `LOWER_HALF_END` (2^38). `index` ignores the bits above bit 38, so a non-canonical address such as `0x8000_0000_7fff_eff8` would otherwise alias a user page. The same test refuses every address of the upper half, the kernel's.

A range that crosses a page boundary is checked page by page, as it is copied, so a range whose second page is in no region fails with part of it already in `destination`. Every step starts from an address below 2^38 and advances by at most a page, so `source + length` never wraps and needs no separate overflow check: a range that would wrap fails at its first page past the lower half. A length of 0 reads and checks nothing.

`AddressSpace::write_user(pages, destination, source)` is the other direction, for `read`: the same walk, page by page, with `R` and `W` needed on the leaf (an entry cannot say write-only), and the copy goes into the page through the kernel's mapping of it. A page the process shares since a `fork` has no `W`, so `user_chunk` resolves it as a store from U-mode would be, and the kernel writes the process's own copy, never the page the other process reads: the copy goes through the kernel's mapping, which the user entry's `W` bit does not guard. A page the process can only read, its code included, is `BadAddress`. No `fence.i` follows: `Elf::parse` refuses a segment that is writable and executable, so a page `write_user` accepts is never executed. `AddressSpace::prepare_write_user(pages, start, length)` does the same for a range short of writing it, allocating the pages not touched yet, so that a system call can refuse a range before it has anything to copy and a `write_user` inside the range cannot fail afterwards. The three share `user_chunk`, which translates an address and says how much of the range is left on its page.

`KernelSpace::new` builds the kernel's address space with the private `direct_map`, which maps each page of a range of physical addresses at `physical_to_virtual` of its address, from the linker symbols, which it converts to physical addresses, and the `Platform` read from the device tree:

| Range | Permissions |
|-------|-------------|
| `_text_start.._rodata_start` (`.text`) | read, execute |
| `_rodata_start.._data_start` (`.rodata`, `.eh_frame`) | read |
| `_data_start` to hart 0's guard page (`.data`, `.bss`, hart 0's trap stack) | read, write |
| each hart's guard page, `hart::stack_guard(n)` for the 8 harts that have stacks | not mapped |
| between two guard pages (a hart's kernel stack, the next hart's trap stack) | read, write |
| the last guard page to `platform.ram.end` (the last kernel stack, free RAM, device tree) | read, write |
| `platform.uart` (one page) | read, write |
| `platform.plic` (6 MiB) | read, write |
| `platform.mswi`, when there is one (16 KiB, 64 KiB for a CLINT) | read, write |
| `platform.sswi`, when there is one (16 KiB) | read, write |
| `platform.test_device` (one page) | read, write |
| `platform.block_device`, when there is one (one page) | read, write |

A device's range need not start or end on a page boundary: the mapping covers every page it touches. Mapping 128 MiB in 4 KiB pages takes 64 last-level tables, about 70 pages of tables in total; the count grows with the RAM size.

`AddressSpace::process` builds the address space of a process from the kernel's, `AddressSpace::empty_sibling` from another process's, `AddressSpace::fork` a copy of a process's that shares its pages, and `AddressSpace::free` gives its pages up: see "Processes".

`AddressSpace::activate` writes `satp` (mode 8 for Sv39, plus the root table's physical page number) between two `sfence.vma` (the first orders the page table writes before the switch, the second flushes the TLB), then reads `satp` back and panics if it did not take the value. That no longer reports a hart without Sv39, which never reaches Rust (see "Invariants to keep in mind"). It is `paging::activate(satp)` with the space's own value: the free function is what a hart other than 0 calls, with the value `KernelSpace::satp` returned to hart 0 (see "Harts"). Because every address space maps the kernel at the same addresses, the boot table included, the instruction after the `csrw`, the stack, `stvec` and every pointer the kernel already holds stay valid. `kmain` activates the kernel's address space before any interrupt can be taken, in place of the boot table, and `hart_main` does the same on each other hart; the idle loop of `scheduler::run` activates the space of the process it takes, `Scheduler::switch` and `Scheduler::exit_current` the next process's, or the kernel's again for a hart left without one, and `Scheduler::replace_current` the one of the program `exec` loaded. There are no ASIDs, so the second `sfence.vma` flushes every translation of the previous space. The loader maps user pages before the process's space is activated, so no other `sfence.vma` is needed for them; a page mapped later, at a fault, is followed by one in `resolve_fault`, as is an entry `resolve_fault` makes writable again, and `AddressSpace::fork` runs one after it cleared `W` in the parent's entries.

Any access by the kernel outside these ranges, or against their permissions, raises a page fault (`scause` 12, 13 or 15) from S-mode, which `trap_handler` turns into a panic. A write to `.rodata` panics with `store page fault`.

## Source layout

| File | Role |
|------|------|
| `src/boot.rs` | `_start`: M-mode entry of every hart, at the addresses the image is loaded at, where the harts other than 0 wait to be released, the boot page table in `satp`, the switch to S-mode in the upper half |
| `src/main.rs` | `kmain`, `Platform` and `probe` (what the device tree says about the machine), `PROCESS_TEXTS` and `create_processes` (the two processes, from the file `user`), `mount_disk` (the block device, the filesystem and their demonstrations), the page and heap demonstrations, `overflow_kernel_stack` (the fault of the feature `fault-kernel-stack-overflow`), panic handler (interrupts off, the locks poisoned so that the other harts stop, print, halt; power-off with failure under `boot-test`) |
| `src/hart.rs` | The harts: `id` (the hart that runs the caller), `MAX_HARTS`, `HART_STACKS_SIZE`, `trap_stack_top`, `kernel_stack_top` and `stack_guard` (where a hart's stacks are), `assert_stacks_reserved`, `publish_kernel_satp` and `kernel_satp` (the space a hart holds while it runs no process), `online_count` (the harts that run the kernel), `start_others` (hart 0 releases the other harts one by one), `hart_main` (where they arrive, before they run processes) and `halt` |
| `src/device_tree.rs` | Flattened device tree parser: `DeviceTree`, its `mmio` / `find_mmio` / `memory` / `timebase_frequency` / `hart_count` lookups, `mmio_device` and `MmioDevice` (the first node of a kind that a closure accepts, with its interrupt), `Nodes`, `Node::property` / `reg`, `Error` |
| `src/trap.rs` | Trap entry/exit (`trap_entry`), `TrapFrame` (the registers and `sepc`; `at_entry` builds the one a program starts from; `a0`, `a1`, `a7`, `set_a0` for system calls), `init` (a hart's `stvec`, `sscratch` and slot), `trap_handler` (which ends in `scheduler::run` when its hart has no process left, and whose panic says when the fault is in the guard page of the hart's kernel stack), `user_page_fault` (which resolves a page fault from U-mode or ends the process), `wait_for_interrupt` (how kernel code waits for a device), cause names, `enter_user`, `disable_interrupts` |
| `src/syscall.rs` | System calls: `handle` (the dispatch on `a7`), `write`, `read` (the console's input, without waiting), `fork`, `exit` and `end_current` (which ends a process that exits or faults, frees it and prints whether its pages came back, runs the shell when it was the last, and says whether the hart still has a process), `exec` and `replace_program` (which replaces the process's program with a file's), the kernel's errors as `abi::Error` |
| `src/elf.rs` | ELF64 parser: `Elf::parse` (every check on an untrusted executable, from the first `PREFIX_SIZE` bytes of its file and the file's size), `Elf::entry` / `segments`, `Segment`, `Error` |
| `src/lock.rs` | `SpinLock`: a value reached with interrupts masked, one holder at a time, for which another hart waits; `enter_panic`, after which every `lock` halts its hart |
| `src/page.rs` | `Allocator`: physical page allocator (free list, and a count of owners per page), `alloc` / `add_owner` / `free`, `is_shared`, `free_count`, and the global `ALLOCATOR` |
| `src/heap.rs` | Kernel heap: the `#[global_allocator]`, size classes of blocks carved from pages of `page::ALLOCATOR` |
| `src/paging.rs` | Sv39 page tables: `PHYSICAL_MEMORY_OFFSET`, `physical_to_virtual` and `virtual_to_physical` (where the kernel sees physical memory), `BOOT_ROOT` (the table a hart holds until it activates the kernel's space), `KernelSpace` (the kernel's mapping of physical memory in the upper half), `AddressSpace` (a process's space sharing it, built by `process`, by `empty_sibling` from another process's, or by `fork` as a copy that shares its pages), `map_user`, `add_region` and `resolve_fault` (the ranges a process may touch, the page a fault maps in one, and the copy of a shared page at a store), `Access`, `page_count`, `free` (gives up a process's pages, tables and root), `read_user`, `write_user` and `prepare_write_user` (the checked copies from and to user memory) and `AccessError`, `activate` (writes `satp`), `satp`, `USER_START` and `USER_END` |
| `src/process.rs` | `Process`: an address space and the frame it resumes from; `new`, `replacement` (the process `exec` puts in its place), `fork` (the child of a `fork`), `is_shell`, `read_user`, `write_user`, `prepare_write_user`, `resolve_fault`, `suspend` (saves a frame), `resume` (switches `satp`, runs `fence.i`, returns the frame), `satp`, and `free` (which says whether every page came back, as a `Freed`) |
| `src/scheduler.rs` | `Scheduler`: the processes, at most `MAX_PROCESSES`, and the one each hart runs; `add` and `is_full`, `current`, `current_mut` and `current_index` (the calling hart's process), `has_several`, `wake_idle_harts` (the interrupt `fork` sends to idle harts), `switch` (to the next ready process, on the timer interrupt and on `yield`), `exit_current` (which returns the exited process and a `Next`) and `NoOtherProcess`, `replace_current` (which returns the process `exec` replaced), `Next` (whether a trap ends in a process or leaves its hart idle), the global `SCHEDULER`, and `run` (a hart's idle loop: takes a ready process and drops to U-mode in it, or sleeps until the hart's next interrupt, which a `fork` on another hart sends at once) |
| `src/user.rs` | `Error`, and `load`, which reads an ELF executable from a file, records its segments and its stack as regions of a process's address space, maps the pages the file fills and the first stack page, and copies its text to the top of the stack |
| `src/timer.rs` | Supervisor timer: `init` (records the frequency), `init_hart` (a hart's first deadline, its counters closed to U-mode, its `sie.STIE`), `arm` (programs the hart's `stimecmp`) |
| `src/sswi.rs` | ACLINT SSWI driver, the interrupt one hart sends another: `init` (the address), `init_hart` (a hart's `sie.SSIE`), `raise` (sets a hart's `sip.SSIP`, or does nothing without the device), `clear_pending` |
| `src/plic.rs` | PLIC driver, for the S-mode context of the hart that calls it: `Source` (a valid source number), `init` (the address, the UART's source for hart 0), `init_hart` (a hart's threshold and `sie.SEIE`), `enable`, `disable`, `claim`, `complete` |
| `src/virtio_block.rs` | VirtIO block driver, modern MMIO transport: `is_block_device`, `init` (negotiation, the queue), `read_sector` (synchronous, one hart at a time, with the interrupt sent to that hart), `handle_interrupt`, `interrupt_source`, `Error`, `SECTOR_SIZE` |
| `src/filesystem.rs` | Read-only mretfs filesystem on the block device: `Filesystem::mount`, the global `FILESYSTEM`, `files` and `Files::next_file` (the walk over the table), `find` (a file by name), `File::size` and `read_exact_at`, `Error` |
| `src/uart.rs` | NS16550A driver: `init`, polling byte output behind the `OUTPUT` lock, `println!`, `print_bytes` (bytes that need not be UTF-8), `print_from_panic` (without the lock), `handle_interrupt` (puts received bytes in the input buffer), `read_input` (takes them out) |
| `src/test_device.rs` | QEMU's test device: `init`, and `power_off`, which ends the emulation with an exit code |
| `tests/boot.py` | Boot test: runs the kernel under QEMU, types commands at the shell's prompt, checks the console output and the exit code; `--no-disk` runs it without the disk, `--no-filesystem` with a disk of zeroes, both of which leave the kernel no program to run, `--harts N` with N harts, one of which must then take a process over, `--no-aclint` on a machine without an SSWI, and `--fault kernel-stack-overflow` a kernel built to overflow its kernel stack, which must panic with the fault on the guard page |
| `tests/boot.expected` | Console output the boot test expects with four harts, with every hexadecimal value masked: `0xffffff?` for an address of the upper half, `0x?` for any other |
| `linker.ld` | Memory layout, where the image is loaded and where it is linked, and the `_text_start` / `_rodata_start` / `_data_start` / `_bss_*` / `_stacks_start` / `_stacks_end` / `_free_ram_start` symbols |
| `build.rs` | Passes `linker.ld` to the linker, builds the programs of the `user` crate, writes the disk image `disk.img` in `OUT_DIR`, with the programs in it, and passes its path to the runner (`DISK_IMAGE`) |
| `abi/src/lib.rs` | The `abi` crate, shared by the kernel and the user program: the system call numbers (`WRITE`, `YIELD`, `EXIT`, `EXEC`, `READ`, `FORK`, and `UNASSIGNED`) and `Error`, with `as_str` and its decoding from the value in `a0` |
| `mretfs/src/lib.rs` | The `mretfs` crate, shared by the kernel and `build.rs`: the filesystem's on-disk layout, `Superblock` and `Entry` with `encode` and `parse`, `Name`, `Error` |
| `user/src/lib.rs` | What the user programs share: `system_call` (unsafe), the typed `write`, `read`, `yield_now`, `fork` and `Fork`, `exec` and `exit`, `print`, the panic handler |
| `user/src/main.rs` | The program `user`, which the two processes of the boot start in: writes its text and yields twice, checks that eleven bad system calls fail, replaces itself with `second` |
| `user/src/bin/second.rs` | The program `second`: writes one line and exits |
| `user/src/bin/faults.rs` | The program `faults`: touches pages of its stack that are not allocated yet, down to the lowest, then stores under its stack, which ends it |
| `user/src/bin/harts.rs` | The program `harts`: forks and keeps both processes ready until a key is pressed, so that a second hart takes one |
| `user/src/bin/fork.rs` | The program `fork`: forks, the child writes a static and is ended by a store to its code, the parent waits and still reads the old value |
| `user/src/bin/shell.rs` | The program `shell`: prompts, reads a line with its echo and Backspace, replaces itself with the program of that name or says why it cannot, and exits on `exit` |
| `user/linker.ld` | The user programs' layout: linked at `0x4000_0000`, one page-aligned zone per permission |
| `user/build.rs` | Passes `user/linker.ld` to the linker and strips the symbols and debug sections |
| `.cargo/config.toml` | Default target, the runner (`tools/qemu.sh`), `cargo qemu-gdb` alias |
| `tools/qemu.sh` | The runner: the QEMU command line (the machine with its ACLINT, the modern VirtIO transport), with the disk image `DISK_IMAGE` names, or the one `MRET_DISK` names |
| `rust-toolchain.toml` | Pinned stable Rust, the bare-metal target, the components (`clippy`, `llvm-tools`, `rust-analyzer`, `rust-src`, `rustfmt`) |
| `.github/workflows/ci.yml` | CI: format, lint and build checks, then the boot test, on every push and pull request |

## Build pipeline

`cargo build` compiles for `riscv64gc-unknown-none-elf` (`no_std`, `no_main`, panic aborts) and links with Rust's built-in `rust-lld` using `linker.ld`. No GNU cross toolchain is involved.

The repository is a Cargo workspace of four packages: the kernel at the root, `abi`, `mretfs` and `user`. The disk image must hold the user programs' ELF files, and stable Cargo cannot make one package's binaries an input of another's build, so the kernel's `build.rs` builds them: it runs `cargo build --package user` for the same target and profile, with `OUT_DIR/user` as the target and build directory, and reads the six binaries, `user`, `second`, `shell`, `faults`, `fork` and `harts`, from there. Nothing of a user program goes into the kernel image. The nested build has its own directory because the outer `cargo` holds the lock of the main one and the nested one would wait for it forever; `build.rs` sets `CARGO_BUILD_BUILD_DIR` as well as `--target-dir`, for the case where a build directory is configured apart from the target directory. `build.rs` removes `RUSTC_WORKSPACE_WRAPPER` from its environment: `cargo clippy` sets it, and the nested build must produce the programs, not lint them. It runs again when a file under `user/` or `abi/` changes. The user programs are linked with `user/linker.ld` and without their symbols and debug sections, which would be most of each file.

The root package is the workspace's default member, so `cargo build`, `cargo run` and `cargo clippy` act on the kernel (and build the user programs through `build.rs`). `cargo fmt` formats the four packages; linting `abi`, `mretfs` and `user` needs `cargo clippy --workspace`.

`build.rs` then writes the disk image, `disk.img`, in `OUT_DIR`, with the user programs in it, and passes its path to the runner in the `DISK_IMAGE` environment variable (see "Block device" and "Filesystem"). It uses the `mretfs` crate for the layout, a build dependency that cargo compiles for the host.

`cargo run` hands the kernel's ELF to the runner, `tools/qemu.sh`, which runs `qemu-system-riscv64 -kernel` on it with the disk image attached as a VirtIO block device. QEMU loads the kernel at the physical addresses of its ELF segments, from `0x8000_0000`, which are not the addresses it is linked at (see "Memory map"), and with `-bios none` its reset code jumps to the start of RAM whatever the file's entry point says.

## Boot test

`python3 tests/boot.py` boots the debug build in QEMU and fails unless the console output and the exit code are the expected ones; `python3 tests/boot.py --release` does the same for the release build. Any other argument is passed to `cargo run`. That boot takes no trap from S-mode, so it does not exercise the trap stack or the guard page: `--fault` does (see below).

The script types at the console. It reads the output until the shell's first prompt, a line that is `> `, then writes eight lines to QEMU's standard input, a pipe: an empty one, `second` ended by `\r` as a terminal ends a line, `missing`, `faults`, `fork` and `harts`, then an empty one, the key that ends `harts`, and `exit`. With several harts it holds the last two back until a hart has taken a process over (see `--harts` below). It waits for the prompt because QEMU's UART empties its receive FIFO when the kernel turns the FIFO on, in `uart::init`: a byte sent before that may be lost, or not. After the prompt nothing is lost: QEMU only takes a byte from the pipe when the FIFO has room, the handler moves them to the input buffer, and the eight lines are 40 bytes of its 256. The commands that wait while `second` runs stay in the buffer, for the shell the kernel starts next. A run with no shell (`--no-disk`, `--no-filesystem`, a panic) ends without a prompt, and nothing is written.

The kernel stops by itself when the shell exits: `exit` powers off with success through QEMU's test device (`src/test_device.rs`, one 32-bit register at the address the device tree gives, `0x10_0000`). Writing `0x5555` makes QEMU exit with status 0. A panic must end the run too, so the script builds the kernel with the `boot-test` Cargo feature, under which the panic handler powers off with failure after printing the message: writing `0x3333 | 1 << 16` makes QEMU exit with status 1. Without the feature a panic leaves the hart halted, where GDB can inspect it. The call site tests `cfg!(feature = "boot-test")`, not `#[cfg]`, so the default build that CI lints still compiles it.

The script then checks three things:

- the output, compared with `tests/boot.expected` after masking every hexadecimal value: the page addresses depend on the size of the kernel image, so they differ between the debug and release builds. A value of the upper half of Sv39, 16 digits from `0xffffffc000000000` up, becomes `0xffffff?`, and any other `0x?`. So the expected output says which values are the kernel's pointers (the pages, the heap's blocks, the offset itself) and which are not (the addresses the device tree gives, `satp`, a process's addresses): a kernel that ran in the lower half would fail the comparison. The RAM size and the timer frequency are printed in decimal. The script runs QEMU with `-m 256M`, not the default 128 MiB, so the test fails if the kernel does not read the RAM size from the device tree;
- the exit code, which must be 0, or 1 with `--fault`;
- that QEMU exits within 120 seconds, build included. After that a timer kills QEMU, which ends the script's read of the output, and the script fails.

The timer prints nothing, but the output of the two processes of the boot still depends on it: they take turns through `yield`, and a timer interrupt between two of their lines would switch them at another place. The last of the two exits before the first timer interrupt, which comes one second of guest time after `timer::init`. The script runs QEMU with `-icount shift=7`, which advances guest time by 128 ns per executed instruction instead of following the host clock, so that holds however slow the host is: one second is 7.8 million instructions. Between hart 0's `timer::init_hart` and that exit the debug build runs about 1.9 million instructions, 0.24 second of guest time, and the release build 0.04 second: a margin of about 0.76 second, some 5.9 million instructions. With several harts the margin is smaller, since the clock that counts is the first other hart's (see `--harts` below). Each of the two processes takes one page fault in that time, for its `.bss` page. Most of the debug build's time is not the disk. It frees three address spaces (two replaced by `exec`, one on `exit`), and walking the page tables of one takes it about 170 000 instructions, against 7 500 for a sector read, of which each `exec` of `second` makes 5. The shift was 10 (1024 ns per instruction) before `exec`: the debug build would now need 1.7 seconds at that rate. Guest time is not only instructions: while the hart waits in `wfi` for the disk, QEMU advances it with the host clock, a few microseconds per read here. From the shell on, the timer must not matter, since when the shell starts depends on when the script writes its input. With one process it does not: a timer interrupt finds no other process ready and changes nothing, and the shell's lines come in the order it reads the input. `fork` is the one program that makes two, and its lines do not depend on where the timer switches them: the parent prints nothing until `yield` has told it that the child is gone (see "User mode"). A timer interrupt may switch the two, but the boot test does not rely on one. `harts` makes two as well, and prints one line, the parent's, before either can be gone.

The expected output holds the lines of the block device and of the filesystem: the interrupt source and the 256 sectors, the eight files' names, the size and the text of `hello.txt`, the name that is not found, and the refusal of sector 256. Then come the lines that only programs read from the disk can produce, through the queue and its interrupt: the processes' texts, written by `user`, and `hello from the second program`, written after `exec` by a program that is nowhere but on the disk. None of these depends on the profile: no size is printed. The boot's reads happen before hart 0's `timer::init_hart`, so with one hart only those of `exec` eat into the margin above; with several they all count, since the other harts' timers are armed before them. The lines `process 0 returned every page it took` and `process N replaced its program and returned every page of the old one` are verdicts for the same reason: the kernel compares two counts of pages and prints neither. Process 0's first verdict checks the count of the space `kmain` built, its second the count of the space `exec` built. They prove a count, not which pages: one page leaked and another freed twice would cancel out.

Then comes the shell's session. `no process left, starting shell` and the first `> `: the kernel ran the shell when process 1 exited. A second `> ` alone on its line: an empty line prompts again. `> second`, the echo of bytes that went through the UART's interrupt, the input buffer, `read` and `write_user`, then the line of `second`, its exit and a new prompt: the shell ran a program and got the processor back. `> missing`, the kernel's line for the refused `exec`, `missing: file not found` and a prompt: a name that is not a file does not end the shell. `> faults`, then the kernel's line for an `exec` that is not found: the kernel read a name from a stack page it had to allocate for that, since `bad address` would be the result otherwise. `touched its stack below the first page`: store page faults were resolved, each with a new page, and the program read back what it wrote. `touched the lowest page of its stack`: the region goes down to its limit. `process 1 killed: store page fault at 0x?, sepc 0x?: bad address`: the store one byte lower ended the process and not the kernel. The addresses are masked, so the line before each store is what says which one was refused. `no process left, starting shell` and the verdict on the pages of `faults`, which counts the pages its faults and its system call took: a process ended by a fault is freed as one that exits, and the last one is replaced with the shell. `> fork`, then `process 1 forked process 0`: the child took the slot the first process of the boot left. `child wrote 2 and reads 2`: the child's store, to a page `fork` had made read-only, was resolved. `process 0 killed: store page fault at 0x?, sepc 0x?: bad address`: the child's store to its code ended it, and `process 0 returned every page it took but the ones still shared` says the parent is still there, with the pages the two never wrote. `parent still reads 1`: the parent went on, and the child's store did not reach its page, so the child wrote a copy. `process 1 exited with status 0`: it also read back the 3 it wrote last, to a page whose only owner it was by then. The verdict on its pages, after `starting shell`, is the plain one: every page the parent owned went back to the allocator, those it had shared with the child included, so the child had given up its hold on each. It says nothing of a page the child owned alone: the child's own verdict only says that it gave up as many pages as it counted. `> harts`, then `process 1 forked process 0` and the parent's `two processes until a key is pressed`. `process 1 exited with status 0`: the parent read the key, into a stack page it shared with the child, so through a copy. Its verdict is `but the ones still shared`, the child being still there, and `process 0 exited with status 0` follows: the child saw that it was alone. It was the last process, so the shell starts in its slot and is process 0 from then on. `> exit`, then `no process left` with no shell started: the shell's exit ends the run. `hart 0 runs process 0`, after the two processes' creation, is hart 0 leaving its idle loop for the first time, and with one hart the only time a hart does. Before that, each process's two lines `system call 5 failed: bad address` are the `read`s into its code and past the top of its stack.

`python3 tests/boot.py --no-disk` boots without the disk: it sets `MRET_DISK=none`, which the runner reads. The output is compared with `tests/boot.expected` in which the lines from the block device's first to the last of the file are replaced by `no virtio block device` and `no program to run`, so there is one expected file, and the run without a disk must print everything before them unchanged.

`python3 tests/boot.py --no-filesystem` boots with a disk of the same size that holds only zeroes, a temporary file that `MRET_DISK` names. The filesystem's lines are replaced by `no filesystem: bad magic`, and the lines from the first process's creation to the last of the file by `no program to run`; the block device's line and the refused sector stay. Both options take the same other arguments.

`python3 tests/boot.py --harts N` boots with N harts (`-smp N`); without it there is one. `tests/boot.expected` holds the output of four: the three lines `hart 1 running in S-mode` to `hart 3 running in S-mode`, after `kernel address space on`. The script replaces them with the lines of the harts it asked for, none with one hart, so there is still one expected file and the rest of the output must not depend on the number of harts. Above 8 (`MAX_HARTS`), the script expects `N harts, of which only 8 have stacks`, then the lines of harts 1 to 7. The option combines with the others. CI runs it with 4, for the debug and release builds, and with 9.

With several harts the script also checks that a process runs on a second hart. A hart that leaves its idle loop with a process prints `hart N runs process M`: hart 0 at boot, and later any hart that a `fork` woke, or whose tick came, while a process was ready, which needs two processes. `harts` keeps two until a key is pressed, so the script types that key, and `exit`, only once it has read such a line after the boot's. The woken hart does not run at once here: under `-icount` the harts run in turn on one host thread, and it waits for the running hart's turn to end, which the two processes keep short of a tick. Which hart takes which process, and when, depends on the host, since the session starts when the script's input arrives. The script therefore removes every such line but the first before it compares, and fails if there was none to remove. `fork` makes two processes as well, for a much shorter time, and wakes a hart too: the line comes there in the debug build, and the key is then typed without a wait, and not in the release build, whose child is gone before the woken hart's turn. That is why `harts` and its key stay: they make a takeover certain. The script cannot tell a hart that was woken from one whose tick came, a second later at most: that the wake-up works shows under `cargo run -- -smp 4`, where the line comes within a millisecond of `process 1 forked process 0` instead of within a second. Nothing else moves: whichever harts they run on, a process only prints after the one it waits for is gone, verdict included (see "System calls"), and these lines are whole lines between whole lines. With one hart nothing is removed, so a second line of the kind fails the comparison.

`python3 tests/boot.py --no-aclint` boots the machine QEMU has without `aclint=on`: the script adds `-machine aclint=off`, which QEMU merges with the runner's option. The harts must start through the CLINT's `msip` registers, and with several the script expects `no riscv,aclint-sswi: an idle hart waits for its tick` before their lines: the takeover then comes at a tick. CI runs it with 4 harts. After a takeover the session goes on with the processes spread over two harts: one of them exits and leaves its hart idle from the trap handler, the other becomes the shell on whichever hart it is, and the keys still arrive through hart 0. Without a shell (`--no-disk`, `--no-filesystem`) no takeover is expected.

`python3 tests/boot.py --fault kernel-stack-overflow` boots a kernel that must panic. The script adds the Cargo feature `fault-kernel-stack-overflow` to `boot-test`, under which `kmain` calls `overflow_kernel_stack` right after it prints `kernel address space on`: hart 0 has activated the kernel's address space, so its guard page exists, and the other harts are still parked in `_start`, so nothing else prints. The call site tests `cfg!`, as for `boot-test`, and the default build's image does not hold the function. The function recurses for ever, through a function pointer that went through `hint::black_box` and with a use of a local after the call: the compiler can then neither see a recursion to turn into a loop nor make the call a tail call, in the release build as in the debug one, so every call keeps a frame and stores `ra` in it. A frame is a few dozen bytes, far less than the guard page, so the first store under the kernel stack lands in the page and not past it. `sp` is in the guard page when the fault comes: a `trap_entry` that stayed on the interrupted stack would fault again at once, and for ever.

The expected output is `tests/boot.expected` up to the line `kernel address space on`, which shows that the fault did not come earlier, under the boot table, then the panic: `panicked at src/trap.rs:?:?:`, the script masking the line and the column, and `unhandled trap on hart 0: store page fault (scause 0x?) at sepc 0xffffff?, stval 0xffffff?, in the guard page of its kernel stack`. The addresses are masked, so the kernel says itself that `stval` is in the guard page (see "Traps"). The exit code must be 1, the panic handler's power-off with failure. The recursion would not stop at a guard page that is mapped: it would run through the trap stack, the hart's slot included, into `.bss`, and the run would only fail on its timeout. So each call asserts that its frame is not under the guard page, and the run then ends at once with `the kernel stack overflowed without a fault`, which the comparison refuses: checked by hand, once, for both builds. The option excludes `--no-disk` and `--no-filesystem`, and combines with `--harts`, which changes nothing since the harts' lines come after the fault. CI runs it for the debug and release builds. Not exercised: a trap stack overflow, a fault under the boot table, a fault on another hart than hart 0.

The lines of the harts' start come in order because hart 0 releases one hart at a time and waits for its line (see "Harts"), not because of `-icount`. What `-icount` changes with several harts is the clock: QEMU then runs every hart on one host thread, in turn, and guest time is the instructions of all of them. A hart that spun while it waited would make guest time run that much faster, which is why a parked hart and an idle one sleep in `wfi`: an idle hart only runs the few hundred instructions of its idle loop once a second. That tick is what the margin above must hold against, for every hart: the two processes of the boot must be gone before any hart's first tick, or an idle hart takes the one that is ready and the two run at the same time, their lines in another order. Nothing wakes a hart for them either: only a `fork` does, and they are added by `kmain`. The other harts arm their timers when they start, before hart 0 has set up the disk and created the processes. From the first of them to the last exit of the two, the debug build takes 0.43 second of guest time with 4 and with 8 harts, and the release build 0.08: a margin of 0.57 second. Without `-icount`, as under `cargo run -- -smp 4`, each hart has a host thread and the harts really run at the same time; the boot test does not exercise that.

Not exercised: two harts inside a critical section at the same instant (under `-icount` the harts run in turn, though one can now be made to wait for a lock another holds), two harts that read the disk at once, a hart other than 0 that reads the disk (which some runs with several harts do, when the shell ends up on another hart, and none must), a panic with several harts (the other harts halting at their next lock), a machine with no `msip` registers at all, a `fork` that wakes more than one hart, a hart that does not come up, a `fork` that fails (a full table, which no program can fill at a known moment without `wait`, and no page left for the child's tables, which 8 processes cannot bring about), a pair whose first process to exit leaks a page it owned alone (see the verdicts above), a parent that exits before its child, a fault in the shell, a fault with no page left, an instruction page fault, a `read` into a page not touched yet, the last process ended for want of a page (the shell then cannot be loaded either, since the process still holds its pages, and the kernel powers off), Backspace and the bytes the shell drops, a line longer than a name, a full input buffer, that a `read` which fails takes no byte, a `read` of more than one byte or across a page boundary, and the shell failing to load.

The boot test covers a valid image, a missing name and a bad magic. The other errors (`UnsupportedVersion`, `TableOutsideDisk`, `FileOutsideDisk`, `ReadPastEnd`, a disk error), a table longer than one sector and a read that starts inside a sector (the loader's all start on a sector boundary) are not exercised until the format has host unit tests (roadmap T).

When the expected output changes, edit `tests/boot.expected` by hand.

## CI

`.github/workflows/ci.yml` runs on every push and pull request, in one job on `ubuntu-26.04`:

1. `rustup toolchain install` installs the toolchain pinned in `rust-toolchain.toml`. `clippy` and `rustfmt` are listed there because the runner's rustup uses the minimal profile, which leaves them out.
2. `cargo fmt --check`
3. `cargo clippy --workspace -- -D warnings`, which denies rustc warnings as well as clippy's, in the kernel, `abi` and `user`
4. `cargo build`, which builds the user programs too (see "Build pipeline")
5. `cargo build --release`
6. `apt-get update`, then `apt-get install qemu-system-riscv`, which provides `qemu-system-riscv64` (QEMU 10.2)
7. `python3 tests/boot.py`
8. `python3 tests/boot.py --release`
9. `python3 tests/boot.py --no-disk`
10. `python3 tests/boot.py --no-filesystem`
11. `python3 tests/boot.py --harts 4`
12. `python3 tests/boot.py --harts 4 --release`
13. `python3 tests/boot.py --harts 9`
14. `python3 tests/boot.py --harts 4 --no-aclint`
15. `python3 tests/boot.py --fault kernel-stack-overflow`
16. `python3 tests/boot.py --fault kernel-stack-overflow --release`

The runner is pinned instead of `ubuntu-latest` so that neither the package name nor the QEMU version changes when the label moves to another Ubuntu release: on 24.04, `qemu-system-riscv64` is in `qemu-system-misc` (QEMU 8.2). The install skips the recommended packages (disk tools, display modules, UEFI and PXE firmware), which a `-nographic`, `-bios none` boot does not use.

## Invariants to keep in mind

- A process's address space is in the `satp` of one hart at most, the hart `Scheduler::current` names the process for, and only that hart changes or frees it; a hart that runs no process holds the kernel's space. That holds whenever `scheduler::SCHEDULER` is released, and it stands in for a TLB shootdown, which the kernel cannot do (see "Harts"). The rules below about `satp` and `sfence.vma` are written for it. Anything that touches the space of a process another hart runs, or that lets two harts hold one space (threads, say), breaks each of them and needs a TLB shootdown first, which the interrupt between harts does not do yet.
- The supervisor software interrupt carries nothing: a hart that receives it looks at the scheduler's table, and one that receives it for nothing loses nothing. It is only sent with `scheduler::SCHEDULER` held, to a hart whose `current` is `None`, after the process it is for is in the table, and the idle loop clears it before `claim_ready`, not after. Cleared after, an interrupt sent between the claim and the clear would be lost and its process would wait for a tick. Sent outside the lock, the sender would read a `current` that may have changed. `trap_handler` clears the one that is still pending when a hart enters U-mode.
- A kernel address is a physical address plus `paging::PHYSICAL_MEMORY_OFFSET`, and only `paging::physical_to_virtual` and `paging::virtual_to_physical` convert. Physical addresses are the ranges of `Platform`, the device tree's address, what a page table entry and `satp` hold and what the block device is given; everything else is a pointer. Both are a `usize`, so nothing but those two functions' checks and a fault tells one from the other: a physical address used as a pointer is in the lower half, where the kernel maps nothing. The one mix-up that would not fault is the range `page::Allocator::new` skips, which is why it panics on one that starts below free RAM.
- `_start` is the only code that runs at the addresses the image is loaded at. It may only take an address with `lla` or from a constant: an address stored in the image (a `.dword` of a symbol, a table of pointers, a `la` assembled as position-independent code, which reads one) is the one the image is linked at, which M-mode cannot reach. What S-mode will use, `mepc` and `sp`, must have the offset added.
- `paging::BOOT_ROOT` is for the boot only: 1 GiB leaves that allow S-mode everything, no guard page. A hart holds it from `_start` until it activates the kernel's address space, and nothing may put it in `satp` afterwards. The kernel's own mapping is 4 KiB pages.
- The offset is written twice, in `linker.ld` (the distance between its two `ORIGIN`s) and in `src/paging.rs`, and the script's `ASSERT` fails the link when they differ. Every section of the image needs `> DIRECT_MAP AT> RAM` in the script: an orphan section gets a load address in the upper half, and QEMU refuses to start.
- Everything the kernel touches must be in the mapping built by `KernelSpace::new`. A new MMIO device needs its block in `Platform` and mapped there, or its first access is a page fault.
- The kernel's page tables are shared by every process and are not written after `KernelSpace::new` returns. A kernel mapping added later would show up in every process if it falls under a root entry that was already in use, and in none of the existing ones if it needs a new root entry: that step must copy the entry into every process's root, and run an `sfence.vma`.
- User virtual addresses are `0x4000_0000..0x8000_0000` (root entry 1, from `paging::USER_START`) and the kernel maps nothing there, nor anywhere in the lower half: `map` panics on a user mapping outside that gigabyte and on a kernel mapping below the upper half. Where the device tree places a device or RAM no longer matters to the user range. A physical address from 2^38 up does not fit in the upper half, and panics at boot.
- The kernel's `KernelSpace` is a local of `kmain`, whose frame is abandoned when hart 0 runs its first process, and the trap handler does not need it: an idle hart activates the kernel's space from its `satp` value (`hart::kernel_satp`), and `exec` builds an address space from the root of the process that calls it (`AddressSpace::empty_sibling`). That rests on every process root holding the kernel root's entries outside root entry 1, which the rule above about a kernel mapping added later keeps. The shell the kernel starts is built the same way, from the root of the process that just exited. Creating a process while none exists would need the `KernelSpace` in a global.
- While a hart runs a process, its `satp` holds the root table of that process, in U-mode and in the trap handler alike, except inside `Scheduler::switch`, `Scheduler::exit_current` and `Scheduler::replace_current`. After the shell exits it still holds that process's root until the power-off, which is why that process is the only one whose memory is not freed. A hart holds the kernel's own address space before its first process and whenever it idles.
- A process that waits inside the kernel cannot be switched out: there is one kernel stack per hart, and `Scheduler::switch` only copies the frame of a trap from U-mode (see "Scheduler"). The timer arm of `trap_handler` panics on an interrupt taken in S-mode for that reason.
- A hart runs `fence.i` each time it resumes a process (`Process::resume`), and `user::load` ends with a data `fence`: it writes a program through the kernel's mapping of its pages, a page may have held another program's code before, and the hart that runs the program need not be the one that loaded it. Any other code that writes a page U-mode will execute needs a data fence too, and a `fence.i` on the hart that runs the process if that hart may be in U-mode in the process meanwhile.
- There is no console until `probe` finds the UART in the device tree: a print before that is dropped, and a panic before that halts without a message (and, under `boot-test`, without a power-off, so the boot test fails on its timeout with an empty output). Break on the panic handler with GDB to read the message.
- The device tree blob is only read by `probe`, on the boot page table, and `Platform` holds values, not references into the blob. The page allocator still never hands out the blob's pages: later steps will read the tree again (the harts' ids, the UART's interrupt number).
- A driver's base address is 0 until its `init` runs. `uart::print` and `test_device::power_off` test it, because the panic handler can run before `probe` is done, and `sswi::raise` does, because a machine may have no SSWI. `plic` and `timer` do not: `timer::arm` only runs in the trap handler, on an interrupt `timer::init_hart` enables, and in the idle loop, and `plic::claim`, `plic::enable` and `plic::disable` run from `external_interrupt` (in the trap handler or under `trap::wait_for_interrupt`) and from `virtio_block::read_sector`, always after `plic::init`. The other harts are only released after `timer::init` and `plic::init`: with a frequency of 0, a hart's deadline would be now, for ever.
- QEMU does not stop the hart inside the write that powers it off: it records a shutdown request, and the hart may run a little longer. `test_device::power_off` never returns, and its callers run with interrupts masked (the trap handler and the panic handler), so nothing reaches the console after the write. The other harts are not stopped. When the shell exits they are all idle, since it was the last process, and an idle hart only prints when it takes a process.
- The permission zones rely on `linker.ld` starting `.rodata` and `.data` on a page boundary. A section placed between them inherits the zone it lands in.
- The kernel's page tables are never freed, and a process's only as a whole, by `AddressSpace::free`, once `satp` has left the space (it panics otherwise). A live address space changes in two places, each followed by an `sfence.vma`: `AddressSpace::resolve_fault` adds a mapping or makes a shared one writable, and `AddressSpace::fork` clears `W` in the entries it shares. `AddressSpace::activate` requires as much of any other. Mappings are never removed one by one.
- A writable user page with two owners does not exist: `fork` clears `W` in both entries before the parent runs again, and only `unshare` sets it back, on a page with one owner. The count of owners is the allocator's, and an address space's `page_count` counts a shared page once in each space. Nothing checks one against the other: `Process::free` compares `page_count` with what its walk gave up, and only tells from the allocator's count of free pages whether everything went back. A count of owners left too high shows as `but the ones still shared` on a process that shares nothing, and the page never goes back.
- `PTE_COPY_ON_WRITE` is only ever set on a user leaf that was writable, in a writable region. Nothing writable is executable, so the page `unshare` copies is never executed and needs no `fence.i`.
- `AddressSpace::free` relies on `satp` only changing, after boot, in `AddressSpace::activate`, which flushes the TLB, and on the scheduler giving a process to one hart at a time: it checks the `satp` of the hart it runs on, the last that held the space. A `satp` write elsewhere, or ASIDs, would leave translations to freed pages. The same goes for the `sfence.vma` of `resolve_fault` and `fork`, which only reaches the hart that runs it.
- An `AddressSpace` or a `Process` must be given to `free`, not dropped: neither has a `Drop`, and its pages would leak. The walk gives up only what one root owns: the leaves and tables under root entry 1, and the root. `page::Allocator::free` panics on a page that has no owner left, so a page given up twice by the same space is caught, unless another space still owns it, whose page it would then take.
- The guard page under a hart's kernel stack only exists once that hart has activated the kernel's address space, since the boot table maps it: an overflow before runs silently into the hart's trap stack and what is under it. It is one page, so a single stack frame larger than 4 KiB can step over it into the trap stack without faulting. `tests/boot.py --fault kernel-stack-overflow` checks that the page is there for hart 0 and that the fault is taken on the trap stack: `overflow_kernel_stack` must keep a real frame per call, smaller than the page, and must stay unreachable without its feature. A trap from U-mode that resolves a fault or copies user memory runs on the kernel stack with the scheduler's and the allocator's guards held. `fork` moves a `Process`, about 500 bytes, through the kernel stack. The largest buffers on the kernel stack are the 1024 bytes of `user::load`'s prefix, the 512 bytes of a sector in `src/filesystem.rs` and the 256 bytes of `write` and of `read`.
- A trap stack has no guard page. The panic path uses about 2 KiB of its 16 KiB in a debug build. Hart 0's overflow would run into `.bss`, which holds `page::ALLOCATOR`, then fault on the read-only zone: the handler restarts at the top of the trap stack and panics with a store page fault whose `stval` is in the read-only zone. Another hart's would run into the kernel stack of the hart before it.
- A trap handler that faults on every entry (the UART unmapped, say) restarts at the top of its trap stack each time and loops silently.
- `sscratch` holds the stack pointer the next trap starts on: the hart's slot at the top of its trap stack while kernel code runs, the kernel stack pointer while U-mode runs, with a copy of the slot above it. `trap_entry` reads the 16 bytes above its frame without checking them: anything that moves `sscratch` must leave the slot there. Two windows in S-mode break the rule: the start of `trap_entry`, where it holds the interrupted `sp` until the registers are saved, and the end of `trap_entry` and `enter_user`, from the write of `sscratch` to the `sret`. A trap taken in either window would pick the wrong stack, which is why `sstatus.SIE` must stay clear there.
- `tp` holds the hart's id in all kernel code (`hart::id`). `_start` sets it, `trap_entry` puts it back after U-mode, and nothing else may write it: `SpinLock` would take one hart for another, and `trap_handler` asserts it on every trap.
- There is one kernel stack per hart. A trap from U-mode always finds it at the depth `enter_user` left it, under the frames of the idle loop. `scheduler::run` starts the stack again from its top, over whatever was there: `kmain`'s frame the first time on hart 0, so state the trap handler needs must be a global, and the frames of a trap when a hart idles from the trap handler. Only `kmain`, `hart_main` and the end of `trap_handler` may call it, where no guard and nothing with a destructor is alive.
- The kernel never touches a user page through its user virtual address: `sstatus.SUM` is clear, so that access from S-mode is a page fault. It uses its own mapping of the same physical page, in the upper half.
- An address a process passes in a system call is never dereferenced or made into a slice: the kernel reads user memory only through `AddressSpace::read_user`, which checks every page of the range in the process's own table first. It writes it only through `AddressSpace::write_user`, which checks the `W` bit the same way. Both map a page the process may touch and has not touched yet, through `resolve_fault`, and nothing else.
- A user program's file is not trusted, and its code only in part. `Elf::parse` refuses a bad file before anything is mapped, and a page fault the program raises ends the process, not the kernel. Any other exception it raises, apart from `ecall`, still panics the kernel: a well-formed ELF can hold an illegal instruction or a breakpoint.
- A page fault from U-mode is resolved only for an address in a region of the process, for an access the region allows, on a page that is not mapped or, for a store, on a page `fork` shared. A region is recorded by `user::load` and never changes. `resolve_fault` refuses any other page that is already mapped, so a fault on such a page ends the process: every change of a mapping must be followed by an `sfence.vma` that covers it, or a stale translation would kill a correct program.
- A page left to its first touch is zero-filled and never executable: `user::load` maps every page of a read-only or executable segment itself. `resolve_fault` refuses to map a page in an executable region for the same reason: it would need a `fence.i` there.
- `user::load` checks nothing about the program itself: every check is in `Elf::parse`, which it calls with `user::SEGMENT_RANGE` before it maps anything, and an `Elf` only comes from it. The regions it records are the segments' pages, which `Elf::parse` keeps apart and inside the user range, and the stack, which `SEGMENT_RANGE` excludes. `map_user` panics on a page that is already mapped: `load` must be given a fresh address space.
- `user/linker.ld` gives the programs' address as a number, which must be inside `user::SEGMENT_RANGE`. If it is not, `Elf::parse` refuses the program: `kmain` prints `user: segment outside the allowed addresses` and has no program to run.
- The system call ABI is the `abi` crate: a change there rebuilds the kernel and the user programs together, and `build.rs` writes those programs to the disk image of that kernel. A disk from another build (through `MRET_DISK`) holds programs built against its own version of the ABI. A system call with a bad number or a bad address is not an exception: it returns an error to the process.
- The boot test relies on the two processes of the boot exiting before the first timer interrupt of any hart, with a margin of about 0.76 second of guest time in the debug build with one hart and 0.57 with several (see "Boot test"). A longer `user` program, or a slower kernel path, can let hart 0's timer switch them between two lines, or let an idle hart take one of them, and change the order of their lines. So would a wake-up sent for them: `Scheduler::add` must not send one. Nothing is printed for the interrupt itself.
- The boot test's input must fit in the input buffer, 256 bytes, with what is not read yet: a byte that arrives when it is full is dropped, and the session would differ from one run to the next.
- `sstatus.SIE` is never set, so interrupts only trap while U-mode runs, never in kernel code. Kernel code that waits for a device handles its interrupt without a trap, with `trap::wait_for_interrupt`: `uart::handle_interrupt` and `virtio_block::handle_interrupt` can therefore run from `kmain`, or later from a system call, and must not rely on a trap frame. `trap_entry` saves only integer registers. That is safe because `mstatus.FS` is Off after reset: a floating-point instruction would trap as illegal instead of corrupting state.
- The UART's output is behind `OUTPUT`, held for a whole `print`, so the lines of two harts do not mix. A `Display` that prints or takes a lock inside a `println!` would do it with `OUTPUT` held. Every print happens with `sstatus.SIE` clear, in `kmain`, `hart_main` or the trap handler, so no line is interrupted by another on its own hart. Every print happens with `sstatus.SIE` clear in the idle loop too. The panic handler still calls `trap::disable_interrupts` before printing, so that it stays correct if kernel code later runs with interrupts on. `halt` clears `sie`: `wfi` wakes on any interrupt enabled in `sie` even with `sstatus.SIE` clear, and a timer that is not armed again stays pending, so the hart would otherwise spin at full speed.
- A `SpinLock` guard must be dropped before `trap::enter_user`, which never returns: the lock would stay held and the first `lock` in the trap handler would panic, its hart holding it already. The idle loop takes the `scheduler::SCHEDULER` guard for one statement only for that reason. The same holds for `scheduler::run`, which abandons the stack: `kmain` and `hart_main` hold none when they call it, and `trap_handler` calls it itself, once the functions that held guards have returned. And for the `sret` at the end of `trap_entry`: `trap_handler` drops every guard before it returns.
- The panic handler must not take a `SpinLock`, `OUTPUT` included: it prints with `uart::print_from_panic`. A panic can start while one is held, and no guard is dropped after it (the target aborts on panic, and the handler never returns), so the lock stays held. It calls `lock::enter_panic` first, and from then on `SpinLock::lock` halts the hart that calls it: nothing runs afterwards on the panicking hart, and the others stop at their next lock. Kernel code that must run after a panic cannot take a lock.
- `SpinLock` guards must be dropped in the reverse order of their locks, which scoping does by default. There is no nesting count: with interrupts on, dropping the outer guard first would enable them while the inner lock is still held. Eight locks exist, `page::ALLOCATOR`, the heap's, `scheduler::SCHEDULER`, `filesystem::FILESYSTEM`, the block driver's `REQUEST` and `DEVICE`, and the UART's `INPUT` and `OUTPUT`. `OUTPUT` is the innermost of all: a `println!` may run with any of the others held, the scheduler's by the temporaries of its own arguments, and nothing is locked while it is held. `DEVICE` and `INPUT` come next: nothing but `OUTPUT` is locked while one is held (`virtio_block::init` takes `page::ALLOCATOR` for its two pages and releases it before it takes `DEVICE`), and they are never held together. `REQUEST` is above both: `read_sector` holds it for a whole read, takes `DEVICE` inside it, and waits inside it for interrupts whose handlers take `DEVICE` or `INPUT`. With several harts the order is what keeps two of them from waiting for each other for ever, which no panic would report. `filesystem::FILESYSTEM` is only ever held alone, for the statement that copies the value. The nesting is always in the same order: `scheduler::SCHEDULER`, then `page::ALLOCATOR`, then `REQUEST`, then `DEVICE`, and the heap's lock, which nothing takes with the scheduler's any more, then `page::ALLOCATOR` (in `Heap::alloc`). `yield` takes `scheduler::SCHEDULER` alone. `write`, `read`, `fork`, the copy of the name in `exec` and the page fault handler take `page::ALLOCATOR` with the scheduler's guard held, since they may map or copy a page, and `read` takes `INPUT` inside both. `exit` and a fault that ends a process (`end_current`) take `page::ALLOCATOR` to free the process with the scheduler's guard held, which they keep until the verdict is printed, and drop that guard before they start the shell, since `replace_program` locks it. `exec` nests four: it builds the new process with the scheduler's guard held and `page::ALLOCATOR` locked inside it, and each sector it reads locks `REQUEST`, then `DEVICE`. Every other hart's trap waits for the scheduler's lock for the length of that load. It drops both before it locks `page::ALLOCATOR` again to free the old process, and an `exec` that fails has dropped both before `return_result` locks the scheduler to print the error.
- `virtio_block::read_sector` waits by handling interrupts, so its caller must not hold a lock that an interrupt handler takes (`DEVICE`, `INPUT`), and it must not be called from `virtio_block::handle_interrupt`. The disk's source must only ever be enabled in the PLIC context of the hart that waits: a hart that claims it for another leaves that one asleep. A caller may hold `page::ALLOCATOR`, as `create_processes` does, and `scheduler::SCHEDULER` with it, as `exec` does: no external interrupt handler takes them. So a handler that `trap::wait_for_interrupt` can run (`uart::handle_interrupt`, `virtio_block::handle_interrupt`) must never take either, nor allocate from the heap, which locks `page::ALLOCATOR` to refill: which is why the UART's input buffer has a fixed size, and why `uart::handle_interrupt` takes `INPUT` alone. Nothing may wait while it holds `INPUT`: the handler would find it held by its own hart and panic. The same holds for everything in `src/filesystem.rs` that reads the disk (`mount`, `next_file`, `find`, `read_exact_at`).
- The memory shared with the block device (`Queue`, `Request`) is never behind a reference: the device writes it at any time between a notification and its interrupt. Raw pointers and volatile accesses only.
- The disk image holds the user programs, so there is one per build, in the `OUT_DIR` of the `build.rs` run that built the kernel, and the runner gets its path from cargo (`DISK_IMAGE`), not from the kernel's path. A kernel booted with another profile's image (through `MRET_DISK`, say) still mounts it and runs the programs it holds, which are then another build's.
- What the disk holds is not trusted. `mretfs` parses fixed-size arrays at constant offsets, `File` only exists for sectors inside the disk, and every sum of fields that could overflow is checked, the others being bounded by an earlier check (`mount`'s table check, what a `File` guarantees): a bad image is a `filesystem::Error`, never a panic. A new field must keep that.
- The filesystem's layout is the `mretfs` crate: a change there rebuilds the kernel and `build.rs` together, and must change the version when an older kernel would misread the new image.
- Nothing may allocate from the heap (`Box`, `Vec`) while holding the `page::ALLOCATOR` guard: a refill would lock `page::ALLOCATOR` a second time on the same hart and panic. An address space's regions are a fixed array for that reason. `kmain` runs its heap demonstration after dropping the guard.
- The panic handler must not allocate, for the same reason it must not take a `SpinLock`: a panic can start inside the heap, with its lock held. It formats the message straight to the UART, with no `format!` and no `String`.
- The trap handler does not use the heap yet: `Scheduler::switch`, `Scheduler::exit_current`, the system calls and the page fault handler do not allocate from it (`write`, `read` and `exec` copy into buffers on the kernel stack, a fault and `fork` take whole pages from `page::ALLOCATOR`, and the scheduler's table is an array in the static). It could: interrupts only land while U-mode runs, so only an exception raised inside the heap can find its lock held, and every exception taken in S-mode but a breakpoint panics.
- The kernel is loaded at `0x8000_0000`, linked at that address plus `PHYSICAL_MEMORY_OFFSET`, and is not relocatable: RAM must start there, whatever its size. `-m` can change freely; a machine whose RAM starts elsewhere needs both `ORIGIN`s in `linker.ld` changed.
- A fault before `trap::init` runs (`stvec = 0`), or in M-mode (`mtvec = 0`), still loops silently at address 0. So does a hart without Sv39 (`-cpu rv64,mmu=off`): `_start` does not check that `satp` took the boot table, and the `mret` lands on an address nothing translates. Use GDB to see where it started. GDB reads the symbols at the addresses the image is linked at, so a breakpoint on a symbol works from the `mret` of `_start` on; inside `_start` the hart is at the load addresses, and a breakpoint there is `break *0x80000000`.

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
- [x] Context switch and a round-robin scheduler on the timer tick
- [x] System call table: `write`, `exit`, `yield`, with checked copies from user memory
- [x] ELF loader for a user program embedded in the kernel image
- [x] Free a process's memory on exit: its user pages, their page tables and its root

C. Storage (Marz 9–11):

- [x] VirtIO block driver (MMIO transport, virtqueue, PLIC interrupt)
- [x] Read-only filesystem: a flat table of files (mretfs), written by the build, read by name
- [x] `exec` from disk: the processes run programs read from the filesystem, and `exec` replaces a process's program with another file's

D. Beyond the course:

- [x] UART input buffer, `read` system call, a small shell
- [x] Handled page faults from U-mode: lazy allocation of the stack and of `.bss`, a process ended on a fault the kernel does not resolve
- [x] Copy-on-write `fork`: pages shared until a store, a count of owners per page
- [x] SMP: start the other harts, a kernel stack and a trap stack per hart, a real spinlock
- [x] SMP: processes on every hart: a `current` and an idle loop per hart, a timer and a PLIC context per hart, no TLB shootdown since a space is only active on the hart that changes it
- [x] SMP: an interrupt between harts (ACLINT SSWI), so that an idle hart takes a forked child at once
- [x] Higher-half kernel: the image, RAM and the devices at a fixed offset in the upper half of Sv39, the lower half left to the processes

T. Tests and CI (interleaved with the chapters above):

- [x] Fault boot tests: a boot variant that must panic with a given cause, starting with the kernel stack overflow
- [ ] Host unit tests (`cargo test`) for the logic that needs no hardware: Sv39 index and entry encoding, the page-table walk of `AddressSpace::free`, device tree parsing, ELF parsing (every `elf::Error`)
- [ ] In-kernel benchmarks under QEMU's deterministic instruction counting, checked in CI: cost per operation against a committed baseline, and cost at N against 2N to catch a change of algorithmic complexity
- [ ] Size budgets in CI: kernel image size and boot instruction count must stay under a committed limit
