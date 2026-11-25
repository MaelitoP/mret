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
/// `BadAddress`, which a slice cannot cause, and `OutOfMemory` if `bytes` is on a page not touched
/// yet and no page is left.
pub fn write(bytes: &[u8]) -> Result<usize, Error> {
    // SAFETY: `write` only reads the process's memory.
    decode_result(unsafe {
        system_call(
            abi::WRITE,
            [bytes.as_ptr().expose_provenance(), bytes.len()],
        )
    })
}

/// Prints `bytes` on the console, and exits with status 1 if they were not all printed.
pub fn print(bytes: &[u8]) {
    if write(bytes) != Ok(bytes.len()) {
        exit(1);
    }
}

/// Moves bytes received on the console to the start of `buffer` and returns how many: 0 when none
/// has arrived yet. It never waits.
///
/// # Errors
///
/// `BadAddress`, which a slice cannot cause, and `OutOfMemory` if `buffer` is on a page not
/// touched yet, or shared since a `fork`, and no page is left.
pub fn read(buffer: &mut [u8]) -> Result<usize, Error> {
    // SAFETY: the kernel writes inside `buffer`, which is borrowed exclusively.
    decode_result(unsafe {
        system_call(
            abi::READ,
            [buffer.as_mut_ptr().expose_provenance(), buffer.len()],
        )
    })
}

/// Gives the processor to the next ready process, and returns whether another process exists,
/// which may be running on another hart: `false` when this process is the only one.
pub fn yield_now() -> bool {
    // SAFETY: `yield` touches no memory of the process.
    unsafe { system_call(abi::YIELD, [0, 0]) != 0 }
}

/// Which of the two processes a `fork` returned in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fork {
    /// The process that called `fork`, with the number of the one it created.
    Parent { child: usize },
    /// The process `fork` created.
    Child,
}

/// Creates a process that runs this program from this point, with a copy of this process's
/// memory: what either writes from now on, the other does not see.
///
/// # Errors
///
/// `TooManyProcesses` if the kernel's table is full, `OutOfMemory` if no page is left for the new
/// process's page tables.
pub fn fork() -> Result<Fork, Error> {
    // SAFETY: `fork` leaves this process's memory as it is, and gives the new one its copy.
    let result = decode_result(unsafe { system_call(abi::FORK, [0, 0]) })?;
    Ok(result
        .checked_sub(1)
        .map_or(Fork::Child, |child| Fork::Parent { child }))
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
