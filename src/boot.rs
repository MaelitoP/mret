use core::arch::naked_asm;

const MSTATUS_MPP_MASK: usize = 0b11 << 11;
const MSTATUS_MPP_S: usize = 0b01 << 11;

// pmpaddr holds bits 55:2 of a 56-bit physical address.
const PMPADDR_ALL: usize = (1 << 54) - 1;
const PMPCFG_TOR_RWX: usize = 1 << 3 | 0b111;

const MEDELEG_ALL: usize = 0xffff;
const MIDELEG_STI: usize = 1 << 5;
const MIDELEG_SEI: usize = 1 << 9;
const MCOUNTEREN_TM: usize = 1 << 1;
const MENVCFG_STCE: usize = 1 << 63;

#[unsafe(naked)]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".text.boot")]
unsafe extern "C" fn _start() -> ! {
    naked_asm!(
        "csrr t0, mhartid",
        "bnez t0, 3f",
        "la sp, _stack_top",
        "la t0, _bss_start",
        "la t1, _bss_end",
        "1:",
        "bgeu t0, t1, 2f",
        "sd zero, 0(t0)",
        "addi t0, t0, 8",
        "j 1b",
        "2:",
        "li t0, {mpp_mask}",
        "csrc mstatus, t0",
        "li t0, {mpp_s}",
        "csrs mstatus, t0",
        "la t0, {kmain}",
        "csrw mepc, t0",
        "csrw satp, zero",
        "li t0, {medeleg_all}",
        "csrw medeleg, t0",
        "li t0, {mideleg}",
        "csrw mideleg, t0",
        // S-mode needs both TM and STCE to access stimecmp, or it raises an illegal instruction.
        "li t0, {mcounteren_tm}",
        "csrs mcounteren, t0",
        "li t0, {menvcfg_stce}",
        "csrs menvcfg, t0",
        // S-mode cannot touch any memory until a PMP entry grants access.
        "li t0, {pmpaddr_all}",
        "csrw pmpaddr0, t0",
        "li t0, {pmpcfg_tor_rwx}",
        "csrw pmpcfg0, t0",
        // QEMU's reset code leaves the hart id in a0 and the device tree address in a1.
        "mret",
        "3:",
        "wfi",
        "j 3b",
        mpp_mask = const MSTATUS_MPP_MASK,
        mpp_s = const MSTATUS_MPP_S,
        pmpaddr_all = const PMPADDR_ALL,
        pmpcfg_tor_rwx = const PMPCFG_TOR_RWX,
        medeleg_all = const MEDELEG_ALL,
        mideleg = const MIDELEG_STI | MIDELEG_SEI,
        mcounteren_tm = const MCOUNTEREN_TM,
        menvcfg_stce = const MENVCFG_STCE,
        kmain = sym crate::kmain,
    )
}
