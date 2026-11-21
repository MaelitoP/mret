use abi::Error;

use crate::paging::BadAddress;
use crate::scheduler::SCHEDULER;
use crate::test_device::{self, ExitCode};
use crate::trap::TrapFrame;
use crate::uart::{self, println};

const WRITE_BUFFER_SIZE: usize = 256;

impl From<BadAddress> for Error {
    fn from(_: BadAddress) -> Self {
        Self::BadAddress
    }
}

/// Runs the system call whose number is in `a7`, with its arguments from `a0`, and puts its
/// result in `a0`. `yield` and `exit` replace `frame` with the state of the next process.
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

/// Ends the current process with the status in `a0`. When it was the last one, powers off.
fn exit(frame: &mut TrapFrame) {
    let mut scheduler = SCHEDULER.lock();
    println!(
        "process {} exited with status {}",
        scheduler.current_index(),
        frame.a0() as isize
    );
    if scheduler.exit_current(frame).is_err() {
        println!("no process left");
        test_device::power_off(ExitCode::Success);
    }
}
