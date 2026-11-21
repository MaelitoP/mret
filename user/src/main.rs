#![no_std]
#![no_main]

use core::arch::asm;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicUsize, Ordering};

use abi::Error;

// Must match `ORIGIN` in the kernel's linker.ld, the start of the kernel image: mapped in every
// process, without the U bit.
const KERNEL_IMAGE: usize = 0x8000_0000;
const PANICKED: usize = 2;

// Atomics in statics, which a constant would not be: the ELF needs a `.data` and a `.bss` for the
// kernel to load.
static ROUNDS_LEFT: AtomicUsize = AtomicUsize::new(2);
static UNEXPECTED_RESULTS: AtomicUsize = AtomicUsize::new(0);

fn system_call(number: usize, arguments: [usize; 2]) -> isize {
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

fn exit(status: usize) -> ! {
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

fn check_error(result: isize, error: Error) {
    if result != error as isize {
        UNEXPECTED_RESULTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Enters with the address and the length of its text, which sits at the top of its stack page.
/// Writes the text and yields, twice, then makes four system calls that must fail, and exits with
/// status 0 if each returned its error, 1 if not.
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
    exit((UNEXPECTED_RESULTS.load(Ordering::Relaxed) != 0).into())
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(PANICKED)
}
