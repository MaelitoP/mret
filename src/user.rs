use core::arch::global_asm;
use core::ptr;

use crate::page::{self, PAGE_SIZE};
use crate::paging::{self, AddressSpace, OutOfMemory, Permissions};

pub const ENTRY: usize = paging::USER_START;
const STACK_BOTTOM: usize = ENTRY + PAGE_SIZE;
pub const STACK_TOP: usize = STACK_BOTTOM + PAGE_SIZE;

// Runs at ENTRY, not where it is linked: it must stay position independent.
global_asm!(
    ".pushsection .rodata.user_program",
    ".global user_program_start",
    ".global user_program_end",
    "user_program_start:",
    "li a7, 42",
    "ecall",
    "1:",
    "j 1b",
    "user_program_end:",
    ".popsection",
);

unsafe extern "C" {
    static user_program_start: [u8; 0];
    static user_program_end: [u8; 0];
}

/// Maps one page holding the user program at `ENTRY` and one stack page below `STACK_TOP`.
///
/// # Panics
///
/// If the user program is larger than a page.
pub fn load(space: &mut AddressSpace, pages: &mut page::Allocator) -> Result<(), OutOfMemory> {
    let start = (&raw const user_program_start).addr();
    let len = (&raw const user_program_end).addr() - start;
    assert!(len <= PAGE_SIZE, "user program is larger than a page");
    let code = space.map_user(pages, ENTRY, Permissions::ReadExecute)?;
    space.map_user(pages, STACK_BOTTOM, Permissions::ReadWrite)?;
    // SAFETY: the two symbols bound the program in `.rodata`, and `code` is a fresh page of at
    // least `len` bytes.
    unsafe { ptr::copy_nonoverlapping(ptr::with_exposed_provenance(start), code.as_ptr(), len) };
    Ok(())
}
