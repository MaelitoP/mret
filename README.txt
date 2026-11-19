mret is a small RISC-V operating system written in Rust. It is a personal project for learning how a kernel boots and runs, starting from the first instruction, with no firmware, bootloader crate or dependencies.

It runs on QEMU's virt machine (RV64GC) and uses stable Rust. The name comes from mret, the instruction used to leave machine mode and enter the kernel in supervisor mode. ARCHITECTURE.md describes the boot sequence and kernel internals.

Development requires rustup, QEMU and a RISC-V debugger. On macOS, install the tools with Homebrew:

    brew install qemu riscv64-elf-gdb

rust-toolchain.toml pins the Rust version and installs the riscv64gc-unknown-none-elf target on the first build. To boot the kernel:

    cargo run

The kernel prints:

    mret: kernel running in S-mode on hart 0
    device tree at 0x87e00000: RAM 0x80000000..0x88000000 (128 MiB), timebase 10000000 Hz
    uart at 0x10000000, plic at 0xc000000, test device at 0x100000
    allocated pages at 0x80027000 and 0x80028000
    freed 0x80027000, next allocation reuses 0x80027000
    paging on (Sv39, identity-mapped)
    created process: satp 0x800000000008006f, entry 0x40000000, stack top 0x40002000
    boxed 42 at 0x80074000
    freed the box, next box reuses 0x80074000
    vector of 100 squares at 0x8007a000, sum 328350
    a request above one page fails
    ecall from U-mode: syscall 42
    trap handler allocated and freed page 0x8007c000
    tick
    tick
    ...

The page and heap addresses, and the root table in satp, depend on the size of the kernel image. After them come the user program's system call, then one "tick" per second, from the supervisor timer interrupt. Characters typed in the console are echoed back between ticks.

Quit QEMU with Ctrl-A, then X.

To debug the boot sequence, start QEMU paused and listening for GDB on port 1234:

    cargo qemu-gdb

In another terminal, connect to QEMU and break at the kernel entry point:

    riscv64-elf-gdb target/riscv64gc-unknown-none-elf/debug/mret -ex 'target remote :1234'
    (gdb) info registers priv
    (gdb) break mret::kmain
    (gdb) continue
    (gdb) info registers priv

The privilege register starts at 3 (machine mode) and changes to 1 (supervisor mode) when the kernel starts. GDB's "info threads" lists one thread per hart. Run "cargo qemu-gdb -smp 4" to watch harts 1 through 3 park in _start.

On Apple Silicon, inspect the disassembly and section layout with:

    LLVM="$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin"
    "$LLVM/llvm-objdump" -d target/riscv64gc-unknown-none-elf/debug/mret | less
    "$LLVM/llvm-objdump" -h target/riscv64gc-unknown-none-elf/debug/mret

The project follows Stephen Marz's The Adventures of OS:
https://osblog.stephenmarz.com/

Other references are xv6-riscv and its book, which cover an operating system for the same machine:
https://github.com/mit-pdos/xv6-riscv
https://pdos.csail.mit.edu/6.1810/

The RISC-V specifications, particularly the Privileged Architecture volume, describe the instructions and privilege modes used here:
https://riscv.org/specifications/ratified/
