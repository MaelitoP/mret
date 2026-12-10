# References

Each chapter ends with the sources for its topic. This page collects the ones I returned to most.

## Specifications

| Document | Used for |
|---|---|
| [RISC-V Privileged Architecture](https://docs.riscv.org/reference/isa/priv/priv-intro.html) | Privilege modes, CSRs, traps, Sv39, PMP, Sstc |
| [RISC-V Unprivileged Architecture](https://docs.riscv.org/reference/isa/unpriv/intro.html) | Instructions, `fence` and `fence.i`, counters |
| [RISC-V PLIC specification](https://github.com/riscv/riscv-plic-spec) | External interrupts |
| [RISC-V ACLINT specification](https://github.com/riscv/riscv-aclint) | Software interrupts between harts |
| [RISC-V ELF psABI](https://github.com/riscv-non-isa/riscv-elf-psabi-doc) | Calling convention and register names |
| [Devicetree Specification](https://www.devicetree.org/specifications/) | The flattened device tree format |
| [VirtIO 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html) | The MMIO transport, virtqueues, the block device |
| [System V ABI](https://refspecs.linuxfoundation.org/elf/gabi4+/contents.html) | The ELF format |

## Courses and books

| Source | Notes |
|---|---|
| [The Adventures of OS](https://osblog.stephenmarz.com/) by Stephen Marz | The course mret started from: a RISC-V kernel in Rust, chapter by chapter |
| [xv6: a simple, Unix-like teaching operating system](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) | A complete small kernel for the same machine, in C, with a book that explains every part |
| [Operating Systems: Three Easy Pieces](https://pages.cs.wisc.edu/~remzi/OSTEP/) | The concepts, independent of any one kernel |
| [Writing an OS in Rust](https://os.phil-opp.com/) by Philipp Oppermann | The x86-64 counterpart, strong on Rust-specific technique |
| [Rust Atomics and Locks](https://marabos.nl/atomics/) by Mara Bos | Memory ordering and how to build a lock |

## Code

| Project | Notes |
|---|---|
| [xv6-riscv](https://github.com/mit-pdos/xv6-riscv) | The closest kernel to compare against, file by file |
| [OpenSBI](https://github.com/riscv-software-src/opensbi) | The firmware mret does without |
| [QEMU `hw/riscv/virt.c`](https://github.com/qemu/qemu/blob/master/hw/riscv/virt.c) | The definitive description of the machine |
| [Linux `arch/riscv`](https://github.com/torvalds/linux/tree/master/arch/riscv) | How a production kernel handles each of the same problems |

## Tools

| Tool | Notes |
|---|---|
| [QEMU `virt` machine](https://www.qemu.org/docs/master/system/riscv/virt.html) | Machine options, including `aclint` and `dumpdtb` |
| [QEMU GDB stub](https://www.qemu.org/docs/master/system/gdb.html) | `cargo qemu-gdb` starts QEMU waiting for a debugger on port 1234 |
| [mdBook](https://rust-lang.github.io/mdBook/) | Builds this site |
