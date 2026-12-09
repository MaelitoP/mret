use abi::Error;
use memory::paging::{AccessError, OutOfMemory};
use mretfs::NAME_SIZE;

use crate::benchmark;
use crate::filesystem::{self, FILESYSTEM};
use crate::page;
use crate::process::Freed;
use crate::scheduler::{Next, SCHEDULER};
use crate::test_device::{self, ExitCode};
use crate::trap::TrapFrame;
use crate::uart::{self, println};
use crate::user;

const WRITE_BUFFER_SIZE: usize = 256;
const READ_BUFFER_SIZE: usize = 256;
const SHELL: &str = "shell";

// Functions, not `From`: neither these errors nor `abi::Error` are this crate's.

fn access_error(error: AccessError) -> Error {
    match error {
        AccessError::BadAddress => Error::BadAddress,
        AccessError::OutOfMemory => Error::OutOfMemory,
    }
}

fn out_of_memory(_: OutOfMemory) -> Error {
    Error::OutOfMemory
}

fn filesystem_error(error: filesystem::Error) -> Error {
    match error {
        filesystem::Error::NotFound => Error::NotFound,
        filesystem::Error::Format(_)
        | filesystem::Error::TableOutsideDisk
        | filesystem::Error::FileOutsideDisk
        | filesystem::Error::ReadPastEnd
        | filesystem::Error::Io(_) => Error::Io,
    }
}

