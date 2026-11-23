#![no_std]
#![no_main]

use user::{exit, write};

const TEXT: &[u8] = b"hello from the second program\n";

/// The program `user` replaces itself with: writes one line and exits with status 0, or 1 if the
/// line was not written whole.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    exit((write(TEXT) != Ok(TEXT.len())).into())
}
