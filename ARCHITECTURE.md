# Architecture

## Privilege levels

RISC-V has three privilege modes. mret uses two of them today:

| Mode | Level | Who runs there in mret |
|------|-------|------------------------|
| M (Machine) | 3 | `_start` in `src/boot.rs`: full hardware access, the "firmware" |
| S (Supervisor) | 1 | `kmain` and everything after it: the kernel |
| U (User) | 0 | nothing yet: user processes, later |

QEMU runs with `-bios none`, so no OpenSBI or other firmware runs first. mret does the machine-mode setup itself.

## Boot flow

1. **QEMU reset code** (at `0x1000`, M-mode) puts the hart id in `a0` and the device tree address in `a1`, then jumps to `0x8000_0000`.
2. **`_start`** (`src/boot.rs`, M-mode) is a naked function placed first in `.text` by the `.text.boot` section:
   1. Every hart except hart 0 parks in a `wfi` loop.
   2. Sets `sp` to `_stack_top` (from `linker.ld`).
   3. Zeroes `.bss` from `_bss_start` to `_bss_end`.
   4. Sets `mstatus.MPP = S` so that `mret` lands in supervisor mode.
   5. Sets `mepc = kmain` so that `mret` jumps there.
   6. Sets `satp = 0`, so paging is off and S-mode uses physical addresses.
   7. Sets `medeleg` so that every exception raised in S/U-mode goes to the S-mode handler (`stvec`) instead of M-mode.
   8. Sets `mideleg.STI` and `mideleg.SEI` so that the supervisor timer and external interrupts also go to `stvec`.
   9. Sets `mcounteren.TM` and `menvcfg.STCE`, which let S-mode read `time` and program `stimecmp` (the Sstc extension). Without both, touching `stimecmp` in S-mode is an illegal instruction.
   10. Programs PMP entry 0 to give S/U-mode read/write/execute access to all physical memory. Without it, the first S-mode instruction fetch faults (`mcause = 1`).
   11. Runs `mret`. `a0` and `a1` are untouched, so they become `kmain`'s arguments.
3. **`kmain(hart_id, dtb)`** (`src/main.rs`, S-mode) sets up the UART and the trap vector, prints, builds the page allocator and demonstrates it, arms the timer, sets up the PLIC, enables interrupts (`sstatus.SIE`), then waits in a `wfi` loop. From then on the kernel only runs in the trap handler.

## Traps

A trap is the CPU leaving the current instruction stream: an exception (caused by the current instruction) or an interrupt (from outside). Exceptions and the supervisor timer and external interrupts are delegated to S-mode, so the hardware:

