use core::arch::{global_asm, naked_asm};

use memory::paging;

use crate::hart;

// `linker.ld` asserts that it links the image this far from where it is loaded.
global_asm!(
    ".global _physical_memory_offset",
    ".set _physical_memory_offset, {offset}",
    offset = const paging::PHYSICAL_MEMORY_OFFSET,
);

const MSTATUS_MPP_MASK: usize = 0b11 << 11;
const MSTATUS_MPP_S: usize = 0b01 << 11;

// pmpaddr holds bits 55:2 of a 56-bit physical address.
const PMPADDR_ALL: usize = (1 << 54) - 1;
const PMPCFG_TOR_RWX: usize = 1 << 3 | 0b111;

const MEDELEG_ALL: usize = 0xffff;
const MIDELEG_SSI: usize = 1 << 1;
const MIDELEG_STI: usize = 1 << 5;
const MIDELEG_SEI: usize = 1 << 9;
const MCOUNTEREN_TM: usize = 1 << 1;
const MCOUNTEREN_IR: usize = 1 << 2;
// Closed outside the kernels that read the counter, so a stray rdinstret traps.
const MCOUNTEREN_OPEN: usize = if cfg!(any(feature = "benchmark", feature = "boot-instructions")) {
    MCOUNTEREN_TM | MCOUNTEREN_IR
} else {
    MCOUNTEREN_TM
};
const MENVCFG_STCE: usize = 1 << 63;
const MIE_MSIE: usize = 1 << 3;
const MIP_MSIP: usize = 1 << 3;

#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.boot")]
unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        // The kernel keeps the hart's id in tp.
        "csrr tp, mhartid",
        "li t0, {max_harts}",
        "bgeu tp, t0, 6f",
        "bnez tp, 3f",
        "lla t0, _bss_start",
        "lla t1, _bss_end",
        "1:",
        "bgeu t0, t1, 2f",
        "sd zero, 0(t0)",
        "addi t0, t0, 8",
        "j 1b",
        "2:",
        "lla t0, {kmain}",
        "j 4f",
        // wfi resumes on an interrupt enabled in mie whatever mstatus.MIE holds.
        "3:",
        "li t0, {mie_msie}",
        "csrw mie, t0",
        "wfi",
        "csrr t0, mip",
        "andi t0, t0, {mip_msip}",
        "beqz t0, 3b",
        "lla t0, {hart_main}",
        "4:",
        // lla gives the address the image is loaded at, and S-mode runs at the one it is linked at.
        "li t2, {physical_memory_offset}",
        "add t0, t0, t2",
        "csrw mepc, t0",
        // An interrupt enabled in mie traps to mtvec from S-mode whatever mstatus.MIE holds.
        "csrw mie, zero",
        // Repeated addition: the release build's assembler rejects mul here.
        "lla sp, _stacks_start",
        "addi t0, tp, 1",
        "li t1, {hart_stacks_size}",
        "5:",
        "add sp, sp, t1",
        "addi t0, t0, -1",
        "bnez t0, 5b",
        "add sp, sp, t2",
        "li t0, {mpp_mask}",
        "csrc mstatus, t0",
        "li t0, {mpp_s}",
        "csrs mstatus, t0",
        "lla t0, {boot_root}",
        "srli t0, t0, {page_shift}",
        "li t1, {satp_mode_sv39}",
        "or t0, t0, t1",
        "csrw satp, t0",
        "sfence.vma",
        "li t0, {medeleg_all}",
        "csrw medeleg, t0",
        "li t0, {mideleg}",
        "csrw mideleg, t0",
        // S-mode needs both TM and STCE to access stimecmp, or it raises an illegal instruction.
        "li t0, {mcounteren_open}",
        "csrw mcounteren, t0",
        "li t0, {menvcfg_stce}",
        "csrs menvcfg, t0",
        // S-mode cannot touch any memory until a PMP entry grants access.
        "li t0, {pmpaddr_all}",
        "csrw pmpaddr0, t0",
        "li t0, {pmpcfg_tor_rwx}",
        "csrw pmpcfg0, t0",
        // QEMU's reset code leaves the hart id in a0 and the device tree address in a1.
        "mret",
        "6:",
        "csrw mie, zero",
        "7:",
        "wfi",
        "j 7b",
        max_harts = const hart::MAX_HARTS,
        hart_stacks_size = const hart::HART_STACKS_SIZE,
        mie_msie = const MIE_MSIE,
        mip_msip = const MIP_MSIP,
        hart_main = sym hart::hart_main,
        mpp_mask = const MSTATUS_MPP_MASK,
        mpp_s = const MSTATUS_MPP_S,
        pmpaddr_all = const PMPADDR_ALL,
        pmpcfg_tor_rwx = const PMPCFG_TOR_RWX,
        medeleg_all = const MEDELEG_ALL,
        mideleg = const MIDELEG_SSI | MIDELEG_STI | MIDELEG_SEI,
        mcounteren_open = const MCOUNTEREN_OPEN,
        menvcfg_stce = const MENVCFG_STCE,
        kmain = sym crate::kmain,
        physical_memory_offset = const paging::PHYSICAL_MEMORY_OFFSET,
        boot_root = sym paging::BOOT_ROOT,
        page_shift = const paging::PAGE_SHIFT,
        satp_mode_sv39 = const paging::SATP_MODE_SV39,
    )
}
