#![no_std]
#![no_main]

use core::sync::atomic::{AtomicUsize, Ordering};

use user::{Fork, exit, fork, print, yield_now};

const CHILD: &[u8] = b"child wrote 2 and reads 2\n";
const PARENT: &[u8] = b"parent still reads 1\n";

// Not zero, so in `.data`: a `.bss` page not touched before the `fork` would not be shared.
static VALUE: AtomicUsize = AtomicUsize::new(1);

/// Forks. The child writes 2 to `VALUE`, says so when it reads it back, then stores to its own
/// code, where the kernel must end it. The parent waits until it is the only process, so that
/// the child has written, says that it still reads 1, then writes 3 and reads it back: it is the
/// page's last owner by then. Exits with status 0, or 1 if a value is not the expected one, if
/// `fork` fails or if the child's last store returns.
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    match fork() {
        Ok(Fork::Child) => {
            VALUE.store(2, Ordering::Relaxed);
            if VALUE.load(Ordering::Relaxed) != 2 {
                exit(1);
            }
            print(CHILD);
            let code = (_start as *const ()).cast_mut().cast::<u8>();
            // SAFETY: not sound, on purpose: the program may not write its code, and the kernel
            // ends the process at the store.
            unsafe { code.write_volatile(0) };
            exit(1)
        }
        Ok(Fork::Parent { .. }) => {
            while yield_now() {}
            if VALUE.load(Ordering::Relaxed) != 1 {
                exit(1);
            }
            print(PARENT);
            VALUE.store(3, Ordering::Relaxed);
            exit((VALUE.load(Ordering::Relaxed) != 3).into())
        }
        Err(_) => exit(1),
    }
}
