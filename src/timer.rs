use core::arch::asm;

// QEMU virt's timebase-frequency, from its device tree.
const TICKS_PER_SECOND: usize = 10_000_000;
const SIE_STIE: usize = 1 << 5;

pub fn init() {
    arm();
    // SAFETY: kmain installs stvec before calling this, and trap_handler handles the timer interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_STIE) };
}

// Writing stimecmp also clears the pending supervisor timer interrupt.
pub fn arm() {
    let now: usize;
    unsafe {
        asm!("rdtime {}", out(reg) now);
        asm!("csrw stimecmp, {}", in(reg) now + TICKS_PER_SECOND);
    }
}
