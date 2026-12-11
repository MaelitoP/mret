use core::arch::{asm, global_asm, naked_asm};
use core::mem::offset_of;
use core::ptr;

use memory::paging::Access;

use crate::hart;
use crate::page;
use crate::plic;
use crate::scheduler::{self, Next};
use crate::sswi;
use crate::syscall;
use crate::timer;
use crate::uart::{self, println};
use crate::virtio_block;

const SCAUSE_INTERRUPT: usize = 1 << 63;
const SUPERVISOR_SOFTWARE_INTERRUPT: usize = SCAUSE_INTERRUPT | 1;
const SUPERVISOR_TIMER_INTERRUPT: usize = SCAUSE_INTERRUPT | 5;
const SUPERVISOR_EXTERNAL_INTERRUPT: usize = SCAUSE_INTERRUPT | 9;
const BREAKPOINT: usize = 3;
const USER_ENVIRONMENT_CALL: usize = 8;
const INSTRUCTION_PAGE_FAULT: usize = 12;
const LOAD_PAGE_FAULT: usize = 13;
const STORE_PAGE_FAULT: usize = 15;
const SSTATUS_SIE: usize = 1 << 1;
const SSTATUS_SPP: usize = 1 << 8;
// The stack pointer stays 16-byte aligned.
const FRAME_SIZE: usize = size_of::<TrapFrame>().next_multiple_of(16);
const SEPC_OFFSET: usize = offset_of!(TrapFrame, sepc);
const HART_SLOT_SIZE: usize = size_of::<HartSlot>();
const KERNEL_SSCRATCH_OFFSET: usize = offset_of!(HartSlot, kernel_sscratch);
const HART_ID_OFFSET: usize = offset_of!(HartSlot, hart_id);

// The stack pointer stays 16-byte aligned under a slot.
const _: () = assert!(HART_SLOT_SIZE.is_multiple_of(16));

/// What sits above the frame wherever a trap starts: at the top of a hart's trap stack, and on
/// its kernel stack once `enter_user` has copied it there.
#[repr(C)]
struct HartSlot {
    /// What `sscratch` holds while the hart runs kernel code: the address of the slot at the top
    /// of its trap stack.
    kernel_sscratch: usize,
    hart_id: usize,
}
const SP: usize = 2;
const A0: usize = 10;
const A1: usize = 11;
const A7: usize = 17;

// `trap_entry` and `enter_user` address x`n` at `(n - 1) * 8` from the start of the frame.
const _: () = assert!(offset_of!(TrapFrame, registers) == 0);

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

// `stvec` ignores the low two bits of the handler address (they select the mode), so the entry
// must be 4-byte aligned.
global_asm!(
    ".text",
    ".balign 4",
    ".global trap_entry",
    ".global trap_return",
    "trap_entry:",
    // sscratch holds the stack pointer this trap starts on.
    "csrrw sp, sscratch, sp",
    "addi sp, sp, -{frame_size}",
    for_each_register!(r"sd x\n, (\n-1)*8(sp)"),
    "ld t1, {frame_size}+{kernel_sscratch}(sp)",
    "ld tp, {frame_size}+{hart_id}(sp)",
    "csrrw t0, sscratch, t1",
    "sd t0, 8(sp)",
    "csrr t0, sepc",
    "sd t0, {sepc}(sp)",
    "mv a0, sp",
    "call {handler}",
    "csrr t0, sstatus",
    "andi t0, t0, {spp}",
    "bnez t0, trap_return",
    "addi t0, sp, {frame_size}",
    "csrw sscratch, t0",
    "trap_return:",
    "ld t0, {sepc}(sp)",
    "csrw sepc, t0",
    for_each_register!(r"ld x\n, (\n-1)*8(sp)"),
    "ld sp, 8(sp)",
    "sret",
    frame_size = const FRAME_SIZE,
    sepc = const SEPC_OFFSET,
    kernel_sscratch = const KERNEL_SSCRATCH_OFFSET,
    hart_id = const HART_ID_OFFSET,
    spp = const SSTATUS_SPP,
    handler = sym trap_handler,
);

/// The state of the interrupted code: the registers x1 to x31, x`n` at index `n - 1`, and the
/// address of the next instruction. `trap_entry` pushes one on every trap and restores from it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TrapFrame {
    registers: [usize; 31],
    sepc: usize,
}

