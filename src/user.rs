use core::arch::global_asm;
use core::ptr;

use crate::page::{self, PAGE_SIZE};
use crate::paging::{self, AddressSpace, OutOfMemory, Permissions};
use crate::syscall;
use crate::trap::TrapFrame;

pub const ENTRY: usize = paging::USER_START;
const STACK_BOTTOM: usize = ENTRY + PAGE_SIZE;
pub const STACK_TOP: usize = STACK_BOTTOM + PAGE_SIZE;
// Must match `ORIGIN` in linker.ld, the start of the kernel image: mapped in every process,
// without the U bit.
const KERNEL_IMAGE: usize = 0x8000_0000;
// Non-canonical (bit 63 set), with the Sv39 index bits of the stack page's last 8 bytes.
const NON_CANONICAL: usize = (STACK_TOP - 8) | 1 << 63;

// Runs at ENTRY, not where it is linked: it must stay position independent.
// Enters with the address of its text in a0 and the text's length in a1. Writes the text and
// yields, twice, then makes four system calls that must fail, and exits with status 0 if each
// returned its error, 1 if not.
global_asm!(
    ".pushsection .rodata.user_program",
    ".global user_program_start",
    ".global user_program_end",
    "user_program_start:",
    "mv s1, a0",
    "mv s2, a1",
    "li s3, 2",
    "1:",
    "mv a0, s1",
    "mv a1, s2",
    "li a7, {sys_write}",
    "ecall",
    "li a7, {sys_yield}",
    "ecall",
    "addi s3, s3, -1",
    "bnez s3, 1b",
    "li s4, 1",
    // From the stack page into the unmapped page above it.
    "li a0, {stack_top} - 8",
    "li a1, 16",
    "li a7, {sys_write}",
    "ecall",
    "li t0, {bad_address}",
    "bne a0, t0, 2f",
    "li a0, {kernel_image}",
    "li a1, 16",
    "li a7, {sys_write}",
    "ecall",
    "bne a0, t0, 2f",
    "li a0, {non_canonical}",
    "li a1, 8",
    "li a7, {sys_write}",
    "ecall",
    "bne a0, t0, 2f",
    "li a7, {unassigned}",
    "ecall",
    "li t0, {unknown_system_call}",
    "bne a0, t0, 2f",
    "li s4, 0",
    "2:",
    "mv a0, s4",
    "li a7, {sys_exit}",
    "ecall",
    "user_program_end:",
    ".popsection",
    sys_write = const syscall::WRITE,
    sys_yield = const syscall::YIELD,
    sys_exit = const syscall::EXIT,
    unassigned = const syscall::UNASSIGNED,
    bad_address = const syscall::Error::BadAddress as isize,
    unknown_system_call = const syscall::Error::UnknownSystemCall as isize,
    stack_top = const STACK_TOP,
    kernel_image = const KERNEL_IMAGE,
    non_canonical = const NON_CANONICAL,
);

unsafe extern "C" {
    static user_program_start: [u8; 0];
    static user_program_end: [u8; 0];
}

/// Maps one page holding the user program at `ENTRY` and one stack page below `STACK_TOP`, copies
/// `text` to the top of the stack page, and returns the frame the program starts from: the text's
/// address and length in `a0` and `a1`, and the stack pointer below the text.
///
/// # Panics
///
/// If the user program is larger than a page, or if `text` is larger than half a page.
pub fn load(
    space: &mut AddressSpace,
    pages: &mut page::Allocator,
    text: &[u8],
) -> Result<TrapFrame, OutOfMemory> {
    let start = (&raw const user_program_start).addr();
    let len = (&raw const user_program_end).addr() - start;
    assert!(len <= PAGE_SIZE, "user program is larger than a page");
    assert!(
        text.len() <= PAGE_SIZE / 2,
        "user text is larger than half a page"
    );
    let code = space.map_user(pages, ENTRY, Permissions::ReadExecute)?;
    let stack = space.map_user(pages, STACK_BOTTOM, Permissions::ReadWrite)?;
    let text_offset = PAGE_SIZE - text.len();
    // SAFETY: the two symbols bound the program in `.rodata`, `code` is a fresh page of at least
    // `len` bytes, and `stack` a fresh page with `text.len()` bytes from `text_offset`.
    unsafe {
        ptr::copy_nonoverlapping(ptr::with_exposed_provenance(start), code.as_ptr(), len);
        ptr::copy_nonoverlapping(text.as_ptr(), stack.as_ptr().add(text_offset), text.len());
    }
    let text_address = STACK_BOTTOM + text_offset;
    // The stack pointer stays 16-byte aligned.
    let stack_pointer = text_address - text_address % 16;
    Ok(TrapFrame::at_entry(
        ENTRY,
        stack_pointer,
        [text_address, text.len()],
    ))
}
