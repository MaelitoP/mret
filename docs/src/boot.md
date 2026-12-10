# Boot from reset to S-mode

When QEMU hands off to `_start`, every hart (hardware thread) is in machine mode at the same address. No stack pointer has been set, and `.bss` still needs to be zeroed before Rust code can use its zero-initialized statics.

On a typical RISC-V system, firmware such as OpenSBI handles the machine-mode setup and hands control to the kernel in supervisor mode. mret runs QEMU with `-bios none`, so `_start` handles the setup itself.

## Privilege modes

| Mode | Level | What runs there in mret |
|---|---:|---|
| M (machine) | 3 | `_start` |
| S (supervisor) | 1 | The kernel |
| U (user) | 0 | User processes |

`mret` normally returns from a trap taken in machine mode. At boot, `_start` sets up the return state itself. It writes the kernel entry point to `mepc` and sets `mstatus.MPP` to supervisor mode. When `mret` runs, it jumps to `mepc`, switches to the mode in `MPP`, and copies `MPIE` into `MIE`.

From `src/boot.rs`:

```rust
"csrw mepc, t0",          // t0 = the address of kmain
"li t0, {mpp_mask}",
"csrc mstatus, t0",
"li t0, {mpp_s}",         // MPP = 01, supervisor
"csrs mstatus, t0",
// ...
"mret",
```

## Entry point

QEMU’s reset code runs at `0x1000`. It passes the hart ID in `a0` and the device tree address in `a1`, then jumps to `0x8000_0000`. The linker script puts `.text.boot` first in `.text`, so that jump lands at `_start`.

```mermaid
flowchart TD
    reset["QEMU reset code"] --> start["_start in M-mode"]
    start --> hart{"Hart ID"}
    hart -->|"0"| zero["Zero .bss"]
    hart -->|"1 to 7"| wait["Wait for MSIP"]
    hart -->|"8 or more"| park["Clear mie and park"]
    zero --> setup["Set up the hart and execute mret"]
    wait --> setup
    setup --> main["kmain in S-mode on hart 0"]
    setup --> secondary["hart_main in S-mode on harts 1 to 7"]
```

`_start` is a naked function. Rust emits no function prologue, so the assembly can run before `sp` is set. The `naked_asm!` arguments let the boot code use constants and symbols from Rust directly.

```rust
#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.boot")]
unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        "csrr tp, mhartid",
        "li t0, {max_harts}",
        "bgeu tp, t0, 6f",
        "bnez tp, 3f",
        // ...
        max_harts = const hart::MAX_HARTS,
        kmain = sym crate::kmain,
    )
}
```

The kernel keeps the hart ID in `tp`, so it can tell which hart it’s running on.

## Setting up supervisor mode

Before entering S-mode, `_start` opens access to physical memory and the timer, delegates traps, and clears machine interrupt enables.

| Register | What `_start` sets | Why |
|---|---|---|
| `pmpaddr0`, `pmpcfg0` | One PMP entry allowing S-mode and U-mode to read, write, and execute across physical memory | The first S-mode instruction fetch would otherwise fault. |
| `medeleg` | All supported exception delegation bits | The kernel handles page faults and system calls in S-mode. |
| `mideleg` | Supervisor software, timer, and external interrupt delegation bits | The corresponding interrupts go to the S-mode handler. |
| `mcounteren`, `menvcfg` | `TM` and `STCE` | S-mode can read the time counter and program its timer through `stimecmp`. |
| `mie` | Zero before entering S-mode | An enabled machine interrupt can trap from S-mode regardless of the value of `mstatus.MIE`. |

```rust
"li t0, {medeleg_all}",
"csrw medeleg, t0",
"li t0, {mideleg}",
"csrw mideleg, t0",
"li t0, {mcounteren_open}",
"csrw mcounteren, t0",
"li t0, {menvcfg_stce}",
"csrs menvcfg, t0",
"li t0, {pmpaddr_all}",
"csrw pmpaddr0, t0",
"li t0, {pmpcfg_tor_rwx}",
"csrw pmpcfg0, t0",
```

Once a hart leaves M-mode, the kernel has no machine-mode trap handler to fall back on. Its exception and interrupt handlers live in S-mode.

## Load address and link address

QEMU loads the kernel at `0x8000_0000`, the start of RAM. The linker places it at `0xffff_ffc0_8000_0000` in the upper half of the Sv39 address space. The lower half is available for user processes.

| Code | Address | How it gets there |
|---|---|---|
| `_start` | `0x8000_0000` | QEMU jumps to the physical load address. |
| `kmain` | `0xffff_ffc0_8000_0000` | `mret` jumps to the virtual address through the boot page table. |

Address translation is off while `_start` runs in M-mode. It uses `lla` to find symbols relative to the current instruction. Since the code is running at its load address, those lookups yield physical addresses. `_start` adds `0xffff_ffc0_0000_0000` to the entry point and stack pointer before handing them to S-mode.

```rust
"lla t0, {kmain}",
// ...
"li t2, {physical_memory_offset}",
"add t0, t0, t2",
"csrw mepc, t0",
```

