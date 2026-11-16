use core::arch::asm;
use core::num::NonZeroU32;
use core::ops::Range;
use core::ptr;

const BASE: usize = 0x0c00_0000;
pub const MMIO: Range<usize> = BASE..BASE + 0x60_0000;
// QEMU virt gives hart 0 two PLIC contexts: 0 is M-mode, 1 is S-mode.
const CONTEXT: usize = 1;
const PRIORITY_BASE: usize = 0;
const ENABLE: usize = 0x2000 + 0x80 * CONTEXT;
const THRESHOLD: usize = 0x20_0000 + 0x1000 * CONTEXT;
const CLAIM: usize = THRESHOLD + 4;
const SIE_SEIE: usize = 1 << 9;

pub const UART_IRQ: u32 = 10;

fn reg(offset: usize) -> *mut u32 {
    ptr::with_exposed_provenance_mut(BASE + offset)
}

fn read(offset: usize) -> u32 {
    // SAFETY: BASE is the PLIC MMIO block of QEMU's virt machine, identity-mapped once paging is on.
    unsafe { reg(offset).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: same MMIO block as `read`.
    unsafe { reg(offset).write_volatile(value) }
}

pub fn init() {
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
