mret is a small RISC-V operating system I wrote to learn how a kernel
works, from the first instruction to a shell. It runs on QEMU's virt
machine (RV64GC) and uses stable Rust. It boots without firmware and
has no crate dependencies.

The name comes from mret, the instruction the boot code uses to enter
supervisor mode.

The book walks through the code and explains the choices I made:
https://maelitop.github.io/mret/

Running

You'll need rustup and QEMU. On macOS, install QEMU with Homebrew:

    brew install qemu

On the first build, rustup reads rust-toolchain.toml and installs the
pinned toolchain and the riscv64gc-unknown-none-elf target. To boot:

    cargo run

The kernel runs a few demos, then opens a shell. Type second, fork,
harts or faults to run a program. Type exit to shut down, or press
Ctrl-A, then X, to quit QEMU directly.

QEMU starts with one hart by default. To boot with four:

    cargo run -- -smp 4

Testing

The unit tests that don't need RISC-V hardware run on the host. Pass
the host target explicitly because the project defaults to the kernel
target:

    cargo test --workspace --target host-tuple

These scripts boot the kernel in QEMU:

    python3 tests/boot.py
    python3 tests/benchmark.py
    python3 tests/budget.py

boot.py checks the console output. benchmark.py compares instruction
counts against the baselines in the repo. budget.py checks the kernel
image size and boot cost against their limits. All three take --release.

Debugging

Start QEMU paused, with its GDB server listening on port 1234:

    cargo qemu-gdb

Connect from another terminal:

    riscv64-elf-gdb target/riscv64gc-unknown-none-elf/debug/mret -ex 'target remote :1234'
    (gdb) info registers priv

The priv register starts at 3 (machine mode). It changes to 1
(supervisor mode) when mret hands control to the kernel.

Documentation

The book is in docs/. To read it locally:

    mdbook serve docs

I started this project with Stephen Marz's The Adventures of OS:
https://osblog.stephenmarz.com/
