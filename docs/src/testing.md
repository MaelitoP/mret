# Testing

A kernel is awkward to test. Most of it only runs on bare hardware, a bug often shows up as silence, and timing changes from one run to the next.

mret has four kinds of checks, and CI runs all of them on every push.

| Check | What it catches | Runs on |
|---|---|---|
| Host unit tests | Wrong logic in parsers, page tables, and the allocator | The build machine |
| Boot test | Anything that changes what the kernel prints | QEMU |
| Benchmarks | A change in the cost of a kernel operation | QEMU |
| Size budgets | A kernel image or a boot that grew past a limit | The build and QEMU |

## Host unit tests

The parts of the kernel that need no hardware live in their own crates: `device_tree`, `elf`, `memory`, and `mretfs`. They’re `no_std` and build for the kernel’s target, but they also build for the host, where `cargo test` can run them.

```sh
cargo test --workspace --target host-tuple
```

| Crate | What the tests feed it |
|---|---|
| `device_tree` | Hand-built blobs, including truncated and malformed ones |
| `elf` | Files no linker writes, one per check the parser makes |
| `memory` | An allocator over host memory, and page tables built in it |
| `mretfs` | In-memory disks with bad superblocks, tables, and entries |

Splitting the crates this way put a constraint on the design. Code that touches a register or a global stays in the kernel. The page table code, for example, keeps its three hardware operations in one small private module, with stand-ins on the host.

The offset between physical and virtual addresses is 0 on the host. A test there checks the table walk and says nothing about the split between the two halves of the address space.

## Boot test

`tests/boot.py` boots the kernel in QEMU, types commands at the shell, and compares the whole console output with a file of 104 expected lines.

The kernel’s demos exist for this test. Each line the kernel prints at boot records a check: a freed page was reused, a file was read, a bad system call was refused, a process returned every page it took.

Two things make the output repeatable.

| Problem | Fix |
|---|---|
| Timer interrupts land at different points depending on host speed | QEMU runs with `-icount`, which ties guest time to the number of instructions executed |
| Addresses differ between debug and release builds | The script masks hexadecimal numbers before comparing |

The script runs the boot in several configurations.

| Variant | What must happen |
|---|---|
| Default, debug and release | The full expected output |
| `--no-disk` | The kernel says there’s no block device and powers off |
| `--no-filesystem` | The kernel says the disk has a bad magic and powers off |
| `--harts 4` | Each hart reports in order, and a second hart takes a process |
| `--harts 9` | The ninth hart stays parked and the kernel says so |
| `--harts 4 --no-aclint` | The harts start through the CLINT, with no wake-up device |
| `--fault kernel-stack-overflow` | The kernel panics with a fault in its stack’s guard page |

The last one builds the kernel with a feature that recurses forever. It proves the guard page is in place and that the fault is reported from the trap stack.

To end a run, the kernel writes to QEMU’s test device, which powers the machine off with an exit code. The script checks the code along with the output.

## Benchmarks

Timing a kernel under an emulator on a shared CI machine gives noise. Counting instructions doesn’t. Under `-icount`, the same kernel executes the same instructions every run, so the count is exact.

A kernel built with the `benchmark` feature measures its own operations by reading the `instret` counter around them (`src/benchmark.rs`):

```rust
fn count_instructions<T>(operation: impl FnOnce() -> T) -> (usize, T) {
    let before = instret();
    let result = operation();
    (instret() - before, result)
}
```

It prints one line per operation and size:

```text
benchmark page_alloc 256 524361
benchmark page_alloc 512 1048649
benchmark heap_alloc 256 248657
benchmark address_space_fork 256 410598
benchmark block_read_sector 1 9436
benchmark system_call_yield 1 3714
```

`tests/benchmark.py` makes two comparisons.

| Comparison | Catches |
|---|---|
| Each count against a committed baseline, exactly | Any change to a measured path, even one instruction |
| The count at 2N against the count at N, which must be at most 2.1 times larger | An operation whose cost per item grows with the size |

The first makes a performance change visible in review: the commit has to update the baseline file. The second catches an accidental change of complexity, such as an allocation that scans a list.

The last line is measured from user mode. A program on the benchmark disk reads `instret`, calls `yield`, and reads it again. The 3,714 instructions are a full round trip through the trap entry, the handler, the scheduler, and back.

## Size budgets

`tests/budget.py` fails when the kernel image or the boot’s instruction count goes above a limit written in the script.

| Build | Image limit | Boot limit |
|---|---:|---:|
| Debug | 205,000 bytes | 90,500,000 instructions |
| Release | 95,000 bytes | 11,460,000 instructions |

These are ceilings, where the benchmarks are baselines. A commit that needs more room raises the limit by hand and says so in its message.

## CI

One GitHub Actions job runs everything in order: formatting, Clippy with warnings denied for both targets, the host tests, both builds, then the boot, benchmark, and budget tests in each configuration.

Clippy runs twice because the workspace builds for two targets. The first pass lints the kernel and user programs for RISC-V. The second lints the test code for the host.

## Trade-offs

- **Output comparison.** The boot test is cheap to write and catches a lot, but a failure is a diff of console lines. It says something changed and leaves you to find out what. It also makes the kernel’s boot noisy.
- **Exact instruction counts.** Any change to a measured path fails the benchmark test until its baseline is regenerated, including changes that have nothing to do with performance. The baselines also depend on the compiler version, which is pinned for that reason.
- **Instructions aren’t time.** The count ignores caches, branch prediction, and the cost of a device access. It tracks how much work the kernel does, which is the part a code change controls.
- **Emulator-specific.** QEMU 10.2 counts `ecall` and `wfi` differently from earlier versions. The benchmark script accepts either the baseline or the known overcount for those operations.
- **No tests of concurrency.** The boot test with several harts checks that they start and share work. It can’t provoke a race. The lock order is kept by convention and review.

## References

- QEMU documents instruction counting and what it makes deterministic. [QEMU TCG instruction counting](https://www.qemu.org/docs/master/devel/tcg-icount.html)
- The unprivileged specification defines the `instret` counter and `rdinstret`. [Zicntr and Zihpm extensions](https://docs.riscv.org/reference/isa/unpriv/counters.html)
- Cargo’s `host-tuple` target name is what lets one workspace test on the host while building for RISC-V by default. [Cargo: `--target`](https://doc.rust-lang.org/cargo/commands/cargo-test.html#compilation-options)
- Philipp Oppermann describes a different approach: custom test frameworks that run inside the kernel. [Writing an OS in Rust: Testing](https://os.phil-opp.com/testing/)