impl TrapFrame {
    /// The frame of a program that has not run yet: it starts at `entry` with the stack pointer
    /// at `stack_pointer`, `arguments` in `a0` and `a1`, and every other register zeroed.
    pub fn at_entry(entry: usize, stack_pointer: usize, arguments: [usize; 2]) -> Self {
        let mut frame = Self {
            registers: [0; 31],
            sepc: entry,
        };
        frame.registers[SP - 1] = stack_pointer;
        frame.registers[A0 - 1] = arguments[0];
        frame.registers[A1 - 1] = arguments[1];
        frame
    }

    pub fn a0(&self) -> usize {
        self.registers[A0 - 1]
    }

    pub fn a1(&self) -> usize {
        self.registers[A1 - 1]
    }

    pub fn a7(&self) -> usize {
        self.registers[A7 - 1]
    }

    pub fn set_a0(&mut self, value: usize) {
        self.registers[A0 - 1] = value;
    }
}

/// Drops to U-mode with the registers and the program counter of `frame`. The current stack
/// becomes the stack of every later trap from U-mode.
///
/// # Safety
///
/// `trap::init` must have run and `sstatus.SIE` must be clear: a trap taken in S-mode before
/// the `sret` would overwrite `sepc` and `sstatus.SPP`, and leave `sscratch` pointing at the
/// trap stack. `frame` must hold the state of user code whose pages are mapped in the active
/// address space, and a `fence.i` must have run on this hart after the last store to that code
/// (`Process::resume` runs one).
#[unsafe(naked)]
pub unsafe extern "C" fn enter_user(frame: &TrapFrame) -> ! {
    naked_asm!(
        "addi sp, sp, -{hart_slot_size}",
        "csrr t0, sscratch",
        "sd t0, {kernel_sscratch}(sp)",
        "sd tp, {hart_id}(sp)",
        "csrw sscratch, sp",
        "li t0, {spp}",
        "csrc sstatus, t0",
        "mv sp, a0",
        "tail trap_return",
        hart_slot_size = const HART_SLOT_SIZE,
        kernel_sscratch = const KERNEL_SSCRATCH_OFFSET,
        hart_id = const HART_ID_OFFSET,
        spp = const SSTATUS_SPP,
    )
}

/// Each hart calls it once, before it can take a trap.
pub fn init() {
    let hart_id = hart::id();
    let slot = ptr::with_exposed_provenance_mut::<HartSlot>(
        hart::trap_stack_top(hart_id) - HART_SLOT_SIZE,
    );
    // SAFETY: the slot is the top of this hart's trap stack, which nothing else uses, and the
    // hart runs in S-mode and has taken no trap yet.
    unsafe {
        slot.write(HartSlot {
            kernel_sscratch: slot.addr(),
            hart_id,
        });
        asm!(
            "csrw sscratch, {slot}",
            "la {entry}, trap_entry",
            "csrw stvec, {entry}",
            slot = in(reg) slot.addr(),
            entry = out(reg) _,
        )
    };
}

pub fn disable_interrupts() {
    // SAFETY: clearing `sstatus.SIE` only keeps this hart's pending interrupts pending.
    unsafe { asm!("csrc sstatus, {}", in(reg) SSTATUS_SIE) };
}

macro_rules! csr_read {
    ($csr:literal) => {{
        let value: usize;
        // SAFETY: the callers name supervisor CSRs, and reading one changes nothing.
        unsafe { asm!(concat!("csrr {}, ", $csr), out(reg) value) };
        value
    }};
}

