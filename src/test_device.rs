use core::hint;
use core::ops::Range;
use core::ptr;

const BASE: usize = 0x10_0000;
pub const MMIO: Range<usize> = BASE..BASE + 0x1000;
const FINISHER_PASS: u32 = 0x5555;
const FINISHER_FAIL: u32 = 0x3333;
const EXIT_CODE_SHIFT: u32 = 16;

pub enum ExitCode {
    Success,
    Failure,
}

/// Powers QEMU off. QEMU exits with status 0 for `Success` and 1 for `Failure`.
///
/// Call it with interrupts masked: the hart keeps running for a while after the write, and a trap
/// taken then could still print.
pub fn power_off(code: ExitCode) -> ! {
    let value = match code {
        ExitCode::Success => FINISHER_PASS,
        ExitCode::Failure => FINISHER_FAIL | 1 << EXIT_CODE_SHIFT,
    };
    // SAFETY: BASE is the test device of QEMU's virt machine, identity-mapped once paging is on.
    unsafe { ptr::with_exposed_provenance_mut::<u32>(BASE).write_volatile(value) };
    // QEMU only records a shutdown request, so the write returns.
    loop {
        hint::spin_loop();
    }
}
