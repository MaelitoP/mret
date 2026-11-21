OUTPUT_ARCH(riscv)
ENTRY(_start)

SECTIONS
{
    /* Every segment must land inside user::SEGMENT_RANGE in the kernel. */
    . = 0x40000000;

    .text : {
        *(.text .text.*)
    }

    .rodata : ALIGN(4K) {
        *(.srodata .srodata.*)
        *(.rodata .rodata.*)
    }

    .data : ALIGN(4K) {
        *(.sdata .sdata.*)
        *(.data .data.*)
    }

    .bss : ALIGN(4K) {
        *(.sbss .sbss.*)
        *(.bss .bss.*)
    }
}
