#![no_std]
#![no_main]

use core::hint::black_box;

use abi::Error;
use user::{exit, system_call, write};

const PAGE_SIZE: usize = 4096;
// Must match `STACK_PAGE_COUNT` in the kernel's src/user.rs.
const STACK_PAGE_COUNT: usize = 16;
const ARRAY_PAGE_COUNT: usize = 3;
const GREW: &[u8] = b"touched its stack below the first page\n";
const LOWEST: &[u8] = b"touched the lowest page of its stack\n";

fn print(text: &[u8]) {
    if write(text) != Ok(text.len()) {
        exit(1);
    }
}

/// Enters with the top of its stack in `stack_top`: started by `exec`, its text is empty and
/// sits there. Shows the pages of its stack that the kernel allocates at their first touch, then
/// the limit of the stack, where the kernel must end it:
///
/// - an `exec` whose name is one byte of a stack page not touched yet, which the kernel must
///   read, as zero, and not find;
/// - an array of `ARRAY_PAGE_COUNT` pages, below the only page the kernel mapped, written and
///   read back;
/// - a store to the lowest page of the stack, then one to the page below it, which is not the
///   program's.
///
/// Exits with status 1 if a result is not the expected one or if the last store returns.
#[unsafe(no_mangle)]
extern "C" fn _start(stack_top: *mut u8, _: usize) -> ! {
    let untouched = stack_top.addr() - STACK_PAGE_COUNT / 2 * PAGE_SIZE;
    // SAFETY: `exec` only reads the process's memory.
    let name_on_untouched_page = unsafe { system_call(abi::EXEC, [untouched, 1]) };
    if name_on_untouched_page != Error::NotFound as isize {
        exit(1);
    }
    let mut array = [0u8; ARRAY_PAGE_COUNT * PAGE_SIZE];
    for page in 0..ARRAY_PAGE_COUNT {
        black_box(&mut array)[page * PAGE_SIZE] = page as u8 + 1;
    }
    let sum: usize = (0..ARRAY_PAGE_COUNT)
        .map(|page| usize::from(black_box(&array)[page * PAGE_SIZE]))
        .sum();
    if sum != (1..=ARRAY_PAGE_COUNT).sum() {
        exit(1);
    }
    print(GREW);
    let lowest = stack_top.wrapping_sub(STACK_PAGE_COUNT * PAGE_SIZE);
    // SAFETY: the lowest byte of the stack, far below what this function uses of it.
    unsafe { lowest.write_volatile(1) };
    print(LOWEST);
    // SAFETY: not sound, on purpose: the byte under the stack is not this program's, and the
    // kernel ends the process at the store.
    unsafe { lowest.wrapping_sub(1).write_volatile(1) };
    exit(1)
}
