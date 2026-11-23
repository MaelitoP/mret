//! What the kernel and a user program agree on: the system call numbers and their errors.

#![no_std]

use core::fmt;

/// `write(pointer, length)`: prints bytes of the process's memory, returns how many.
pub const WRITE: usize = 1;
/// `yield()`: gives the processor to the next process, returns 0.
pub const YIELD: usize = 2;
/// `exit(status)`: ends the process, never returns.
pub const EXIT: usize = 3;
/// `exec(name, length)`: replaces the process's program with the file of that name, and only
/// returns when it fails.
pub const EXEC: usize = 4;
/// Never assigned to a system call.
pub const UNASSIGNED: usize = 0;

/// Why a system call failed. The discriminant is the value `a0` holds on return: negative, so it
/// never reads as a count of bytes.
#[repr(isize)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BadAddress = -1,
    UnknownSystemCall = -2,
    NotFound = -3,
    NotExecutable = -4,
    Io = -5,
    OutOfMemory = -6,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadAddress => "bad address",
            Self::UnknownSystemCall => "unknown system call",
            Self::NotFound => "file not found",
            Self::NotExecutable => "not an executable",
            Self::Io => "input/output error",
            Self::OutOfMemory => "out of memory",
        })
    }
}
