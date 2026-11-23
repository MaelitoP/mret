//! What the user programs share: the system calls and the panic handler.

#![no_std]

use core::arch::asm;
use core::panic::PanicInfo;

use abi::Error;

const PANICKED: usize = 2;

/// Makes the system call `number` and returns what the kernel left in `a0`.
///
/// # Safety
///
/// For `READ`, the `arguments[1]` bytes at `arguments[0]` must be valid for writes, with no
/// reference to them alive but the exclusive one the address comes from, unless the kernel
/// refuses the call.
pub unsafe fn system_call(number: usize, arguments: [usize; 2]) -> isize {
    let result;
    // SAFETY: the kernel only changes a0 and, for `read`, the memory the caller vouches for.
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

/// # Panics
///
/// If `value` is negative and not an error of this ABI: the kernel is from another build.
fn decode_result(value: isize) -> Result<usize, Error> {
    usize::try_from(value).map_err(|_| {
        Error::try_from(value).expect("the kernel and the program are built with the same abi")
    })
}

/// Prints the start of `bytes` on the console and returns how many bytes it printed: all of
/// them, up to 256.
///
/// # Errors
///
/// `BadAddress`, which a slice cannot cause.
pub fn write(bytes: &[u8]) -> Result<usize, Error> {
    // SAFETY: `write` only reads the process's memory.
    decode_result(unsafe {
        system_call(
            abi::WRITE,
            [bytes.as_ptr().expose_provenance(), bytes.len()],
        )
    })
}

/// Moves bytes received on the console to the start of `buffer` and returns how many: 0 when none
/// has arrived yet. It never waits.
///
/// # Errors
///
/// `BadAddress`, which a slice cannot cause.
pub fn read(buffer: &mut [u8]) -> Result<usize, Error> {
    // SAFETY: the kernel writes inside `buffer`, which is borrowed exclusively.
    decode_result(unsafe {
        system_call(
            abi::READ,
            [buffer.as_mut_ptr().expose_provenance(), buffer.len()],
        )
    })
}

/// Gives the processor to the next process.
pub fn yield_now() {
    // SAFETY: `yield` touches no memory of the process.
    unsafe { system_call(abi::YIELD, [0, 0]) };
}

/// Replaces this program with the one in the file `name`. Only returns when it fails, with the
/// reason.
///
/// # Panics
///
/// If the kernel returns anything but an error of this ABI.
pub fn exec(name: &[u8]) -> Error {
    // SAFETY: `exec` only reads the process's memory.
    let result = unsafe { system_call(abi::EXEC, [name.as_ptr().expose_provenance(), name.len()]) };
    Error::try_from(result).expect("exec only returns an error")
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
