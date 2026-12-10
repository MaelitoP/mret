# Memory map

QEMU’s `virt` machine maps devices at low physical addresses and starts RAM at `0x8000_0000`. The kernel image comes first in RAM, followed by the per-hart stacks and the pages managed by the page allocator.

The kernel reads the device addresses and RAM range from the device tree. The tables below show the layout with 128 MiB of RAM.

## Physical addresses

| Address | Size | What’s there |
|---|---:|---|
| `0x0000_1000` | | QEMU’s reset code in ROM |
| `0x0010_0000` | 4 KiB | Test device used to shut down QEMU |
| `0x0200_0000` | 16 KiB | ACLINT MSWI, with one `msip` register per hart |
| `0x02f0_0000` | 16 KiB | ACLINT SSWI, with one `setssip` register per hart |
| `0x0c00_0000` | 6 MiB | PLIC interrupt controller |
| `0x1000_0000` | 256 B | NS16550A UART |
| `0x1000_1000` | 8 × 4 KiB | VirtIO MMIO slots, with the disk in the last slot |
| `0x8000_0000` | | Start of RAM and the kernel image |
| `0x87e0_0000` | | Device tree blob, 2 MiB below the end of RAM |
| `0x8800_0000` | | End of RAM (exclusive) |

The kernel’s direct map adds `0xffff_ffc0_0000_0000` to a physical address. RAM therefore starts at `0xffff_ffc0_8000_0000` in the kernel’s virtual address space.

## RAM

| Start | Contents | Notes |
|---|---|---|
| `0x8000_0000` | `.text` | `_start` comes first |
| `_rodata_start` | `.rodata` | Page-aligned |
| `_data_start` | `.data`, then `.bss` | Page-aligned |
| `_stacks_start` | Stacks for eight harts | 84 KiB per hart, 672 KiB total |
| `_free_ram_start` | Pages managed by the allocator | The device tree’s range is reserved |
| `0x87e0_0000` | Device tree blob | Read in place and kept for the life of the kernel |

The linker symbols `_text_start`, `_rodata_start`, and `_data_start` mark where the page permissions change. The kernel maps `.text` as readable and executable, `.rodata` as read-only, and writable data and stacks as readable and writable. It leaves the stack guard pages unmapped.

## Stacks

Each hart gets 84 KiB. From low to high addresses, the layout is:

| Part | Size | Use |
|---|---:|---|
| Trap stack | 16 KiB | Traps taken while the kernel is running |
| Guard page | 4 KiB | Unmapped in the kernel’s address space |
| Kernel stack | 64 KiB | `kmain`, `hart_main`, and traps taken from user mode |

The kernel stack grows down toward the guard page. A write to that page raises a store page fault. The handler runs on the separate trap stack and panics with a message that identifies the guard page.

The linker script reserves the space. `src/hart.rs` defines how to split it, and `kmain` checks that the two agree.

```rust
pub const MAX_HARTS: usize = 8;
const TRAP_STACK_SIZE: usize = 16 << 10;
const KERNEL_STACK_SIZE: usize = 64 << 10;
pub const HART_STACKS_SIZE: usize = TRAP_STACK_SIZE + PAGE_SIZE + KERNEL_STACK_SIZE;
```

## Linker script

`linker.ld` defines `RAM` for the physical load address and `DIRECT_MAP` for the virtual address where the kernel runs.

```ld
MEMORY
{
    RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 128M
    DIRECT_MAP (rwx) : ORIGIN = 0xffffffc080000000, LENGTH = 128M
}

SECTIONS
{
    .text : {
        _text_start = .;
        KEEP(*(.text.boot))
        *(.text .text.*)
    } > DIRECT_MAP AT> RAM
    /* ... */
}
```

`> DIRECT_MAP` sets the section’s virtual address and the addresses of its symbols. `AT> RAM` sets the physical load address QEMU uses when it loads the ELF image.

I put `.eh_frame` inside `.rodata` because the linker’s default placement gave it an upper-half load address. QEMU rejected the image with `Not enough memory to place DTB after kernel/initrd`.

The offset between `RAM` and `DIRECT_MAP` must match `PHYSICAL_MEMORY_OFFSET` in the `memory` crate. `src/boot.rs` exports the Rust constant as a symbol so the linker can check it.

```ld
ASSERT(ORIGIN(DIRECT_MAP) - ORIGIN(RAM) == _physical_memory_offset,
    "linker.ld and paging::PHYSICAL_MEMORY_OFFSET disagree")
```

The `128M` in `linker.ld` bounds the image at link time. At boot, `kmain` checks that the image fits in the RAM range reported by the device tree.

## Trade-offs

- **Stacks reserved at link time.** `_start` needs a stack before the allocator is ready. Reserving stacks in the image also gives the kernel known addresses for the guard pages. The page allocator hands out one page at a time and makes no guarantee that successive pages are adjacent. The reservation costs 672 KiB even on a one-hart boot.
- **One kernel stack per hart.** Trap handling uses the stack of the hart running the process. The hart finishes handling the trap before it runs another process. xv6 and Linux use per-process or per-thread kernel stacks, which let a task sleep in the middle of a system call and resume on the same stack later.

## References

- QEMU defines the `virt` physical memory map in a table. [QEMU `hw/riscv/virt.c`](https://github.com/qemu/qemu/blob/master/hw/riscv/virt.c)
- The GNU linker manual covers load addresses, `AT>`, and memory regions. [Output Section LMA](https://sourceware.org/binutils/docs/ld/Output-Section-LMA.html) · [MEMORY command](https://sourceware.org/binutils/docs/ld/MEMORY.html)
- Philipp Oppermann covers stack guard pages on x86-64. [Writing an OS in Rust: Double Faults](https://os.phil-opp.com/double-fault-exceptions/)
