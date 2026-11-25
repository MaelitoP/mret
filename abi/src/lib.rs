//! What the kernel and a user program agree on: the system call numbers and their errors.

#![no_std]

use core::fmt;

/// `write(pointer, length)`: prints bytes of the process's memory, returns how many.
pub const WRITE: usize = 1;
/// `yield()`: gives the processor to the next ready process. Returns 1 while another process
/// exists, whether or not it got the processor, 0 when the caller is the only one.
pub const YIELD: usize = 2;
/// `exit(status)`: ends the process, never returns.
pub const EXIT: usize = 3;
/// `exec(name, length)`: replaces the process's program with the file of that name, and only
/// returns when it fails.
pub const EXEC: usize = 4;
/// `read(pointer, length)`: moves bytes received on the console into the process's memory and
/// returns how many, 0 when none has arrived yet. It never waits.
pub const READ: usize = 5;
/// `fork()`: creates a process that runs the same program with a copy of the caller's memory, at
/// the same point. Returns the new process's number plus one in the caller, and 0 in the new
/// process.
pub const FORK: usize = 6;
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
    TooManyProcesses = -7,
}

impl Error {
    const ALL: [Self; 7] = [
        Self::BadAddress,
        Self::UnknownSystemCall,
        Self::NotFound,
        Self::NotExecutable,
        Self::Io,
        Self::OutOfMemory,
        Self::TooManyProcesses,
    ];

    /// The message `Display` prints.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BadAddress => "bad address",
            Self::UnknownSystemCall => "unknown system call",
            Self::NotFound => "file not found",
            Self::NotExecutable => "not an executable",
            Self::Io => "input/output error",
            Self::OutOfMemory => "out of memory",
            Self::TooManyProcesses => "too many processes",
        }
    }
}

/// Decodes the value a failed system call left in `a0`. The error is the value itself, when no
/// `Error` has it as its discriminant.
impl TryFrom<isize> for Error {
    type Error = isize;

    fn try_from(value: isize) -> Result<Self, isize> {
        Self::ALL
            .into_iter()
            .find(|&error| error as isize == value)
            .ok_or(value)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
