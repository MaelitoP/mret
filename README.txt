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
    allocated pages at 0x80037000 and 0x80038000
    freed 0x80037000, next allocation reuses 0x80037000
    paging on (Sv39, identity-mapped)
    user program: entry 0x400001fc, stack top 0x7ffff000
    refused a truncated ELF: a header or a segment is outside the file
    refused an ELF larger than its allowed addresses: segment outside the allowed addresses
    created process 0: satp 0x800000000008007f
    created process 1: satp 0x8000000000080088
    boxed 42 at 0x80092000
    freed the box, next box reuses 0x80092000
    vector of 100 squares at 0x80098000, sum 328350
    a request above one page fails
    virtio block device at 0x10008000: interrupt source 8, 256 sectors
    filesystem: 2 files
    file hello.txt
    file user
    hello.txt: 20 bytes: hello from the disk
    user: identical to the embedded user program
    missing: file not found
    refused sector 256: sector 256 is outside the disk
    hello from process 0
    hello from process 1
    hello from process 0
    hello from process 1
    process 0: system call 1 failed: bad address
    process 0: system call 1 failed: bad address
    process 0: system call 1 failed: bad address
    process 0: system call 0 failed: unknown system call
    process 0 exited with status 0
    process 0 returned every page it took
    process 1: system call 1 failed: bad address
    process 1: system call 1 failed: bad address
    process 1: system call 1 failed: bad address
    process 1: system call 0 failed: unknown system call
    process 1 exited with status 0
    no process left

The page and heap addresses, and the root tables in satp, depend on the size of the kernel image. The user program is a separate executable (the user crate), built with the kernel and embedded in its image as an ELF file. The kernel checks the file before it maps anything, and shows two files it refuses: one cut short, and one with a segment above the addresses it is allowed. QEMU runs with a small disk image, which the build writes, attached as a VirtIO block device: the kernel finds it in the device tree and reads it sector by sector through the device's queue and its interrupt. The image holds a small read-only filesystem with two files, a text and the user program. The kernel mounts it, lists the files, reads both by name, checks that the program on the disk is the one it embeds, reports a name that is not there, and refuses to read a sector past the end of the disk. The programs do not run from the disk yet. After that come two processes that run the program, each in its own address space, and ask the kernel for services through system calls. Each one writes its text, then yields the processor to the other, twice. Then each tries to write from memory it does not own (a range running past its stack, the kernel image, an address outside the valid range that would otherwise reach its own stack) and to make a system call that does not exist: the kernel refuses all four and says so, and the process checks that it got the errors before it exits. When a process other than the last exits, the kernel frees its pages and page tables and checks that the allocator got back as many pages as the process took. When the last process exits, the kernel powers QEMU off.

To stop QEMU before that, press Ctrl-A, then X.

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
