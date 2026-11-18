use core::arch::asm;
use core::num::NonZeroU32;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

// QEMU virt gives hart 0 two PLIC contexts: 0 is M-mode, 1 is S-mode.
const CONTEXT: usize = 1;
const PRIORITY_BASE: usize = 0;
const ENABLE: usize = 0x2000 + 0x80 * CONTEXT;
const THRESHOLD: usize = 0x20_0000 + 0x1000 * CONTEXT;
const CLAIM: usize = THRESHOLD + 4;
const SIE_SEIE: usize = 1 << 9;

pub const UART_IRQ: u32 = 10;

static BASE: AtomicUsize = AtomicUsize::new(0);

fn reg(offset: usize) -> *mut u32 {
    ptr::with_exposed_provenance_mut(BASE.load(Ordering::Relaxed) + offset)
}

fn read(offset: usize) -> u32 {
    // SAFETY: `init` set BASE to the PLIC's MMIO block, identity-mapped once paging is on, and
    // nothing reaches the PLIC before `init`.
    unsafe { reg(offset).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: same MMIO block as `read`.
    unsafe { reg(offset).write_volatile(value) }
}

/// # Safety
///
/// `base` must be the address of the PLIC's MMIO block, and the block must be identity-mapped.
pub unsafe fn init(base: usize) {
    BASE.store(base, Ordering::Relaxed);
    // A source only interrupts if its priority is above the threshold; priority 0 means never.
    write(PRIORITY_BASE + 4 * UART_IRQ as usize, 1);
    write(ENABLE, 1 << UART_IRQ);
    write(THRESHOLD, 0);
    // SAFETY: kmain installs stvec before calling this, and trap_handler handles the external interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_SEIE) };
}

pub fn claim() -> Option<NonZeroU32> {
    NonZeroU32::new(read(CLAIM))
}

pub fn complete(irq: NonZeroU32) {
    write(CLAIM, irq.get());
}
