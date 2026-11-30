OUTPUT_ARCH(riscv)
ENTRY(_start)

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

    .rodata : ALIGN(4K) {
        _rodata_start = .;
        *(.srodata .srodata.*)
        *(.rodata .rodata.*)
        *(.eh_frame)
    } > DIRECT_MAP AT> RAM

    .data : ALIGN(4K) {
        _data_start = .;
        *(.sdata .sdata.*)
        *(.data .data.*)
    } > DIRECT_MAP AT> RAM

    .bss : ALIGN(16) {
        _bss_start = .;
        *(.sbss .sbss.*)
        *(.bss .bss.*)
        . = ALIGN(8);
        _bss_end = .;
    } > DIRECT_MAP AT> RAM

    .stacks (NOLOAD) : ALIGN(4K) {
        _stacks_start = .;
        . += 8 * 84K;
        _stacks_end = .;
    } > DIRECT_MAP AT> RAM

    _free_ram_start = ALIGN(4K);

    ASSERT(ORIGIN(DIRECT_MAP) - ORIGIN(RAM) == _physical_memory_offset,
        "linker.ld and paging::PHYSICAL_MEMORY_OFFSET disagree")
}
