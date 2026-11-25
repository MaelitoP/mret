use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

const SIE_STIE: usize = 1 << 5;

static TICKS_PER_SECOND: AtomicUsize = AtomicUsize::new(0);

/// Records the timer's frequency. Hart 0 calls it once, before the other harts start.
pub fn init(ticks_per_second: usize) {
    TICKS_PER_SECOND.store(ticks_per_second, Ordering::Relaxed);
}

/// Arms this hart's timer and lets it interrupt. Each hart calls it once, after `init`.
pub fn init_hart() {
    arm();
    // SAFETY: scounteren only gates U-mode counter reads. Cleared whole: its reset value is
    // unspecified.
    unsafe { asm!("csrw scounteren, zero") };
    // SAFETY: the hart installed stvec before calling this, and trap_handler handles the timer
    // interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_STIE) };
}

// Writing stimecmp also clears the pending supervisor timer interrupt.
pub fn arm() {
    let ticks_per_second = TICKS_PER_SECOND.load(Ordering::Relaxed);
    let now: usize;
    unsafe {
        asm!("rdtime {}", out(reg) now);
        asm!("csrw stimecmp, {}", in(reg) now + ticks_per_second);
    }
}
