#![no_std]
#![no_main]

use core::arch::asm;
use core::slice;
use core::sync::atomic::{AtomicUsize, Ordering};

use abi::Error;
use user::{exec, exit, system_call, write, yield_now};

// Where the kernel image is linked (`ORIGIN` of `DIRECT_MAP` in the kernel's linker.ld): refused
// as every address outside the lower half is.
const KERNEL_IMAGE: usize = 0xffff_ffc0_8000_0000;

// Atomics in statics, which a constant would not be: the ELF needs a `.data` and a `.bss` for the
// kernel to load.
static ROUNDS_LEFT: AtomicUsize = AtomicUsize::new(2);
static UNEXPECTED_RESULTS: AtomicUsize = AtomicUsize::new(0);

fn check(passed: bool) {
    if !passed {
        UNEXPECTED_RESULTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Enters with the address and the length of its text, which sits at the top of its stack page.
/// Writes the text and yields, twice, then makes eleven system calls that must fail. If each
/// returned its error, replaces itself with the program `second`; exits with status 1 if one did
/// not, or if that last `exec` returns.
#[unsafe(no_mangle)]
extern "C" fn _start(text: *const u8, length: usize) -> ! {
    // No hart has this id: the kernel, which keeps its hart's id in tp, panics at the next trap
    // if it takes this value for its own.
    // SAFETY: nothing in this program reads tp.
    unsafe { asm!("li tp, -1", options(nomem, nostack)) };
    // SAFETY: the kernel passes the address and the length of the text it copied to this
    // process's stack page, which nothing writes.
    let text = unsafe { slice::from_raw_parts(text, length) };
    while ROUNDS_LEFT.load(Ordering::Relaxed) > 0 {
        ROUNDS_LEFT.fetch_sub(1, Ordering::Relaxed);
        check(write(text) == Ok(text.len()));
        yield_now();
    }
    let stack_top = text.as_ptr_range().end.addr();
    let code = (_start as *const ()).addr();
    // SAFETY: none of these calls writes this program's memory: `write` and `exec` only read
    // it, and the kernel must refuse both `read`s, whose ranges are not writable to their end.
    unsafe {
        // From the stack page into the unmapped page above it.
        let past_stack = system_call(abi::WRITE, [stack_top - 8, 16]);
        check(past_stack == Error::BadAddress as isize);
        let kernel = system_call(abi::WRITE, [KERNEL_IMAGE, 16]);
        check(kernel == Error::BadAddress as isize);
        // Non-canonical (bit 63 set), with the Sv39 index bits of the stack page's last 8 bytes.
        let non_canonical = system_call(abi::WRITE, [(stack_top - 8) | 1 << 63, 8]);
        check(non_canonical == Error::BadAddress as isize);
        let unassigned = system_call(abi::UNASSIGNED, [0, 0]);
        check(unassigned == Error::UnknownSystemCall as isize);
        // Longer than any name, and than any buffer the kernel could copy it into.
        let endless_name = system_call(abi::EXEC, [0, usize::MAX]);
        check(endless_name == Error::NotFound as isize);
        let unreadable_name = system_call(abi::EXEC, [KERNEL_IMAGE, 4]);
        check(unreadable_name == Error::BadAddress as isize);
        // A page the program can read and not write.
        let into_code = system_call(abi::READ, [code, 16]);
        check(into_code == Error::BadAddress as isize);
        // From the stack page into the unmapped page above it, with nothing to read.
        let read_past_stack = system_call(abi::READ, [stack_top - 8, 16]);
        check(read_past_stack == Error::BadAddress as isize);
    }
    check(exec(b"missing") == Error::NotFound);
    check(exec(b"hello.txt") == Error::NotExecutable);
    // This program's file cut after its headers.
    check(exec(b"truncated") == Error::NotExecutable);
    if UNEXPECTED_RESULTS.load(Ordering::Relaxed) == 0 {
        exec(b"second");
    }
    exit(1)
}
