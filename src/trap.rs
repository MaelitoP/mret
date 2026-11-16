use core::arch::{asm, global_asm, naked_asm};
use core::ptr;

use crate::plic;
use crate::timer;
use crate::uart::{self, println};

const SCAUSE_INTERRUPT: usize = 1 << 63;
const SUPERVISOR_TIMER_INTERRUPT: usize = SCAUSE_INTERRUPT | 5;
const SUPERVISOR_EXTERNAL_INTERRUPT: usize = SCAUSE_INTERRUPT | 9;
const BREAKPOINT: usize = 3;
const USER_ENVIRONMENT_CALL: usize = 8;
const SSTATUS_SIE: usize = 1 << 1;
const SSTATUS_SPP: usize = 1 << 8;
// The stack pointer stays 16-byte aligned.
const FRAME_SIZE: usize = size_of::<TrapFrame>().next_multiple_of(16);

// stvec ignores the low two bits of the handler address (they select the mode), so the entry must be 4-byte aligned.
global_asm!(
    ".text",
    ".balign 4",
    ".global trap_entry",
    "trap_entry:",
    // sscratch is 0 in the kernel and the kernel stack pointer in U-mode.
    "csrrw sp, sscratch, sp",
    "bnez sp, 1f",
    "csrr sp, sscratch",
    "1:",
    "addi sp, sp, -{frame_size}",
    "sd x1, 0(sp)",
    "sd x3, 16(sp)",
    "sd x4, 24(sp)",
    "sd x5, 32(sp)",
    "sd x6, 40(sp)",
    "sd x7, 48(sp)",
    "sd x8, 56(sp)",
    "sd x9, 64(sp)",
    "sd x10, 72(sp)",
    "sd x11, 80(sp)",
    "sd x12, 88(sp)",
    "sd x13, 96(sp)",
    "sd x14, 104(sp)",
    "sd x15, 112(sp)",
    "sd x16, 120(sp)",
    "sd x17, 128(sp)",
    "sd x18, 136(sp)",
    "sd x19, 144(sp)",
    "sd x20, 152(sp)",
    "sd x21, 160(sp)",
    "sd x22, 168(sp)",
    "sd x23, 176(sp)",
    "sd x24, 184(sp)",
    "sd x25, 192(sp)",
    "sd x26, 200(sp)",
    "sd x27, 208(sp)",
    "sd x28, 216(sp)",
    "sd x29, 224(sp)",
    "sd x30, 232(sp)",
    "sd x31, 240(sp)",
    "csrrw t0, sscratch, zero",
    "sd t0, 8(sp)",
    "mv a0, sp",
    "call {handler}",
    "csrr t0, sstatus",
    "andi t0, t0, {spp}",
    "bnez t0, 2f",
    "addi t0, sp, {frame_size}",
    "csrw sscratch, t0",
    "2:",
    "ld x1, 0(sp)",
    "ld x3, 16(sp)",
    "ld x4, 24(sp)",
    "ld x5, 32(sp)",
    "ld x6, 40(sp)",
    "ld x7, 48(sp)",
    "ld x8, 56(sp)",
    "ld x9, 64(sp)",
    "ld x10, 72(sp)",
    "ld x11, 80(sp)",
    "ld x12, 88(sp)",
    "ld x13, 96(sp)",
    "ld x14, 104(sp)",
    "ld x15, 112(sp)",
    "ld x16, 120(sp)",
    "ld x17, 128(sp)",
    "ld x18, 136(sp)",
    "ld x19, 144(sp)",
    "ld x20, 152(sp)",
    "ld x21, 160(sp)",
    "ld x22, 168(sp)",
    "ld x23, 176(sp)",
    "ld x24, 184(sp)",
    "ld x25, 192(sp)",
    "ld x26, 200(sp)",
    "ld x27, 208(sp)",
    "ld x28, 216(sp)",
    "ld x29, 224(sp)",
    "ld x30, 232(sp)",
    "ld x31, 240(sp)",
    "ld sp, 8(sp)",
    "sret",
    frame_size = const FRAME_SIZE,
    spp = const SSTATUS_SPP,
    handler = sym trap_handler,
);

/// The registers x1 to x31 of the interrupted code, x`n` at index `n - 1`, as `trap_entry`
/// pushes them.
#[repr(C)]
struct TrapFrame {
    registers: [usize; 31],
}

impl TrapFrame {
    fn a7(&self) -> usize {
        self.registers[16]
    }
}

/// Drops to U-mode at `entry` with the stack pointer at `stack_top` and every other register
/// zeroed. The current stack becomes the stack of every later trap.
///
/// # Safety
///
/// `trap::init` must have run and `sstatus.SIE` must be clear: an interrupt taken in S-mode
/// once `sscratch` is set would be handled as if it came from U-mode. `entry` must be user
/// code and `stack_top` the top of a user stack, both mapped in the active address space.
#[unsafe(naked)]
pub unsafe extern "C" fn enter_user(entry: usize, stack_top: usize) -> ! {
    naked_asm!(
        "csrw sscratch, sp",
        "li t0, {spp}",
        "csrc sstatus, t0",
        "csrw sepc, a0",
        "mv sp, a1",
        "li x1, 0",
        "li x3, 0",
        "li x4, 0",
        "li x5, 0",
        "li x6, 0",
        "li x7, 0",
        "li x8, 0",
        "li x9, 0",
        "li x10, 0",
        "li x11, 0",
        "li x12, 0",
        "li x13, 0",
        "li x14, 0",
        "li x15, 0",
        "li x16, 0",
        "li x17, 0",
        "li x18, 0",
        "li x19, 0",
        "li x20, 0",
        "li x21, 0",
        "li x22, 0",
        "li x23, 0",
        "li x24, 0",
        "li x25, 0",
        "li x26, 0",
        "li x27, 0",
        "li x28, 0",
        "li x29, 0",
        "li x30, 0",
        "li x31, 0",
        // Instruction fetch is not guaranteed to see the stores that wrote the user code.
        "fence.i",
        "sret",
        spp = const SSTATUS_SPP,
    )
}

pub fn init() {
    // SAFETY: runs in S-mode before any trap; sscratch = 0 marks the hart as in the kernel.
    unsafe {
        asm!(
            "csrw sscratch, zero",
            "la {0}, trap_entry",
            "csrw stvec, {0}",
            out(reg) _,
        )
    };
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

extern "C" fn trap_handler(frame: &TrapFrame) {
    let scause = csr_read!("scause");
    let sepc = csr_read!("sepc");
    let stval = csr_read!("stval");

    match scause {
        SUPERVISOR_TIMER_INTERRUPT => {
            println!("tick");
            timer::arm();
        }
        SUPERVISOR_EXTERNAL_INTERRUPT => external_interrupt(),
        // The kernel cannot read a U-mode instruction to measure it.
        BREAKPOINT if csr_read!("sstatus") & SSTATUS_SPP != 0 => {
            println!("breakpoint at {sepc:#x}");
            let next = sepc + instruction_len(sepc);
            unsafe { asm!("csrw sepc, {}", in(reg) next) };
        }
        USER_ENVIRONMENT_CALL => {
            println!("ecall from U-mode: syscall {}", frame.a7());
            // ecall has no compressed encoding.
            unsafe { asm!("csrw sepc, {}", in(reg) sepc + 4) };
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
    // SAFETY: addr is sepc, the address of an instruction the hart just fetched in S-mode.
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