extern "C" fn trap_handler(frame: &mut TrapFrame) {
    let hart = hart::id();
    assert!(
        hart < hart::MAX_HARTS,
        "tp does not hold a hart id in the trap handler"
    );
    let scause = csr_read!("scause");
    let stval = csr_read!("stval");

    let next = match scause {
        // Sent while this hart idled, and it took a process before it slept: nothing is left to do.
        SUPERVISOR_SOFTWARE_INTERRUPT => {
            sswi::clear_pending();
            Next::Resume
        }
        SUPERVISOR_TIMER_INTERRUPT => {
            assert!(
                csr_read!("sstatus") & SSTATUS_SPP == 0,
                "timer interrupt taken in S-mode"
            );
            timer::arm();
            scheduler::SCHEDULER.lock().switch(frame);
            Next::Resume
        }
        SUPERVISOR_EXTERNAL_INTERRUPT => {
            external_interrupt();
            Next::Resume
        }
        // A U-mode breakpoint panics with the other exceptions: only `ecall` and page faults are
        // handled.
        BREAKPOINT if csr_read!("sstatus") & SSTATUS_SPP != 0 => {
            println!("breakpoint at {:#x}", frame.sepc);
            frame.sepc += instruction_len(frame.sepc);
            Next::Resume
        }
        USER_ENVIRONMENT_CALL => {
            assert_current_address_space();
            // ecall has no compressed encoding. Advanced before the dispatch: yield, exit and
            // exec replace the frame, and fork copies it.
            frame.sepc += 4;
            syscall::handle(frame)
        }
        INSTRUCTION_PAGE_FAULT | LOAD_PAGE_FAULT | STORE_PAGE_FAULT
            if csr_read!("sstatus") & SSTATUS_SPP == 0 =>
        {
            assert_current_address_space();
            user_page_fault(frame, scause, stval)
        }
        _ => {
            let place = if hart::stack_guard(hart).contains(&stval) {
                ", in the guard page of its kernel stack"
            } else {
                ""
            };
            panic!(
                "unhandled trap on hart {hart}: {} (scause {scause:#x}) at sepc {:#x}, stval {stval:#x}{place}",
                describe(scause),
                frame.sepc
            )
        }
    };
    match next {
        Next::Resume => {}
        // SAFETY: the trap came from U-mode, so `trap::init` ran and `sstatus.SIE` is clear,
        // `Scheduler::exit_current` left the kernel's address space in `satp`, and every guard
        // was dropped with the frames of the functions that returned here.
        Next::Idle => unsafe { scheduler::run() },
    }
}

fn assert_current_address_space() {
    assert_eq!(
        csr_read!("satp"),
        scheduler::SCHEDULER.lock().current().satp(),
        "trap from U-mode outside the current process's address space"
    );
}

/// Resolves the page fault `scause` of the current process at `address` when the process may
/// make that access there, so that the `sret` runs the instruction again. Ends the process
/// otherwise, as `syscall::end_current` does.
fn user_page_fault(frame: &mut TrapFrame, scause: usize, address: usize) -> Next {
    let access = match scause {
        INSTRUCTION_PAGE_FAULT => Access::Execute,
        LOAD_PAGE_FAULT => Access::Read,
        STORE_PAGE_FAULT => Access::Write,
        _ => unreachable!("scause {scause:#x} is not a page fault"),
    };
    let mut scheduler = scheduler::SCHEDULER.lock();
    let resolved =
        scheduler
            .current_mut()
            .resolve_fault(&mut page::ALLOCATOR.lock(), address, access);
    let Err(error) = resolved else {
        return Next::Resume;
    };
    println!(
        "process {} killed: {} at {address:#x}, sepc {:#x}: {error}",
        scheduler.current_index(),
        describe(scause),
        frame.sepc
    );
    drop(scheduler);
    syscall::end_current(frame)
}

/// Waits for an interrupt with `sstatus.SIE` clear, then claims and handles a pending external
/// one. It may return having handled nothing: the caller loops on its own condition.
pub fn wait_for_interrupt() {
    // SAFETY: `wfi` only stalls the hart, and it resumes on a pending interrupt enabled in `sie`
    // whatever `sstatus.SIE` holds.
    unsafe { asm!("wfi", options(nomem, nostack)) };
    external_interrupt();
}

fn external_interrupt() {
    let Some(source) = plic::claim() else { return };
    match source {
        plic::Source::UART => uart::handle_interrupt(),
        source if virtio_block::interrupt_source() == Some(source) => {
            virtio_block::handle_interrupt()
        }
        source => panic!("unexpected PLIC source {}", source.number()),
    }
    plic::complete(source);
}

fn instruction_len(addr: usize) -> usize {
    // SAFETY: `addr` is `sepc`, the address of an instruction the hart just fetched in S-mode.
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
