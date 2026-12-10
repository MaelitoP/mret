# Memory map

QEMU’s `virt` machine puts its devices in the low part of the physical address space and RAM at `0x8000_0000`. The kernel image sits at the start of RAM, followed by the stacks, then the pages the allocator hands out.

The device addresses and the end of RAM come from the device tree. The values below are the ones QEMU gives with its default 128 MiB.

## Physical addresses

| Address | Size | What |
|---|---:|---|
| `0x0000_1000` | | QEMU’s reset code (ROM) |
| `0x0010_0000` | 4 KiB | Test device, used to power QEMU off |
| `0x0200_0000` | 16 KiB | ACLINT MSWI: one `msip` register per hart |
| `0x02f0_0000` | 16 KiB | ACLINT SSWI: one `setssip` register per hart |
| `0x0c00_0000` | 6 MiB | PLIC, the interrupt controller |
| `0x1000_0000` | 256 B | NS16550A UART |
| `0x1000_1000` | 8 × 4 KiB | VirtIO MMIO slots; the disk is in the last one |
| `0x8000_0000` | | Start of RAM and of the kernel image |
| `0x87e0_0000` | | Device tree blob, 2 MiB below the end of RAM |
| `0x8800_0000` | | End of RAM |

The kernel reaches each of these at the physical address plus `0xffff_ffc0_0000_0000`. For the kernel, RAM starts at `0xffff_ffc0_8000_0000`.

## RAM

| From | Contents | Notes |
|---|---|---|
| `0x8000_0000` | `.text` | `_start` comes first |
| `_rodata_start` | `.rodata` | Page-aligned |
| `_data_start` | `.data`, then `.bss` | Page-aligned |
| `_stacks_start` | Stacks for 8 harts | 84 KiB each, 672 KiB in total |
| `_free_ram_start` | Free pages | Managed by the page allocator |
| `0x87e0_0000` | Device tree blob | Inside free RAM, but never handed out |

The three symbols `_text_start`, `_rodata_start`, and `_data_start` mark the permission zones of the image. The kernel’s page tables map text as read and execute, `.rodata` as read-only, and the rest as read and write.

## Stacks

Each hart gets 84 KiB, split in three.

| Part | Size | Use |
|---|---:|---|
| Trap stack | 16 KiB | Traps taken while the kernel is running |
| Guard page | 4 KiB | Never mapped in the kernel’s address space |
| Kernel stack | 64 KiB | `kmain`, `hart_main`, and traps taken from user mode |

Stacks grow down. A kernel stack that overflows runs into the guard page and takes a store page fault. The handler for that fault runs on the trap stack, which is still intact, and panics with a message that names the guard page.

The linker script only knows the total. The split is in `src/hart.rs`, and `kmain` panics if the two disagree.

```rust
pub const MAX_HARTS: usize = 8;
const TRAP_STACK_SIZE: usize = 16 << 10;
const KERNEL_STACK_SIZE: usize = 64 << 10;
pub const HART_STACKS_SIZE: usize = TRAP_STACK_SIZE + PAGE_SIZE + KERNEL_STACK_SIZE;
```

## Linker script

`linker.ld` declares two regions. `RAM` is where QEMU loads the image, and `DIRECT_MAP` is where the code expects to run.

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

Every section is placed with `> DIRECT_MAP AT> RAM`. The first part sets the address the symbols get, and the second sets the load address in the ELF file, which is the one QEMU reads.

`.eh_frame` is listed inside `.rodata` for that reason. Left to the linker’s default placement, it got a load address in the upper half and QEMU refused the image with `Not enough memory to place DTB after kernel/initrd`.

The offset between the two regions appears twice: here and as `PHYSICAL_MEMORY_OFFSET` in the `memory` crate. `src/boot.rs` exports the constant as a symbol, and the script ends with an assertion, so a build where they differ doesn’t link.

```ld
ASSERT(ORIGIN(DIRECT_MAP) - ORIGIN(RAM) == _physical_memory_offset,
    "linker.ld and paging::PHYSICAL_MEMORY_OFFSET disagree")
```

The `LENGTH` of `RAM` only bounds the image at link time. The kernel learns where RAM ends from the device tree, and `kmain` panics if the image doesn’t fit in it.

## Trade-offs

- **Stacks in the image.** `_start` needs a stack before any allocator exists, and the guard pages need the stacks at known addresses when the kernel’s page tables are built. The page allocator hands out single pages with no guarantee that two are adjacent. The cost is 672 KiB reserved on a one-hart boot.
- **One kernel stack per hart.** A process has no kernel stack of its own. When it traps, the kernel runs on the stack of whichever hart the process is on, and finishes the trap before that hart runs anything else. xv6 and Linux give every process or thread its own kernel stack, which lets one sleep in the middle of a system call.
- **Device tree in free RAM.** QEMU places the blob inside the range the allocator manages. The allocator takes the blob’s range as a reserved range and skips it. The kernel never copies the blob and never frees it.

## References

- QEMU’s source has the full memory map of the `virt` machine in one table. [QEMU `hw/riscv/virt.c`](https://github.com/qemu/qemu/blob/master/hw/riscv/virt.c)
- The GNU linker manual explains load addresses and the `AT>` syntax. [Output Section LMA](https://sourceware.org/binutils/docs/ld/Output-Section-LMA.html) · [MEMORY command](https://sourceware.org/binutils/docs/ld/MEMORY.html)
- Philipp Oppermann describes the same guard-page technique for x86-64. [Writing an OS in Rust: Double Faults](https://os.phil-opp.com/double-fault-exceptions/)
