OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{
    RAM (rwx) : ORIGIN = 0x80000000, LENGTH = 128M
}

SECTIONS
{
    .text : {
        _text_start = .;
        KEEP(*(.text.boot))
        *(.text .text.*)
    } > RAM

    .rodata : ALIGN(4K) {
        _rodata_start = .;
        *(.srodata .srodata.*)
        *(.rodata .rodata.*)
    } > RAM

    .data : ALIGN(4K) {
        _data_start = .;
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

    .trap_stack (NOLOAD) : ALIGN(4K) {
        . += 16K;
        _trap_stack_top = .;
    } > RAM

    .stack (NOLOAD) : ALIGN(4K) {
        _stack_guard_start = .;
        . += 4K;
        _stack_guard_end = .;
        . += 64K;
        _stack_top = .;
    } > RAM

    _free_ram_start = ALIGN(4K);
    _ram_end = ORIGIN(RAM) + LENGTH(RAM);
}
