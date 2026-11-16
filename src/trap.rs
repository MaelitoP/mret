use core::arch::{asm, global_asm};
use core::ptr;

use crate::plic;
use crate::timer;
use crate::uart::{self, println};

const SCAUSE_INTERRUPT: usize = 1 << 63;
const SUPERVISOR_TIMER_INTERRUPT: usize = SCAUSE_INTERRUPT | 5;
const SUPERVISOR_EXTERNAL_INTERRUPT: usize = SCAUSE_INTERRUPT | 9;
const BREAKPOINT: usize = 3;
const SSTATUS_SIE: usize = 1 << 1;

// stvec ignores the low two bits of the handler address (they select the mode), so the entry must be 4-byte aligned.
global_asm!(
    ".text",
    ".balign 4",
    ".global trap_entry",
    "trap_entry:",
    "addi sp, sp, -128",
    "sd ra, 0(sp)",
    "sd t0, 8(sp)",
    "sd t1, 16(sp)",
    "sd t2, 24(sp)",
    "sd a0, 32(sp)",
    "sd a1, 40(sp)",
    "sd a2, 48(sp)",
    "sd a3, 56(sp)",
    "sd a4, 64(sp)",
    "sd a5, 72(sp)",
    "sd a6, 80(sp)",
    "sd a7, 88(sp)",
    "sd t3, 96(sp)",
    "sd t4, 104(sp)",
    "sd t5, 112(sp)",
    "sd t6, 120(sp)",
    "call {handler}",
    "ld ra, 0(sp)",
    "ld t0, 8(sp)",
    "ld t1, 16(sp)",
    "ld t2, 24(sp)",
    "ld a0, 32(sp)",
    "ld a1, 40(sp)",
    "ld a2, 48(sp)",
    "ld a3, 56(sp)",
    "ld a4, 64(sp)",
    "ld a5, 72(sp)",
    "ld a6, 80(sp)",
    "ld a7, 88(sp)",
    "ld t3, 96(sp)",
    "ld t4, 104(sp)",
    "ld t5, 112(sp)",
    "ld t6, 120(sp)",
    "addi sp, sp, 128",
    "sret",
    handler = sym trap_handler,
);

pub fn init() {
    unsafe { asm!("la {0}, trap_entry", "csrw stvec, {0}", out(reg) _) };
}

pub fn enable_interrupts() {
    unsafe { asm!("csrs sstatus, {}", in(reg) SSTATUS_SIE) };
}

pub fn disable_interrupts() {
    unsafe { asm!("csrc sstatus, {}", in(reg) SSTATUS_SIE) };
}

macro_rules! csr_read {
    ($csr:literal) => {{
        let value: usize;
        unsafe { asm!(concat!("csrr {}, ", $csr), out(reg) value) };
        value
    }};
}

extern "C" fn trap_handler() {
    let scause = csr_read!("scause");
    let sepc = csr_read!("sepc");
    let stval = csr_read!("stval");

    match scause {
        SUPERVISOR_TIMER_INTERRUPT => {
            println!("tick");
            timer::arm();
        }
        SUPERVISOR_EXTERNAL_INTERRUPT => external_interrupt(),
        BREAKPOINT => {
            println!("breakpoint at {sepc:#x}");
            let next = sepc + instruction_len(sepc);
            unsafe { asm!("csrw sepc, {}", in(reg) next) };
        }
        _ => panic!(
            "unhandled trap: {} (scause {scause:#x}) at sepc {sepc:#x}, stval {stval:#x}",
            describe(scause)
        ),
    }
}

fn external_interrupt() {
    let Some(irq) = plic::claim() else { return };
    match irq.get() {
        plic::UART_IRQ => uart::handle_interrupt(),
        other => panic!("unexpected PLIC source {other}"),
    }
    plic::complete(irq);
}

fn instruction_len(addr: usize) -> usize {
    // SAFETY: addr is sepc, the address of an instruction the hart just fetched.
    let low = unsafe { ptr::with_exposed_provenance::<u16>(addr).read() };
    if low & 0b11 == 0b11 { 4 } else { 2 }
}

fn describe(scause: usize) -> &'static str {
    if scause & SCAUSE_INTERRUPT != 0 {
        return match scause & !SCAUSE_INTERRUPT {
            1 => "supervisor software interrupt",
            5 => "supervisor timer interrupt",
            9 => "supervisor external interrupt",
            _ => "unknown interrupt",
        };
    }
    match scause {
        0 => "instruction address misaligned",
        1 => "instruction access fault",
        2 => "illegal instruction",
        3 => "breakpoint",
        4 => "load address misaligned",
        5 => "load access fault",
        6 => "store address misaligned",
        7 => "store access fault",
        8 => "environment call from U-mode",
        9 => "environment call from S-mode",
        12 => "instruction page fault",
        13 => "load page fault",
        15 => "store page fault",
        _ => "unknown exception",
    }
}
