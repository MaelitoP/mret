# mret

mret is a small operating system I wrote in Rust to learn how a kernel works, starting with the first instruction it executes. It runs on QEMU’s RISC-V `virt` machine (RV64GC).

It’s named after `mret`, the instruction the boot code uses to enter supervisor mode.

- **No firmware.** QEMU runs with `-bios none`, so mret handles the machine-mode setup itself.
- **No external crates.** The boot code, register access and allocator are all in this repo.
- **Stable Rust.**

## What it does

- Brings each hart into supervisor mode and runs the kernel in the upper half of the Sv39 address space.
- Uses the device tree to find RAM, the UART, the interrupt controller and the disk.
- Allocates physical pages, builds page tables and provides a heap for `Box` and `Vec`.
- Loads user programs from ELF files. It supports copy-on-write `fork`, `exec`, `exit` and lazy allocation for the stack and `.bss`. A round-robin scheduler runs processes across up to eight harts.
- Reads programs from a VirtIO block device through a small read-only filesystem. Once the demos finish, a shell lets you run those programs again.

## Running it

You’ll need rustup and QEMU. On macOS, install QEMU and run this from the repo:

```sh
brew install qemu
cargo run
```

On the first build, rustup uses `rust-toolchain.toml` to install the pinned compiler and the `riscv64gc-unknown-none-elf` target. After the demos, you’ll get a shell prompt:

```text
mret: kernel running in S-mode on hart 0
device tree at 0x87e00000: RAM 0x80000000..0x88000000 (128 MiB), timebase 10000000 Hz
...
no process left, starting shell
>
```

Type `second`, `fork`, `harts` or `faults` to run a program. Type `exit` to shut down. To boot with four harts, use `cargo run -- -smp 4`.

## Reading this book

The chapters follow the order the kernel needs things during boot. That’s roughly the order I built them in. *The path taken* covers the actual development order.

Each chapter starts with a problem and a diagram, then walks through the code in mret. It ends with what the implementation gives up, how a production kernel might handle it, and where to read more.

The source file is listed above each excerpt. I’ve trimmed the code and added a few comments where they help.
