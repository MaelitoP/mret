use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

const SIE_STIE: usize = 1 << 5;
const SCOUNTEREN_TM: usize = 1 << 1;

static TICKS_PER_SECOND: AtomicUsize = AtomicUsize::new(0);

pub fn init(ticks_per_second: usize) {
    TICKS_PER_SECOND.store(ticks_per_second, Ordering::Relaxed);
    arm();
    // SAFETY: scounteren only gates U-mode counter reads. Written whole: its reset value is
    // unspecified.
    unsafe { asm!("csrw scounteren, {}", in(reg) SCOUNTEREN_TM) };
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
