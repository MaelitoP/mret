use core::hint;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

const FINISHER_PASS: u32 = 0x5555;
const FINISHER_FAIL: u32 = 0x3333;
const EXIT_CODE_SHIFT: u32 = 16;

/// 0 until `init`: no device is at address 0.
static BASE: AtomicUsize = AtomicUsize::new(0);

pub enum ExitCode {
    Success,
    Failure,
}

/// # Safety
///
/// `base` must be the address of the test device, and its register must be identity-mapped once
/// paging is on.
pub unsafe fn init(base: usize) {
    BASE.store(base, Ordering::Relaxed);
}

/// Powers QEMU off. QEMU exits with status 0 for `Success` and 1 for `Failure`. Before `init`
/// there is no device to write to, and the hart only spins.
///
/// Call it with interrupts masked: the hart keeps running for a while after the write, and a trap
/// taken then could still print.
pub fn power_off(code: ExitCode) -> ! {
    let value = match code {
        ExitCode::Success => FINISHER_PASS,
        ExitCode::Failure => FINISHER_FAIL | 1 << EXIT_CODE_SHIFT,
    };
    let base = BASE.load(Ordering::Relaxed);
    if base != 0 {
        // SAFETY: `init` set BASE to the test device, identity-mapped once paging is on.
        unsafe { ptr::with_exposed_provenance_mut::<u32>(base).write_volatile(value) };
    }
    // QEMU only records a shutdown request, so the write returns.
    loop {
        hint::spin_loop();
    }
}