1. writes the cause to `scause` (bit 63 set for interrupts), the faulting PC to `sepc`, and extra detail to `stval` (bad address, or the illegal instruction's encoding);
2. clears `sstatus.SIE`, so no interrupt nests inside the handler;
3. jumps to `stvec`.

`trap::init` points `stvec` at `trap_entry` (direct mode: one handler for every cause). `trap_entry` (`global_asm!` in `src/trap.rs`) pushes the 16 caller-saved registers on the current stack, calls the Rust `trap_handler`, restores them and runs `sret`, which returns to `sepc`. Callee-saved registers need no saving: the Rust handler preserves them.

`trap_handler` handles:

- the supervisor timer interrupt: prints `tick` and re-arms the timer. `sepc` already points at the interrupted instruction, so it is left alone;
- the supervisor external interrupt: claims the source from the PLIC, runs its driver (`uart::handle_interrupt`), then completes it. See "External interrupts" below;
- breakpoints: advances `sepc` past the `ebreak` (2 or 4 bytes, from the instruction's low bits).

Every other cause panics with its name, `scause`, `sepc` and `stval`.

## Timer

mret uses the Sstc extension: S-mode writes the deadline to `stimecmp`, and the hart raises the supervisor timer interrupt (`sip.STIP`) while `time >= stimecmp`. No M-mode code runs after boot. The older scheme, an M-mode handler that programs the CLINT's `mtimecmp` and forwards the interrupt to S-mode, is not needed.

`time` counts at the `timebase-frequency` of QEMU virt's device tree, 10 MHz, hardcoded as `TICKS_PER_SECOND` in `src/timer.rs`.

- `timer::init` arms the first deadline and enables `sie.STIE`. It must run before `trap::enable_interrupts`: `stimecmp` holds an arbitrary value until the first write, so the interrupt may already be pending.
- `timer::arm` sets `stimecmp = time + TICKS_PER_SECOND`. Writing `stimecmp` also clears the pending interrupt, so the handler must re-arm before `sret` or it traps again immediately. A late tick shifts the next one instead of firing a burst to catch up.

## External interrupts

Devices do not interrupt the hart directly. Their lines go to the PLIC (platform-level interrupt controller), which raises the supervisor external interrupt (`sip.SEIP`) while an enabled source is pending. On QEMU virt the UART is source 10, and hart 0 has two PLIC contexts: 0 for M-mode, 1 for S-mode. mret only uses context 1.

- `uart::init` sets `IER` bit 0, so the UART asserts its line while the receive FIFO holds data.
- `plic::init` gives source 10 priority 1 (priority 0 means "never interrupt"), enables it for context 1, sets the context's threshold to 0 and enables `sie.SEIE`.
- In the trap handler, `plic::claim` reads the claim register: it returns the pending source and masks it until `plic::complete` writes the same number back. A claim of 0 means nothing is pending and is ignored. Any source other than the UART panics, since no other is enabled.
- `uart::handle_interrupt` reads bytes until the FIFO is empty and echoes each one. The line is level-triggered, so leaving a byte in the FIFO would re-raise the interrupt right after `complete`.

The echo translates two keys and keeps no state: Enter (`\r`) is echoed as `\r\n`, and Backspace (`0x7f` or `0x08`) as `\b \b`, which erases the previous character on the terminal. There is no input buffer yet, so the kernel sends the erase even when nothing was typed; the terminal stops at column 0, and kernel output always ends its line, so only the current line can be erased.

## Memory map

| Address | What |
|---------|------|
| `0x0000_1000` | QEMU reset code (ROM) |
| `0x0c00_0000` | PLIC (MMIO) |
| `0x1000_0000` | NS16550A UART (MMIO) |
| `0x8000_0000` | Start of RAM; `_start` lives here |
| | `.text`, `.rodata`, `.data`, `.bss`, in that order |
| | `.stack`: 64 KiB, grows down from `_stack_top` |
| `_free_ram_start` | Free RAM, in 4 KiB pages, managed by `page::Allocator` |
| `0x87e0_0000` | Device tree blob, placed by QEMU (passed in `a1`), inside free RAM but never allocated |
| `0x8800_0000` | End of RAM, `_ram_end` (QEMU default 128 MiB) |

`linker.ld` lays out the kernel image and defines `_free_ram_start` (the first page boundary after the stack) and `_ram_end`.

## Physical memory

`page::Allocator` (`src/page.rs`) hands out the RAM between `_free_ram_start` and `_ram_end` one 4 KiB page at a time. It is a free list threaded through the free pages themselves: the first word of each free page holds the address of the next one, and the allocator only stores the head. It needs no memory of its own, and `alloc` and `free` are O(1). It cannot allocate several contiguous pages, which nothing needs yet.

- `Allocator::new(dtb)` pushes every page of the range onto the list, from the top down so that pages come out in ascending order. It skips the pages that hold the device tree: the blob's header gives its size (`totalsize`, big-endian, after the `0xd00dfeed` magic), and a wrong magic panics.
- `alloc` pops the head and zeroes the page. It returns `None` when RAM is exhausted.
- `free` pushes the page back, so the next `alloc` returns the page freed last. It panics on an address that is not a page boundary inside free RAM, but does not detect a page freed twice.

`kmain` owns the allocator and lends it by `&mut`. There is no global, so the trap handler cannot reach it and an interrupt can never land in the middle of a list update.

## Source layout

| File | Role |
|------|------|
| `src/boot.rs` | `_start`: M-mode entry, the switch to S-mode |
| `src/main.rs` | `kmain`, panic handler (interrupts off, print, halt), `halt` |
| `src/trap.rs` | Trap entry/exit (`trap_entry`), `trap_handler`, cause names, `enable_interrupts` / `disable_interrupts` |
| `src/page.rs` | `Allocator`: physical page allocator (free list), `alloc` / `free` |
| `src/timer.rs` | Supervisor timer: `init`, `arm` (programs `stimecmp`) |
| `src/plic.rs` | PLIC driver for hart 0's S-mode context: `init`, `claim`, `complete` |
| `src/uart.rs` | NS16550A driver: `init`, polling byte output, `println!`, `handle_interrupt` (echoes received bytes) |
| `linker.ld` | Memory layout and the `_bss_*` / `_stack_top` / `_free_ram_start` / `_ram_end` symbols |
| `build.rs` | Passes `linker.ld` to the linker |
| `.cargo/config.toml` | Default target, QEMU runner, `cargo qemu-gdb` alias |
| `rust-toolchain.toml` | Pinned stable Rust, the bare-metal target, `llvm-tools` |

## Build pipeline

`cargo build` compiles for `riscv64gc-unknown-none-elf` (`no_std`, `no_main`, panic aborts) and links with Rust's built-in `rust-lld` using `linker.ld`. No GNU cross toolchain is involved. `cargo run` hands the ELF to `qemu-system-riscv64 -kernel`, which loads it at its link addresses.

## Invariants to keep in mind

- Only hart 0 runs Rust code. There is one stack and no locking, so starting other harts needs a stack per hart and a lock around the UART.
- The UART and PLIC drivers dereference physical addresses `0x1000_0000` and `0x0c00_0000`. Once paging is enabled, those addresses must be mapped (identity or otherwise).
- Traps only come from kernel code, so `trap_entry` uses the current kernel stack. Traps from U-mode will need `sscratch` and a separate kernel stack.
- Interrupts can land between any two instructions once `sstatus.SIE` is set. `trap_entry` saves only integer registers. That is safe because `mstatus.FS` is Off after reset: a floating-point instruction would trap as illegal instead of corrupting state.
- The UART has no lock, so `kmain` must not print after `trap::enable_interrupts`: a `tick` or an echoed key could land in the middle of its line. `tick` and the echo both run in the trap handler with `sstatus.SIE` clear, so they never interleave with each other. The panic handler calls `trap::disable_interrupts` before printing for the same reason, which also stops the ticks after a panic. It also clears `sie`: `wfi` wakes on any interrupt enabled in `sie` even with `sstatus.SIE` clear, and the unarmed timer stays pending, so `halt` would otherwise spin at full speed.
- The page allocator has no lock and is only reachable through `kmain`'s `&mut`. Allocating from the trap handler (system calls, page faults) will need a global behind a lock that also disables interrupts.
- The RAM size is the `LENGTH` of `RAM` in `linker.ld`, not read from the device tree. Running QEMU with a different `-m` needs that value changed.
- A fault before `trap::init` runs (`stvec = 0`), or in M-mode (`mtvec = 0`), still loops silently at address 0. Use GDB to see where it started.

## Roadmap (Marz course chapters)

- [x] Ch. 1: Taking control of RISC-V (boot, M-mode → S-mode)
- [x] Ch. 2: UART input (interrupt-driven echo; no input buffer yet)
- [x] Ch. 3, first half: physical page allocator
- [ ] Ch. 3, second half: Sv39 page tables, paging on
- [x] Ch. 4: Traps and exceptions, S-mode version (`stvec`, `medeleg`)
- [x] Ch. 5: External interrupts (PLIC, UART source only), timer (via Sstc instead of the CLINT)
- [ ] Ch. 6–8: Processes, system calls
- [ ] Ch. 9–11: VirtIO block driver, filesystem, user processes
