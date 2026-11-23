//! What the user programs share: `system_call`, `exit` and the panic handler.

#![no_std]

use core::arch::asm;
use core::panic::PanicInfo;

const PANICKED: usize = 2;

pub fn system_call(number: usize, arguments: [usize; 2]) -> isize {
    let result;
    // SAFETY: the kernel only changes a0, and reads user memory through checked copies.
    unsafe {
        asm!(
            "ecall",
            in("a7") number,
            inlateout("a0") arguments[0] => result,
            in("a1") arguments[1],
            options(nostack),
        );
    }
    result
}

pub fn exit(status: usize) -> ! {
    // SAFETY: `exit` never returns.
    unsafe {
        asm!(
            "ecall",
            in("a7") abi::EXIT,
            in("a0") status,
            options(noreturn, nostack),
        )
    }
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(PANICKED)
}
