use core::arch::asm;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

const SSTATUS_SIE: usize = 1 << 1;

/// A value that code reaches with interrupts masked, one holder at a time. It never waits:
/// locking it while it is held panics.
pub struct InterruptLock<T> {
    held: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `held` lets one guard exist at a time on any number of harts, so sharing the lock only
// ever moves the value between harts.
unsafe impl<T: Send> Sync for InterruptLock<T> {}

impl<T> InterruptLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            held: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Masks interrupts (`sstatus.SIE`) and gives access to the value until the guard is dropped,
    /// which restores the previous interrupt state.
    ///
    /// # Panics
    ///
    /// If the lock is already held. On one hart the holder cannot run again until this call
    /// returns, so waiting would never end.
    #[track_caller]
    pub fn lock(&self) -> InterruptLockGuard<'_, T> {
        let sstatus: usize;
        // SAFETY: clearing `sstatus.SIE` only masks interrupts.
        unsafe { asm!("csrrci {}, sstatus, {sie}", out(reg) sstatus, sie = const SSTATUS_SIE) };
        assert!(
            !self.held.swap(true, Ordering::Acquire),
            "interrupt lock is already held"
        );
        InterruptLockGuard {
            lock: self,
            interrupts_were_enabled: sstatus & SSTATUS_SIE != 0,
            not_send_or_sync: PhantomData,
        }
    }
}

#[must_use = "dropping the guard releases the lock"]
pub struct InterruptLockGuard<'a, T> {
    lock: &'a InterruptLock<T>,
    interrupts_were_enabled: bool,
    // The guard restores the interrupt state of the hart that took it, and a shared guard would
    // share a `T` that may not be `Sync`.
    not_send_or_sync: PhantomData<*mut ()>,
}

impl<T> Deref for InterruptLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the guard is the only access to the value while `held` is set.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for InterruptLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard is the only access to the value while `held` is set.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for InterruptLockGuard<'_, T> {
    fn drop(&mut self) {
        // Released before interrupts come back: a handler may take the lock at once.
        self.lock.held.store(false, Ordering::Release);
        if self.interrupts_were_enabled {
            // SAFETY: interrupts were enabled when the lock was taken, so the code that took it
            // can be interrupted.
            unsafe { asm!("csrsi sstatus, {sie}", sie = const SSTATUS_SIE) };
        }
    }
}
