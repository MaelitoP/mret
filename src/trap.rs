use core::arch::{asm, global_asm, naked_asm};
use core::ptr;

use crate::page;
use crate::plic;
use crate::process;
use crate::test_device::{self, ExitCode};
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

// Repeats `$instruction` for x1 to x31 except sp (x2), with `\n` replaced by the register number.
macro_rules! for_each_register {
    ($instruction:literal) => {
        concat!(
            ".irp n, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, ",
            "17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31\n",
            $instruction,
            "\n.endr",
        )
    };
}

// stvec ignores the low two bits of the handler address (they select the mode), so the entry must be 4-byte aligned.
global_asm!(
    ".text",
    ".balign 4",
    ".global trap_entry",
    "trap_entry:",
    // sscratch holds the stack pointer this trap starts on.
    "csrrw sp, sscratch, sp",
    "addi sp, sp, -{frame_size}",
    for_each_register!(r"sd x\n, (\n-1)*8(sp)"),
    "la t1, _trap_stack_top",
    "csrrw t0, sscratch, t1",
    "sd t0, 8(sp)",
    "mv a0, sp",
    "call {handler}",
    "csrr t0, sstatus",
    "andi t0, t0, {spp}",
    "bnez t0, 1f",
    "addi t0, sp, {frame_size}",
    "csrw sscratch, t0",
    "1:",
    for_each_register!(r"ld x\n, (\n-1)*8(sp)"),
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
/// zeroed. The current stack becomes the stack of every later trap from U-mode.
///
/// # Safety
///
/// `trap::init` must have run and `sstatus.SIE` must be clear: a trap taken in S-mode before
/// the `sret` would overwrite `sepc` and `sstatus.SPP`, and leave `sscratch` pointing at the
/// trap stack. `entry` must be user code and `stack_top` the top of a user stack, both mapped
/// in the active address space.
#[unsafe(naked)]
pub unsafe extern "C" fn enter_user(entry: usize, stack_top: usize) -> ! {
    naked_asm!(
        "csrw sscratch, sp",
        "li t0, {spp}",
        "csrc sstatus, t0",
        "csrw sepc, a0",
        "mv sp, a1",
        for_each_register!(r"li x\n, 0"),
        // Instruction fetch is not guaranteed to see the stores that wrote the user code.
        "fence.i",
        "sret",
        spp = const SSTATUS_SPP,
    )
}

pub fn init() {
    // SAFETY: runs in S-mode before any trap; `_trap_stack_top` is the top of a stack nothing
    // else uses.
    unsafe {
        asm!(
            "la {0}, _trap_stack_top",
            "csrw sscratch, {0}",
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
            if cfg!(feature = "boot-test") {
                test_device::power_off(ExitCode::Success);
            }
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
            let satp = csr_read!("satp");
            assert!(
                process::CURRENT
                    .lock()
                    .as_ref()
                    .is_some_and(|process| process.satp() == satp),
                "ecall outside the current process's address space"
            );
            let mut pages = page::ALLOCATOR.lock();
            let page = pages.alloc().expect("free RAM is not empty");
            // SAFETY: `page` comes from `alloc` and is not used again.
            unsafe { pages.free(page) };
            drop(pages);
            println!("trap handler allocated and freed page {page:p}");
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