`_start` writes the boot page table to `satp` before executing `mret`. Translation takes effect on the first S-mode instruction fetch, so the transition needs no temporary identity mapping.

The boot table is a static in `.rodata` (`memory/src/paging.rs`).

```rust
pub static BOOT_ROOT: BootRoot = {
    let mut entries = [Entry(0); ENTRIES_PER_TABLE];
    let mut index = UPPER_HALF_ROOT_INDEX;
    while index < ENTRIES_PER_TABLE {
        let paddr = (index - UPPER_HALF_ROOT_INDEX) << ROOT_ENTRY_SHIFT;
        entries[index] = Entry(
            paddr >> PAGE_SHIFT << PTE_PPN_SHIFT
                | PTE_READ | PTE_WRITE | PTE_EXECUTE
                | PTE_ACCESSED | PTE_DIRTY | PTE_VALID,
        );
        index += 1;
    }
    BootRoot(entries)
};
```

The table takes 4 KiB. Each of its 256 upper entries maps a 1 GiB physical range at the fixed offset with read, write, and execute permissions. The lower entries are empty. Each 1 GiB mapping fits in a root entry, so the compiler can build the table from physical page numbers alone.

Kernel text is writable under this mapping. Once the page allocator is ready, `kmain` switches to the kernel’s own page tables, which keep the same virtual addresses and set permissions by section.

## A stack per hart

The linker script reserves eight stacks of 84 KiB each. Hart `n` starts at the top of its slot, `_stacks_start + (n + 1) * stack_size`, then adds the virtual address offset.

```rust
"lla sp, _stacks_start",
"addi t0, tp, 1",
"li t1, {hart_stacks_size}",
"5:",
"add sp, sp, t1",
"addi t0, t0, -1",
"bnez t0, 5b",
"add sp, sp, t2",
```

The debug build accepted `mul` here, but the release build rejected it with a diagnostic about `Zmmul`. The loop takes at most eight additions, so I kept it.

## Starting the other harts

Hart 0 clears `.bss` and boots the kernel. Harts 1 through 7 wait in assembly using only registers. At that point they need no stack or shared state.

Each waiting hart enables its machine software interrupt and executes `wfi`.

```rust
"3:",
"li t0, {mie_msie}",
"csrw mie, t0",
"wfi",
"csrr t0, mip",
"andi t0, t0, {mip_msip}",
"beqz t0, 3b",
"lla t0, {hart_main}",
```

A locally enabled interrupt can wake `wfi` even when interrupts are globally disabled. Execution resumes after `wfi` without entering a handler. The loop checks `mip.MSIP` because `wfi` can also return while the interrupt is still clear.

Once the kernel address space is ready, hart 0 writes to each secondary hart’s `msip` register. It waits for the hart to report itself online, clears the interrupt, then moves on to the next hart (`src/hart.rs`).

```rust
for hart in 1..count.min(MAX_HARTS) {
    let msip = ptr::with_exposed_provenance_mut::<u32>(mswi + MSIP_SIZE * hart);
    unsafe { msip.write_volatile(1) };
    while ONLINE_HARTS.load(Ordering::Acquire) != hart + 1 {
        hint::spin_loop();
    }
    unsafe { msip.write_volatile(0) };
}
```

Harts with IDs of 8 or higher have no reserved stack. They clear `mie` and stay parked in M-mode.

## Trade-offs

- **Firmware.** Putting boot in the kernel lets me follow the whole sequence in one repo. It also ties mret to QEMU’s `virt` machine. With OpenSBI, the kernel could use SBI calls for timers, inter-hart interrupts, and shutdown. mret uses Sstc, ACLINT SSWI, and QEMU’s test device directly.
- **Paging.** `kmain` starts at its final virtual address. The cost is a short period where the boot table maps memory with broad permissions. xv6 links its kernel at `0x8000_0000` and identity-maps it. Linux starts with paging off and switches through a trampoline table.
- **Stacks.** Reserving stacks in the image makes them available before the allocator. It costs 672 KiB regardless of how many harts boot and sets the limit at eight. Allocating secondary stacks at runtime would still require an early stack for hart 0.
- **Assembly.** `naked_asm!` lets `_start` share the hart limit, stack size, and address offset with the Rust code.

## References

- The RISC-V privileged specification covers `mret`, trap delegation, physical memory protection, and timer access. [Machine-level ISA](https://docs.riscv.org/reference/isa/priv/machine.html) · [RISC-V ISA manual releases](https://github.com/riscv/riscv-isa-manual/releases)
- I started with Stephen Marz’s boot walkthrough, which uses a `.S` file and spends more time in machine mode. [The Adventures of OS, chapter 1](https://osblog.stephenmarz.com/ch1.html)
- xv6’s machine-mode setup fits in a short C function. [xv6 `kernel/start.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/start.c)
- OpenSBI provides the firmware services that mret handles directly. [OpenSBI](https://github.com/riscv-software-src/opensbi)
- QEMU documents the `virt` machine and its `aclint` option. [QEMU `virt` documentation](https://www.qemu.org/docs/master/system/riscv/virt.html)
