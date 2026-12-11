use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

const SIE_STIE: usize = 1 << 5;
const SCOUNTEREN_IR: usize = 1 << 2;
// Closed to U-mode outside the kernel whose program reads the counter.
const SCOUNTEREN_OPEN: usize = if cfg!(feature = "benchmark") {
    SCOUNTEREN_IR
} else {
    0
};

static TICKS_PER_SECOND: AtomicUsize = AtomicUsize::new(0);

/// Records the timer's frequency. Hart 0 calls it once, before the other harts start.
pub fn init(ticks_per_second: usize) {
    TICKS_PER_SECOND.store(ticks_per_second, Ordering::Relaxed);
}

/// Arms this hart's timer and lets it interrupt. Each hart calls it once, after `init`.
pub fn init_hart() {
    arm();
    // SAFETY: `scounteren` only gates U-mode counter reads. Written whole: its reset value is
    // unspecified.
    unsafe { asm!("csrwi scounteren, {open}", open = const SCOUNTEREN_OPEN) };
    // SAFETY: the hart installed `stvec` before calling this, and `trap_handler` handles the
    // timer interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_STIE) };
}

// Writing `stimecmp` also clears the pending supervisor timer interrupt.
pub fn arm() {
    let ticks_per_second = TICKS_PER_SECOND.load(Ordering::Relaxed);
    let now: usize;
    // SAFETY: `_start` opened `time` and `stimecmp` to S-mode, and the write only moves this
    // hart's next timer interrupt.
    unsafe {
        asm!("rdtime {}", out(reg) now);
        asm!("csrw stimecmp, {}", in(reg) now + ticks_per_second);
    }
}
