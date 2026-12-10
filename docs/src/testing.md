# Testing

I run the tests on the host where I can and boot QEMU for the rest. CI runs all four checks on every push.

| Check | What it covers | Where it runs |
|---|---|---|
| Unit tests | Parsers, page tables, and the page allocator | Host |
| Boot test | Console output and exit status | QEMU |
| Benchmarks | Instruction counts for individual operations | QEMU |
| Size budgets | Kernel image size and boot instruction count | Build and QEMU |

## Host unit tests

`device_tree`, `elf`, `memory`, and `mretfs` are `no_std` crates that also build for the host. Pass `host-tuple` explicitly because the workspace defaults to the kernel’s RISC-V target.

```sh
cargo test --workspace --target host-tuple
```

| Crate | Test inputs |
|---|---|
| `device_tree` | Hand-built blobs, including truncated and malformed ones |
| `elf` | Hand-built ELF files that exercise individual parser checks |
| `memory` | An allocator backed by a host buffer, with page tables built in it |
| `mretfs` | In-memory disks with invalid superblocks, tables, and entries |

Keeping these crates testable on the host shapes where the hardware code lives. Most register access and global state stay in the kernel. The page table code puts its three hardware operations in a private module and substitutes host implementations for tests.

The host uses a physical-to-virtual offset of zero. Those tests cover the table walk. The upper-half mapping gets exercised under QEMU.

## Boot test

`tests/boot.py` boots QEMU, sends commands to the shell, and compares the console output against 104 expected lines. The boot demos leave a record of what ran, such as a freed page being reused, a bad system call returning an error, or a process releasing its pages.

QEMU’s `-icount` ties guest time to the number of instructions executed, which makes timer behavior less dependent on host speed. The script masks hexadecimal values before comparing the output because addresses can differ between debug and release builds.

| Configuration | What the test expects |
|---|---|
| Default, debug and release | The full expected output |
| `--no-disk` | The kernel reports that there’s no block device and shuts down |
| `--no-filesystem` | The kernel reports bad filesystem magic and shuts down |
| `--harts 4` | Harts report in order and a second hart runs a process |
| `--harts 9` | The kernel reports that the ninth hart stays parked |
| `--harts 4 --no-aclint` | Secondary harts start through the CLINT, with no SSWI device |
| `--fault kernel-stack-overflow` | The kernel reports a fault in the stack guard page |

The stack overflow variant enables a feature that recurses until the kernel stack hits its guard page. The expected panic checks that the guard page is unmapped and that the handler can report the fault from the trap stack.

The kernel ends the run by writing to QEMU’s test device. The script checks QEMU’s exit code as well as the console output.

## Benchmarks

Wall-clock timings vary across CI runs, so the benchmarks count retired guest instructions. With the `benchmark` feature enabled, the kernel reads `instret` before and after each operation (`src/benchmark.rs`).

```rust
fn count_instructions<T>(operation: impl FnOnce() -> T) -> (usize, T) {
    let before = instret();
    let result = operation();
    (instret() - before, result)
}
```

The output includes the operation, input size, and instruction count.

```text
benchmark page_alloc 256 524361
benchmark page_alloc 512 1048649
benchmark heap_alloc 256 248657
benchmark address_space_fork 256 410598
benchmark block_read_sector 1 9436
benchmark system_call_yield 1 3714
```

`tests/benchmark.py` compares each count against a committed baseline. If a patch changes a measured path, the baseline diff shows the change in review. For operations measured at two sizes, the script also checks that doubling the input costs at most 2.1 times as many instructions. That can catch a scan accidentally added to a path that runs once per item.

The `yield` benchmark reads `instret` from user mode. Its 3,714 instructions include the whole round trip through trap entry, the system call handler, the scheduler, and the return to user mode.

## Size budgets

`tests/budget.py` checks the kernel image size and the number of instructions retired during boot.

| Build | Image limit | Boot limit |
|---|---:|---:|
| Debug | 205,000 bytes | 90,500,000 instructions |
| Release | 95,000 bytes | 11,460,000 instructions |

Both checks allow any value up to the limit. If a change needs more room, I raise the limit in the script and explain it in the commit message.

## CI

One GitHub Actions job checks formatting, runs Clippy with warnings denied, runs the host unit tests, and builds the debug and release kernels. It then runs the boot, benchmark, and budget scripts for both builds.

Clippy runs once for RISC-V to cover the kernel and user programs, and again for the host to cover the unit tests.

## Trade-offs

- **Console snapshots.** The boot test exercises several kernel paths in one run. A failure gives you a diff of console lines, so you still have to trace the change back to the code. The checks also make boot noisy.
- **Exact counts.** Even a harmless change to a measured path can require updating the baseline. Compiler changes can do the same, which is one reason the toolchain is pinned.
- **Instruction counts.** The counts track how many instructions the guest retires. Device latency, cache misses, and branch prediction can all change runtime without changing the count.
- **QEMU versions.** QEMU 10.2 counts `ecall` and `wfi` differently from earlier versions. For the affected operations, the benchmark script accepts the baseline or the known higher count.
- **Concurrency coverage.** The multi-hart boot test checks startup and work sharing. It leaves race detection to review, including whether every new call path follows the lock order.

## References

- QEMU describes how `-icount` relates guest time to instruction execution. [QEMU TCG instruction counting](https://www.qemu.org/docs/master/devel/tcg-icount.html)
- The RISC-V specification defines `instret` and `rdinstret`. [Zicntr and Zihpm extensions](https://docs.riscv.org/reference/isa/unpriv/counters.html)
- Cargo documents `host-tuple` as a target for commands such as `cargo test`. [Cargo `--target`](https://doc.rust-lang.org/cargo/commands/cargo-test.html#compilation-options)
- Philipp Oppermann shows how to run tests inside a Rust kernel with a custom test framework. [Writing an OS in Rust: Testing](https://os.phil-opp.com/testing/)