impl From<user::Error> for Error {
    fn from(error: user::Error) -> Self {
        match error {
            user::Error::File(error) => filesystem_error(error),
            user::Error::Format(_) => Self::NotExecutable,
            user::Error::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// Runs the system call whose number is in `a7`, with its arguments from `a0`, and puts its
/// result in `a0`. `yield` and `exit` replace `frame` with the state of the next process, and an
/// `exec` that succeeds with the first state of the new program. Only `exit` can leave the hart
/// without a process.
pub fn handle(frame: &mut TrapFrame) -> Next {
    match frame.a7() {
        abi::WRITE => {
            let result = write(frame.a0(), frame.a1());
            return_result(frame, result);
        }
        abi::YIELD => {
            let mut scheduler = SCHEDULER.lock();
            // Written before the switch, which replaces the frame.
            return_result(frame, Ok(scheduler.has_several().into()));
            scheduler.switch(frame);
        }
        abi::EXIT => return exit(frame),
        abi::EXEC => {
            if let Err(error) = exec(frame) {
                return_result(frame, Err(error));
            }
        }
        abi::READ => {
            let result = read(frame.a0(), frame.a1());
            return_result(frame, result);
        }
        abi::FORK => {
            let result = fork(frame);
            return_result(frame, result);
        }
        _ => return_result(frame, Err(Error::UnknownSystemCall)),
    }
    Next::Resume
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
    SCHEDULER
        .lock()
        .current_mut()
        .read_user(&mut page::ALLOCATOR.lock(), pointer, bytes)
        .map_err(access_error)?;
    uart::print_bytes(bytes);
    Ok(bytes.len())
}

/// Moves bytes received on the console to user address `pointer`, at most `length` and at most
/// `READ_BUFFER_SIZE` of them, and returns how many: 0 when none has arrived, since it never
/// waits. Every page of the range is mapped first, with a copy for one shared since a `fork`,
/// so a call that fails takes no byte.
fn read(pointer: usize, length: usize) -> Result<usize, Error> {
    let mut buffer = [0; READ_BUFFER_SIZE];
    let bytes = &mut buffer[..length.min(READ_BUFFER_SIZE)];
    let mut scheduler = SCHEDULER.lock();
    let process = scheduler.current_mut();
    let mut pages = page::ALLOCATOR.lock();
    process
        .prepare_write_user(&mut pages, pointer, bytes.len())
        .map_err(access_error)?;
    let count = uart::read_input(bytes);
    process
        .write_user(&mut pages, pointer, &bytes[..count])
        .map_err(access_error)?;
    Ok(count)
}

/// Creates a process that runs the current one's program from the state in `frame`, with a copy
/// of its memory (`Process::fork`), and returns its number plus one: the new process finds 0 in
/// `a0` when its turn comes. The current process keeps the processor, and an idle hart, if
/// any, is woken to take a ready process.
///
/// # Errors
///
/// `TooManyProcesses` if the scheduler's table is full, checked before anything is built, and
/// `OutOfMemory` if no page is left for the new process's page tables.
fn fork(frame: &TrapFrame) -> Result<usize, Error> {
    let mut scheduler = SCHEDULER.lock();
    if scheduler.is_full() {
        return Err(Error::TooManyProcesses);
    }
    let child = scheduler
        .current_mut()
        .fork(&mut page::ALLOCATOR.lock(), frame)
        .map_err(out_of_memory)?;
    // SAFETY: `fork` built it from the current process, which `add` or `replace_current`
    // vouches for.
    let child_number = unsafe { scheduler.add(child) };
    println!(
        "process {} forked process {child_number}",
        scheduler.current_index()
    );
    scheduler.wake_idle_harts();
    Ok(child_number + 1)
}

/// Ends the current process with the status in `a0`, as `end_current` does.
fn exit(frame: &mut TrapFrame) -> Next {
    println!(
        "process {} exited with status {}",
        SCHEDULER.lock().current_index(),
        frame.a0() as isize
    );
    end_current(frame)
}

/// Ends this hart's process and frees its memory: `frame` becomes the state of the next ready
/// one, or the hart is left without a process when the others all run on other harts. The last
/// process is replaced with the shell instead, unless it is the shell, the kernel is the
/// benchmark's, where a shell would wait for input for ever, or the shell cannot be loaded: the
/// kernel then powers off without freeing it, since `satp` still holds its address space.
pub fn end_current(frame: &mut TrapFrame) -> Next {
    let mut scheduler = SCHEDULER.lock();
    let index = scheduler.current_index();
    let Ok((exited, next)) = scheduler.exit_current(frame) else {
        let is_shell = scheduler.current().is_shell();
        drop(scheduler);
        if !is_shell && !cfg!(feature = "benchmark") {
            println!("no process left, starting {SHELL}");
            let Err(error) = replace_program(SHELL.as_bytes(), frame) else {
                if cfg!(feature = "boot-instructions") {
                    benchmark::report_boot_instructions();
                }
                return Next::Resume;
            };
            println!("{SHELL}: {error}");
        }
        println!("no process left");
        test_device::power_off(ExitCode::Success);
    };
    let freed = exited.free(&mut page::ALLOCATOR.lock());
    println!(
        "process {index} {} every page it took{}",
        verdict(freed),
        shared_suffix(freed)
    );
    // Not before: a process on another hart that waits for this one to be gone must not print
    // ahead of this line.
    drop(scheduler);
    next
}

/// Replaces the program of the current process with the one in the file whose name is the `a1`
/// bytes at user address `a0`, as `replace_program` does.
///
/// # Errors
///
/// `BadAddress` if the name is not readable, `OutOfMemory` if it is on a page not touched yet
/// and no page is left, `NotFound` if it is longer than `NAME_SIZE`, without reading it, and what
/// `replace_program` fails with.
fn exec(frame: &mut TrapFrame) -> Result<(), Error> {
    let mut buffer = [0; NAME_SIZE];
    let name = buffer.get_mut(..frame.a1()).ok_or(Error::NotFound)?;
    SCHEDULER
        .lock()
        .current_mut()
        .read_user(&mut page::ALLOCATOR.lock(), frame.a0(), name)
        .map_err(access_error)?;
    replace_program(name, frame)
}

/// Replaces the program of the current process with the one in the file `name`, and frees the
/// memory of the old one. `frame` becomes the state the new program starts from, with an empty
/// text.
///
/// # Errors
///
/// `NotFound` if no file has the name, and what the load fails with. The process and `frame` are
/// then unchanged, and every page the new program took was freed.
fn replace_program(name: &[u8], frame: &mut TrapFrame) -> Result<(), Error> {
    let filesystem = FILESYSTEM.lock().ok_or(Error::NotFound)?;
    let file = filesystem.find(name).map_err(filesystem_error)?;
    let mut scheduler = SCHEDULER.lock();
    let index = scheduler.current_index();
    let replacement = scheduler.current().replacement(
        &mut page::ALLOCATOR.lock(),
        &file,
        name == SHELL.as_bytes(),
    )?;
    // SAFETY: `replacement` built it from the current process, which `add` or an earlier
    // `replace_current` vouches for.
    let replaced = unsafe { scheduler.replace_current(replacement, frame) };
    drop(scheduler);
    let freed = replaced.free(&mut page::ALLOCATOR.lock());
    println!(
        "process {index} replaced its program and {} every page of the old one{}",
        verdict(freed),
        shared_suffix(freed)
    );
    Ok(())
}

fn verdict(freed: Freed) -> &'static str {
    match freed {
        Freed::All | Freed::AllButShared => "returned",
        Freed::Miscounted => "did not return",
    }
}

fn shared_suffix(freed: Freed) -> &'static str {
    match freed {
        Freed::All | Freed::Miscounted => "",
        Freed::AllButShared => " but the ones still shared",
    }
}
