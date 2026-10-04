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
   8. Programs PMP entry 0 to give S/U-mode read/write/execute access to all physical memory. Without it, the first S-mode instruction fetch faults (`mcause = 1`).
   9. Runs `mret`. `a0` and `a1` are untouched, so they become `kmain`'s arguments.
3. **`kmain(hart_id, dtb)`** (`src/main.rs`, S-mode) sets up the UART and the trap vector, prints, runs the trap demo, then halts in a `wfi` loop.

## Traps

A trap is the CPU leaving the current instruction stream: an exception (caused by the current instruction) or an interrupt (from outside). Exceptions are delegated to S-mode, so the hardware:

1. writes the cause to `scause` (bit 63 set for interrupts), the faulting PC to `sepc`, and extra detail to `stval` (bad address, or the illegal instruction's encoding);
2. clears `sstatus.SIE`, so no interrupt nests inside the handler;
3. jumps to `stvec`.

`trap::init` points `stvec` at `trap_entry` (direct mode: one handler for every cause). `trap_entry` (`global_asm!` in `src/trap.rs`) pushes the 16 caller-saved registers on the current stack, calls the Rust `trap_handler`, restores them and runs `sret`, which returns to `sepc`. Callee-saved registers need no saving: the Rust handler preserves them.

`trap_handler` handles breakpoints by advancing `sepc` past the `ebreak` (2 or 4 bytes, from the instruction's low bits). Every other cause panics with its name, `scause`, `sepc` and `stval`.

`kmain` currently demonstrates both paths: an `ebreak` that returns, then a read of `mstatus`, which is illegal in S-mode and panics.

## Memory map

| Address | What |
|---------|------|
| `0x0000_1000` | QEMU reset code (ROM) |
| `0x1000_0000` | NS16550A UART (MMIO) |
| `0x8000_0000` | Start of RAM; `_start` lives here |
| | `.text`, `.rodata`, `.data`, `.bss`, in that order |
| | `.stack`: 64 KiB, grows down from `_stack_top` |
| `0x87e0_0000` | Device tree blob, placed by QEMU (passed in `a1`) |
| `0x8800_0000` | End of RAM (QEMU default 128 MiB) |

`linker.ld` lays out the kernel image. Everything after `_stack_top` is free RAM, with nothing managing it yet.

## Source layout

| File | Role |
|------|------|
| `src/boot.rs` | `_start`: M-mode entry, the switch to S-mode |
| `src/main.rs` | `kmain`, panic handler, `halt` |
| `src/trap.rs` | Trap entry/exit (`trap_entry`), `trap_handler`, cause names |
| `src/uart.rs` | NS16550A driver: `init`, polling byte output, `println!` |
| `linker.ld` | Memory layout and the `_bss_*` / `_stack_top` symbols |
| `build.rs` | Passes `linker.ld` to the linker |
| `.cargo/config.toml` | Default target, QEMU runner, `cargo qemu-gdb` alias |
| `rust-toolchain.toml` | Pinned stable Rust, the bare-metal target, `llvm-tools` |

## Build pipeline

`cargo build` compiles for `riscv64gc-unknown-none-elf` (`no_std`, `no_main`, panic aborts) and links with Rust's built-in `rust-lld` using `linker.ld`. No GNU cross toolchain is involved. `cargo run` hands the ELF to `qemu-system-riscv64 -kernel`, which loads it at its link addresses.

## Invariants to keep in mind

- Only hart 0 runs Rust code. There is one stack and no locking, so starting other harts needs a stack per hart and a lock around the UART.
- The UART driver dereferences physical address `0x1000_0000`. Once paging is enabled, that address must be mapped (identity or otherwise).
- Traps only come from kernel code, so `trap_entry` uses the current kernel stack. Traps from U-mode will need `sscratch` and a separate kernel stack.
- A fault before `trap::init` runs (`stvec = 0`), or in M-mode (`mtvec = 0`), still loops silently at address 0. Use GDB to see where it started.

## Roadmap (Marz course chapters)

- [x] Ch. 1: Taking control of RISC-V (boot, M-mode → S-mode)
- [ ] Ch. 2: UART input
- [ ] Ch. 3: Page allocator, Sv39 MMU
- [x] Ch. 4: Traps and exceptions, S-mode version (`stvec`, `medeleg`)
- [ ] Ch. 5: External interrupts (PLIC), timer (CLINT)
- [ ] Ch. 6–8: Processes, system calls
- [ ] Ch. 9–11: VirtIO block driver, filesystem, user processes
