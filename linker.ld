OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{
    RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 128M
}

SECTIONS
{
    .text : {
        KEEP(*(.text.boot))
        *(.text .text.*)
    } > RAM

    .rodata : ALIGN(16) {
        *(.srodata .srodata.*)
        *(.rodata .rodata.*)
    } > RAM

    .data : ALIGN(16) {
        *(.sdata .sdata.*)
        *(.data .data.*)
    } > RAM

    .bss : ALIGN(16) {
        _bss_start = .;
        *(.sbss .sbss.*)
        *(.bss .bss.*)
        . = ALIGN(8);
        _bss_end = .;
    } > RAM

    .stack (NOLOAD) : ALIGN(16) {
        . += 64K;
        _stack_top = .;
    } > RAM

    _free_ram_start = ALIGN(4K);
    _ram_end = ORIGIN(RAM) + LENGTH(RAM);
}
