#![no_std]
#![no_main]

use user::{Fork, exit, fork, print, read, yield_now};

const WAITING: &[u8] = b"two processes until a key is pressed\n";

/// Keeps two processes ready until a byte arrives on the console: on a machine with several
/// harts, a second hart takes one of them.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    match fork() {
        Ok(Fork::Child) => {
            while yield_now() {}
            exit(0)
        }
        Ok(Fork::Parent { .. }) => {
            print(WAITING);
            let mut key = [0];
            loop {
                match read(&mut key) {
                    Ok(0) => {
                        yield_now();
                    }
                    Ok(_) => exit(0),
                    Err(_) => exit(1),
                }
            }
        }
        Err(_) => exit(1),
    }
}
