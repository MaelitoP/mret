#![no_std]
#![no_main]

use core::sync::atomic::{AtomicUsize, Ordering};

use abi::Error;
use user::{exit, system_call};

// Must match `ORIGIN` in the kernel's linker.ld, the start of the kernel image: mapped in every
// process, without the U bit.
const KERNEL_IMAGE: usize = 0x8000_0000;

// Atomics in statics, which a constant would not be: the ELF needs a `.data` and a `.bss` for the
// kernel to load.
static ROUNDS_LEFT: AtomicUsize = AtomicUsize::new(2);
static UNEXPECTED_RESULTS: AtomicUsize = AtomicUsize::new(0);

/// Only returns when it fails.
fn exec(name: &[u8]) -> isize {
    system_call(abi::EXEC, [name.as_ptr().addr(), name.len()])
}

fn check_error(result: isize, error: Error) {
    if result != error as isize {
        UNEXPECTED_RESULTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Enters with the address and the length of its text, which sits at the top of its stack page.
/// Writes the text and yields, twice, then makes nine system calls that must fail. If each
/// returned its error, replaces itself with the program `second`; exits with status 1 if one did
/// not, or if that last `exec` returns.
#[unsafe(no_mangle)]
extern "C" fn _start(text: usize, length: usize) -> ! {
    while ROUNDS_LEFT.load(Ordering::Relaxed) > 0 {
        ROUNDS_LEFT.fetch_sub(1, Ordering::Relaxed);
        system_call(abi::WRITE, [text, length]);
        system_call(abi::YIELD, [0, 0]);
    }
    let stack_top = text + length;
    // From the stack page into the unmapped page above it.
    let past_stack = system_call(abi::WRITE, [stack_top - 8, 16]);
    check_error(past_stack, Error::BadAddress);
    let kernel = system_call(abi::WRITE, [KERNEL_IMAGE, 16]);
    check_error(kernel, Error::BadAddress);
    // Non-canonical (bit 63 set), with the Sv39 index bits of the stack page's last 8 bytes.
    let non_canonical = system_call(abi::WRITE, [(stack_top - 8) | 1 << 63, 8]);
    check_error(non_canonical, Error::BadAddress);
    let unassigned = system_call(abi::UNASSIGNED, [0, 0]);
    check_error(unassigned, Error::UnknownSystemCall);
    check_error(exec(b"missing"), Error::NotFound);
    // Longer than any name, and than any buffer the kernel could copy it into.
    let endless_name = system_call(abi::EXEC, [0, usize::MAX]);
    check_error(endless_name, Error::NotFound);
    check_error(exec(b"hello.txt"), Error::NotExecutable);
    // This program's file cut after its headers.
    check_error(exec(b"truncated"), Error::NotExecutable);
    let unreadable_name = system_call(abi::EXEC, [KERNEL_IMAGE, 4]);
    check_error(unreadable_name, Error::BadAddress);
    if UNEXPECTED_RESULTS.load(Ordering::Relaxed) == 0 {
        exec(b"second");
    }
    exit(1)
}
