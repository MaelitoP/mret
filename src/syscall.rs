use abi::Error;
use mretfs::NAME_SIZE;

use crate::filesystem::{self, FILESYSTEM};
use crate::page;
use crate::paging::BadAddress;
use crate::scheduler::SCHEDULER;
use crate::test_device::{self, ExitCode};
use crate::trap::TrapFrame;
use crate::uart::{self, println};
use crate::user;

const WRITE_BUFFER_SIZE: usize = 256;

impl From<BadAddress> for Error {
    fn from(_: BadAddress) -> Self {
        Self::BadAddress
    }
}

impl From<filesystem::Error> for Error {
    fn from(error: filesystem::Error) -> Self {
        match error {
            filesystem::Error::NotFound => Self::NotFound,
            filesystem::Error::Format(_)
            | filesystem::Error::TableOutsideDisk
            | filesystem::Error::FileOutsideDisk
            | filesystem::Error::ReadPastEnd
            | filesystem::Error::Io(_) => Self::Io,
        }
    }
}

impl From<user::Error> for Error {
    fn from(error: user::Error) -> Self {
        match error {
            user::Error::File(error) => error.into(),
            user::Error::Format(_) => Self::NotExecutable,
            user::Error::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// Runs the system call whose number is in `a7`, with its arguments from `a0`, and puts its
/// result in `a0`. `yield` and `exit` replace `frame` with the state of the next process, and an
/// `exec` that succeeds with the first state of the new program.
pub fn handle(frame: &mut TrapFrame) {
    match frame.a7() {
        abi::WRITE => {
            let result = write(frame.a0(), frame.a1());
            return_result(frame, result);
        }
        abi::YIELD => {
            return_result(frame, Ok(0));
            SCHEDULER.lock().switch(frame);
        }
        abi::EXIT => exit(frame),
        abi::EXEC => {
            if let Err(error) = exec(frame) {
                return_result(frame, Err(error));
            }
        }
        _ => return_result(frame, Err(Error::UnknownSystemCall)),
    }
}

/// Puts `result` in `a0`, and prints the error when there is one.
fn return_result(frame: &mut TrapFrame, result: Result<usize, Error>) {
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            println!(
                "process {}: system call {} failed: {error}",
                SCHEDULER.lock().current_index(),
                frame.a7()
            );
            error as isize as usize
        }
    };
    frame.set_a0(value);
}

/// Prints the `length` bytes at user address `pointer`, at most `WRITE_BUFFER_SIZE` of them, and
/// returns how many it printed.
fn write(pointer: usize, length: usize) -> Result<usize, Error> {
    let mut buffer = [0; WRITE_BUFFER_SIZE];
    let bytes = &mut buffer[..length.min(WRITE_BUFFER_SIZE)];
    SCHEDULER.lock().current().read_user(pointer, bytes)?;
    uart::print_bytes(bytes);
    Ok(bytes.len())
}

/// Ends the current process with the status in `a0` and frees its memory. When it was the last
/// one, powers off without freeing it: `satp` still holds its address space.
fn exit(frame: &mut TrapFrame) {
    let mut scheduler = SCHEDULER.lock();
    let index = scheduler.current_index();
    println!("process {index} exited with status {}", frame.a0() as isize);
    let Ok(exited) = scheduler.exit_current(frame) else {
        println!("no process left");
        test_device::power_off(ExitCode::Success);
    };
    drop(scheduler);
    let returned = exited.free(&mut page::ALLOCATOR.lock());
    println!("process {index} {} every page it took", verdict(returned));
}

/// Replaces the program of the current process with the one in the file whose name is the `a1`
/// bytes at user address `a0`, and frees the memory of the old one. `frame` becomes the state the
/// new program starts from, with an empty text.
///
/// # Errors
///
/// `BadAddress` if the name is not readable, `NotFound` if no file has it (a name longer than
/// `NAME_SIZE` is not read), and what the load fails with. The process and `frame` are then
/// unchanged, and every page the new program took was freed.
fn exec(frame: &mut TrapFrame) -> Result<(), Error> {
    let mut buffer = [0; NAME_SIZE];
    let name = buffer.get_mut(..frame.a1()).ok_or(Error::NotFound)?;
    SCHEDULER.lock().current().read_user(frame.a0(), name)?;
    let filesystem = FILESYSTEM.lock().ok_or(Error::NotFound)?;
    let file = filesystem.find(name)?;
    let mut scheduler = SCHEDULER.lock();
    let index = scheduler.current_index();
    let replacement = scheduler
        .current()
        .replacement(&mut page::ALLOCATOR.lock(), &file)?;
    // SAFETY: `replacement` built it from the current process, which `add` or an earlier
    // `replace_current` vouches for.
    let replaced = unsafe { scheduler.replace_current(replacement, frame) };
    drop(scheduler);
    let returned = replaced.free(&mut page::ALLOCATOR.lock());
    println!(
        "process {index} replaced its program and {} every page of the old one",
        verdict(returned)
    );
    Ok(())
}

fn verdict(returned: bool) -> &'static str {
    if returned {
        "returned"
    } else {
        "did not return"
    }
}
