#![no_std]
#![no_main]

use user::{Fork, exit, fork, print, read, yield_now};

const WAITING: &[u8] = b"two processes until a key is pressed\n";

/// Forks, so that two processes are ready for as long as the user likes: on a machine with
/// several harts, a second hart takes one of them. The parent says so and exits with status 0
/// once a byte has arrived on the console. The child waits until it is the only process and
/// exits with status 0 too. The program exits with status 1 if `fork` fails, and the parent if
/// `read` does.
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
