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
    allocated pages at 0xffffffc0800dc000 and 0xffffffc0800dd000
    freed 0xffffffc0800dc000, next allocation reuses 0xffffffc0800dc000
    kernel address space on (Sv39, physical memory at 0xffffffc000000000)
    boxed 42 at 0xffffffc080126000
    freed the box, next box reuses 0xffffffc080126000
    vector of 100 squares at 0xffffffc08012c000, sum 328350
    a request above one page fails
    virtio block device at 0x10008000: interrupt source 8, 256 sectors
    filesystem: 8 files
    file hello.txt
    file user
    file second
    file shell
    file truncated
    file faults
    file fork
    file harts
    hello.txt: 20 bytes: hello from the disk
    missing: file not found
    refused sector 256: sector 256 is outside the disk
    created process 0 from the file user: satp 0x8000000000080130
    created process 1 from the file user: satp 0x8000000000080139
    hart 0 runs process 0
    hello from process 0
    hello from process 1
    hello from process 0
    hello from process 1
    process 0: system call 1 failed: bad address
    process 0: system call 1 failed: bad address
    process 0: system call 1 failed: bad address
    process 0: system call 0 failed: unknown system call
    process 0: system call 4 failed: file not found
    process 0: system call 4 failed: bad address
    process 0: system call 5 failed: bad address
    process 0: system call 5 failed: bad address
    process 0: system call 4 failed: file not found
    process 0: system call 4 failed: not an executable
    process 0: system call 4 failed: not an executable
    process 0 replaced its program and returned every page of the old one
    hello from the second program
    process 0 exited with status 0
    process 0 returned every page it took
    process 1: system call 1 failed: bad address
    process 1: system call 1 failed: bad address
    process 1: system call 1 failed: bad address
    process 1: system call 0 failed: unknown system call
    process 1: system call 4 failed: file not found
    process 1: system call 4 failed: bad address
    process 1: system call 5 failed: bad address
    process 1: system call 5 failed: bad address
    process 1: system call 4 failed: file not found
    process 1: system call 4 failed: not an executable
    process 1: system call 4 failed: not an executable
    process 1 replaced its program and returned every page of the old one
    hello from the second program
    process 1 exited with status 0
    no process left, starting shell
    process 1 replaced its program and returned every page of the old one
    >

At the prompt, type the name of a program on the disk and press Enter. The kernel runs it, then the shell again:

    > second
    process 1 replaced its program and returned every page of the old one
    hello from the second program
    process 1 exited with status 0
    no process left, starting shell
    process 1 replaced its program and returned every page of the old one
    > missing
    process 1: system call 4 failed: file not found
    missing: file not found
    > faults
    process 1 replaced its program and returned every page of the old one
    process 1: system call 4 failed: file not found
    touched its stack below the first page
    touched the lowest page of its stack
    process 1 killed: store page fault at 0x7ffeefff, sepc 0x400004b0: bad address
    no process left, starting shell
    process 1 replaced its program and returned every page of the old one
    > fork
    process 1 replaced its program and returned every page of the old one
    process 1 forked process 0
    child wrote 2 and reads 2
    process 0 killed: store page fault at 0x40000120, sepc 0x40000244: bad address
    process 0 returned every page it took but the ones still shared
    parent still reads 1
    process 1 exited with status 0
    no process left, starting shell
    process 1 replaced its program and returned every page of the old one
    > exit
    process 1 exited with status 0
    no process left

The page and heap addresses, and the root tables in satp, depend on the size of the kernel image. The kernel runs in the upper half of the address space, which is why its addresses start with 0xffffffc: it reaches every physical address, of RAM or of a device, at that address plus 0xffffffc000000000, and the lower half is left to the processes. The addresses the device tree gives (its own, RAM, the devices) and the root tables in satp are physical ones. QEMU runs with a small disk image, which the build writes, attached as a VirtIO block device: the kernel finds it in the device tree and reads it sector by sector through the device's queue and its interrupt. The image holds a small read-only filesystem with eight files: a text, six programs and a copy of the first program cut short. The kernel mounts it, lists the files, reads the text by name, reports a name that is not there, and refuses to read a sector past the end of the disk. The programs are separate executables (the user crate), built with the kernel and written to the disk as ELF files: the kernel image holds none of them. After that come two processes, each in its own address space, the first of which hart 0 takes: with one hart they then take turns on it. They run the first program, which the kernel loads from the disk and checks before it maps anything. They ask the kernel for services through system calls. Each one writes its text, then yields the processor to the other, twice. Then each tries to write from memory it does not own (a range running past its stack, the kernel image, an address outside the valid range that would otherwise reach its own stack) and to make a system call that does not exist, asks the kernel to replace its program with a file that does not exist, with a name longer than any file's, with the text, with the program cut short, and with a name it cannot read, and asks it to read the console into memory it may not write (its own code, a range that runs past its stack): the kernel refuses all eleven and says so, and the process checks that it got the errors. Then it asks for the second program, and the kernel loads that file into a new address space, switches the process to it and frees the old one: the line the second program prints comes from code that was only ever on the disk. When a process other than the last exits, the kernel frees its pages and page tables, checks that it gave up as many pages as the process had counted, and says whether they all went back to the allocator or some still have another owner. When the last process exits, the kernel runs another program in its place, a shell. What is typed reaches the kernel through the UART's interrupt and waits in a buffer until a process reads it with a system call; the shell echoes it, handles Backspace, and at Enter asks the kernel to replace it with the program of that name, or says why it cannot. When that program exits the kernel runs the shell again. A process does not get all its memory at once: the kernel maps the pages its file fills and one page of stack, and allocates the rest of its stack and of its zeroed data page by page, when the program first touches them and the processor raises a page fault. A page fault at an address that is not the program's, or for an access the program may not make there, ends the process instead, with a line that says where, and the kernel goes on: the faults program shows both, growing its stack down to its last page, then writing one byte lower. A process can also create another with the fork system call: the child runs the same program from the same point, and the two share every page they have, the writable ones until one of them writes to it, at which point the kernel gives the writer its own copy. The kernel counts the owners of each page, and a page goes back to the allocator when its last owner gives it up. The fork program shows it: the child changes a value and reads its change, then writes to its own code and is ended, while the parent, which waited, still reads the old value. The shell's exit command ends it, and the kernel then powers QEMU off. Without a disk, or with a disk that holds no filesystem, the kernel has no program to run: it says so and powers off.

