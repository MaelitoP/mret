use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::hart;

const SIE_SSIE: usize = 1 << 1;
const SIP_SSIP: usize = 1 << 1;
// An ACLINT SSWI is one 32-bit `setssip` register per hart.
const SETSSIP_SIZE: usize = 4;

/// 0 until `init`, and for good on a machine without an SSWI: no device is at address 0.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Records the SSWI's address. Hart 0 calls it once, before the other harts start.
///
/// # Safety
///
/// `base` must be the address of the SSWI's MMIO block, identity-mapped, on a machine whose
/// harts are numbered from 0 and have a `setssip` register each.
pub unsafe fn init(base: usize) {
    BASE.store(base, Ordering::Relaxed);
}

/// Lets the supervisor software interrupt end this hart's `wfi` and interrupt it in U-mode. Each
/// hart calls it once.
pub fn init_hart() {
    // SAFETY: the hart installed stvec before calling this, and trap_handler handles the software
    // interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_SSIE) };
}

/// Raises the supervisor software interrupt of `hart`, which stays pending until that hart calls
/// `clear_pending`. Does nothing on a machine without an SSWI.
///
/// # Panics
///
/// If `hart` is not online: it is not below `hart::online_count()`.
pub fn raise(hart: usize) {
    assert!(hart < hart::online_count(), "hart {hart} is not online");
    let base = BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let setssip = ptr::with_exposed_provenance_mut::<u32>(base + SETSSIP_SIZE * hart);
    // SAFETY: `init` was given a register for each hart of the machine, and an online hart is
    // one of them.
    unsafe { setssip.write_volatile(1) };
}

/// Clears this hart's pending supervisor software interrupt.
pub fn clear_pending() {
    // SAFETY: clearing `sip.SSIP` only withdraws an interrupt that carries no data.
    unsafe { asm!("csrc sip, {}", in(reg) SIP_SSIP) };
}
