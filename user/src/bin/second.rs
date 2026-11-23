#![no_std]
#![no_main]

use user::{exit, system_call};

const TEXT: &[u8] = b"hello from the second program\n";

/// The program `user` replaces itself with: writes one line and exits with status 0, or 1 if the
/// line was not written whole.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let written = system_call(abi::WRITE, [TEXT.as_ptr().addr(), TEXT.len()]);
    exit((written != TEXT.len() as isize).into())
}
