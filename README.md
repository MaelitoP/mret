# mret

A small RISC-V operating system written in Rust, from the first instruction up: no firmware, no bootloader crate, no dependencies.

It runs on QEMU's `virt` machine (RV64GC) and uses stable Rust only. The name comes from `mret`, the instruction that drops the CPU from machine mode into the kernel.

See [ARCHITECTURE.md](ARCHITECTURE.md) for how it works.

## Prerequisites

[rustup](https://rustup.rs), then:

```sh
brew install qemu riscv64-elf-gdb
```

`rust-toolchain.toml` pins the Rust version and installs the `riscv64gc-unknown-none-elf` target on first build.

## Run

```sh
cargo run
```

```
mret: kernel running in S-mode on hart 0
device tree at 0x87e00000
```

Quit QEMU with `Ctrl-A` then `X`.

## Debug

Terminal 1 starts QEMU paused, waiting for a debugger on port 1234:

```sh
cargo qemu-gdb
```

Terminal 2:

```sh
riscv64-elf-gdb target/riscv64gc-unknown-none-elf/debug/mret -ex 'target remote :1234'
(gdb) info registers priv      # 3 = Machine
(gdb) break mret::kmain
(gdb) continue
(gdb) info registers priv      # 1 = Supervisor
```

`info threads` lists one thread per hart. Try `cargo qemu-gdb -smp 4` to watch harts 1–3 park in `_start`.

## Inspect the binary

```sh
LLVM=$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin
$LLVM/llvm-objdump -d target/riscv64gc-unknown-none-elf/debug/mret | less
$LLVM/llvm-objdump -h target/riscv64gc-unknown-none-elf/debug/mret
```

## References

- [The Adventures of OS](https://osblog.stephenmarz.com/), Stephen Marz: the course this follows
- [xv6-riscv](https://github.com/mit-pdos/xv6-riscv) and its [book](https://pdos.csail.mit.edu/6.1810/): a maintained reference for the same machine
- [RISC-V ISA specifications](https://riscv.org/specifications/ratified/), especially the Privileged Architecture volume
