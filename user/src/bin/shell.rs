#![no_std]
#![no_main]

use mretfs::NAME_SIZE;
use user::{exec, exit, read, write, yield_now};

const PROMPT: &[u8] = b"> ";
const EXIT_COMMAND: &[u8] = b"exit";
const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;
const ERASE: &[u8] = &[BACKSPACE, b' ', BACKSPACE];
const CONSOLE_FAILED: usize = 1;

/// Prompts, reads a line and replaces itself with the program in the file of that name: the
/// kernel starts the shell again when that program exits. When there is no such program, says why
/// and prompts again. The line `exit` ends the shell with status 0, and the kernel with it.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let mut line = [0; NAME_SIZE];
    loop {
        print(PROMPT);
        match read_line(&mut line) {
            [] => {}
            EXIT_COMMAND => exit(0),
            name => {
                let error = exec(name);
                print(name);
                print(b": ");
                print(error.as_str().as_bytes());
                print(b"\n");
            }
        }
    }
}

fn print(bytes: &[u8]) {
    if write(bytes) != Ok(bytes.len()) {
        exit(CONSOLE_FAILED);
    }
}

/// Waits for a byte from the console by yielding until one has arrived.
fn read_byte() -> u8 {
    let mut byte = [0];
    loop {
        match read(&mut byte) {
            Ok(0) => yield_now(),
            Ok(_) => return byte[0],
            Err(_) => exit(CONSOLE_FAILED),
        }
    }
}

/// Reads bytes up to Enter into `line`, echoing them, and returns the line without the Enter.
/// Backspace erases the last byte, when there is one. Bytes that are not printable ASCII, and
/// those that do not fit in `line`, are dropped without an echo.
fn read_line(line: &mut [u8]) -> &[u8] {
    let mut length = 0;
    loop {
        match read_byte() {
            // A terminal sends `\r` for Enter, a pipe `\n`.
            b'\r' | b'\n' => {
                print(b"\n");
                return &line[..length];
            }
            BACKSPACE | DELETE if length > 0 => {
                length -= 1;
                print(ERASE);
            }
            byte @ b' '..=b'~' if length < line.len() => {
                line[length] = byte;
                length += 1;
                print(&[byte]);
            }
            _ => {}
        }
    }
}
