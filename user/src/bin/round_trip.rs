#![no_std]
#![no_main]

use core::arch::asm;

use user::{exit, print, yield_now};

const PREFIX: &[u8] = b"benchmark system_call_yield 1 ";
const MAX_DIGITS: usize = usize::MAX.ilog10() as usize + 1;

/// Counts the instructions of one `yield`, from U-mode and back, and prints them as a benchmark
/// line. Exits with status 0, or 1 without the line if another process exists: the count would
/// hold a switch, or that process's instructions.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let before = instret();
    let has_several = yield_now();
    let count = instret() - before;
    if has_several {
        exit(1);
    }
    let mut digits = [0; MAX_DIGITS];
    print(PREFIX);
    print(decimal(count, &mut digits));
    print(b"\n");
    exit(0)
}

fn instret() -> usize {
    let count: usize;
    // Without `nomem`: the system call must stay between the two reads.
    // SAFETY: reads a counter, which traps in a kernel that keeps it closed to U-mode.
    unsafe { asm!("rdinstret {}", out(reg) count, options(nostack, preserves_flags)) };
    count
}

fn decimal(mut value: usize, digits: &mut [u8; MAX_DIGITS]) -> &[u8] {
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            return &digits[start..];
        }
    }
}