QEMU gives the machine one hart unless it is asked for more. To boot with four:

    cargo run -- -smp 4

Every hart starts in the same code at the same time, since no firmware holds any back. Hart 0 boots the kernel while the others wait in machine mode, then releases them one by one once its address space is on: each gets a kernel stack and a trap stack of its own, enters supervisor mode and prints a line after "kernel address space on":

    hart 1 running in S-mode
    hart 2 running in S-mode
    hart 3 running in S-mode

From then on every hart is the same: it runs a process when one is ready, and sleeps when none is. A hart that creates a process with fork wakes a sleeping hart with an interrupt, and that hart takes a process at once. The interrupt comes from a device QEMU only has when asked, which is why the kernel runs on the machine virt,aclint=on; without it a sleeping hart finds the process when its timer wakes it, a second later at most. A process may run on one hart, then on another. No hart is woken for the two processes of the boot, which are gone long before the other harts' first tick, and the shell is one process, so it takes a program that forks to see a second hart at work. At the shell's prompt:

    > harts
    process 1 replaced its program and returned every page of the old one
    process 1 forked process 0
    two processes until a key is pressed
    hart 1 runs process 0

The line of the hart comes at once, before or after the program's own, with whichever process was ready when the hart looked: the child, or the parent when the parent's hart had moved on to the child. Press a key to end the program. Each hart has its own timer and its own context in the interrupt controller. The kernel's locks wait for one another across harts, the console has one so that two harts' lines do not mix, and the disk serves one hart at a time. When the kernel panics on one hart, the others stop at the next lock they take.

To stop QEMU without the shell, press Ctrl-A, then X. QEMU uses a whole processor core while the shell waits at its prompt: a process cannot sleep yet, so the shell keeps asking for input.

The parts of the kernel that need no hardware (the device tree and ELF parsers, the page tables, the filesystem's reader) have unit tests that run on the machine that builds, without QEMU. The target must be named, since the default one is the kernel's:

    cargo test --workspace --target host-tuple

The kernel can also measure what its own operations cost (a page allocation, a heap allocation, a fork, a disk read, a system call from a program and back), in instructions, which QEMU counts exactly. A script boots a kernel built for that and compares the counts with the committed ones, for the debug build or the release one:

    python3 tests/benchmark.py
    python3 tests/benchmark.py --release

It fails when a count differs, and when an operation costs more than about twice as much at twice the size. After a change that is meant to move a count, the same commands with --update rewrite the committed counts.

Another script fails when the kernel image, or the number of instructions the boot runs before the shell starts, is above a limit written in the script:

    python3 tests/budget.py
    python3 tests/budget.py --release

After a change that is meant to make either one larger, raise the limit in tests/budget.py by hand.

To debug the boot sequence, start QEMU paused and listening for GDB on port 1234:

    cargo qemu-gdb

In another terminal, connect to QEMU and break at the kernel entry point:

    riscv64-elf-gdb target/riscv64gc-unknown-none-elf/debug/mret -ex 'target remote :1234'
    (gdb) info registers priv
    (gdb) break mret::kmain
    (gdb) continue
    (gdb) info registers priv

The privilege register starts at 3 (machine mode) and changes to 1 (supervisor mode) when the kernel starts. The kernel is linked in the upper half and loaded at 0x80000000, so a breakpoint on a symbol works from supervisor mode on; to stop in _start, which runs in machine mode where the kernel is loaded, use "break *0x80000000". GDB's "info threads" lists one thread per hart. Run "cargo qemu-gdb -smp 4" to watch harts 1 through 3 wait in _start until hart 0 releases them, then reach mret::hart::hart_main.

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
