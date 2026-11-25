use core::arch::asm;
use core::cell::UnsafeCell;
use core::hint;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::hart;

const SSTATUS_SIE: usize = 1 << 1;
// No hart has this id: `hart::MAX_HARTS` is far below it.
const UNLOCKED: usize = usize::MAX;

static PANICKING: AtomicBool = AtomicBool::new(false);

/// Makes every later `lock`, on any hart, halt its hart instead of returning. For the panic
/// handler: the other harts stop at the next lock they take or wait for.
pub fn enter_panic() {
    PANICKING.store(true, Ordering::Relaxed);
}

/// A value that code reaches with interrupts masked, one holder at a time. A hart waits, spinning,
/// while another hart holds it.
pub struct SpinLock<T> {
    /// `UNLOCKED`, or the id of the hart that holds the lock.
    owner: AtomicUsize,
    value: UnsafeCell<T>,
}

// SAFETY: `owner` lets one guard exist at a time on any number of harts, so sharing the lock only
// ever moves the value between harts.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            owner: AtomicUsize::new(UNLOCKED),
            value: UnsafeCell::new(value),
        }
    }

    /// Masks interrupts (`sstatus.SIE`), waits until no other hart holds the lock, and gives
    /// access to the value until the guard is dropped, which restores the previous interrupt
    /// state. Once a hart has panicked (`enter_panic`), it halts this hart instead.
    ///
    /// # Panics
    ///
    /// If this hart already holds the lock: the holder cannot run again until this call returns,
    /// so waiting would never end.
    #[track_caller]
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let sstatus: usize;
        // SAFETY: clearing `sstatus.SIE` only masks interrupts.
        unsafe { asm!("csrrci {}, sstatus, {sie}", out(reg) sstatus, sie = const SSTATUS_SIE) };
        let this_hart = hart::id();
        loop {
            if PANICKING.load(Ordering::Relaxed) {
                hart::halt();
            }
            match self.owner.compare_exchange_weak(
                UNLOCKED,
                this_hart,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(owner) => assert_ne!(owner, this_hart, "lock is already held by this hart"),
            }
            hint::spin_loop();
        }
        SpinLockGuard {
            lock: self,
            interrupts_were_enabled: sstatus & SSTATUS_SIE != 0,
            not_send_or_sync: PhantomData,
        }
    }
}

#[must_use = "dropping the guard releases the lock"]
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    interrupts_were_enabled: bool,
    // The guard restores the interrupt state of the hart that took it, and a shared guard would
    // share a `T` that may not be `Sync`.
    not_send_or_sync: PhantomData<*mut ()>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard is the only access to the value while `owner` is set.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard is the only access to the value while `owner` is set.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        // Released before interrupts come back: a handler may take the lock at once.
        self.lock.owner.store(UNLOCKED, Ordering::Release);
        if self.interrupts_were_enabled {
            // SAFETY: interrupts were enabled when the lock was taken, so the code that took it
            // can be interrupted.
            unsafe { asm!("csrsi sstatus, {sie}", sie = const SSTATUS_SIE) };
        }
    }
}
