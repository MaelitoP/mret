use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

const SIE_STIE: usize = 1 << 5;

static TICKS_PER_SECOND: AtomicUsize = AtomicUsize::new(0);

pub fn init(ticks_per_second: usize) {
    TICKS_PER_SECOND.store(ticks_per_second, Ordering::Relaxed);
    arm();
    // SAFETY: scounteren only gates U-mode counter reads. Cleared whole: its reset value is
    // unspecified.
    unsafe { asm!("csrw scounteren, zero") };
    // SAFETY: kmain installs stvec before calling this, and trap_handler handles the timer interrupt.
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
