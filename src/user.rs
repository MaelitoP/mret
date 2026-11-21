use core::ops::Range;
use core::ptr;

use crate::elf::Elf;
use crate::page::{self, PAGE_SIZE};
use crate::paging::{self, AddressSpace, OutOfMemory, Permissions};
use crate::trap::TrapFrame;

pub static PROGRAM: &[u8] = include_bytes!(env!("USER_ELF"));

// The last page of the user range is never mapped: an access that runs past the stack faults.
pub const STACK_TOP: usize = paging::USER_END - PAGE_SIZE;
const STACK_BOTTOM: usize = STACK_TOP - PAGE_SIZE;
/// Where a program's segments may be mapped: the user range below the stack page.
pub const SEGMENT_RANGE: Range<usize> = paging::USER_START..STACK_BOTTOM;

/// Maps the pages of every segment of `program` with the segment's permissions and copies its
/// data into them, maps one stack page below `STACK_TOP`, copies `text` to the top of the stack
/// page, and returns the frame the program starts from: its entry point, the text's address and
/// length in `a0` and `a1`, and the stack pointer below the text.
///
/// # Panics
///
/// If a segment of `program` is outside `SEGMENT_RANGE`, if `space` already maps one of its pages
/// or the stack page, or if `text` is larger than half a page.
pub fn load(
    space: &mut AddressSpace,
    pages: &mut page::Allocator,
    program: &Elf,
    text: &[u8],
) -> Result<TrapFrame, OutOfMemory> {
    assert!(
        text.len() <= PAGE_SIZE / 2,
        "user text is larger than half a page"
    );
    for segment in program.segments() {
        let page_range = segment.page_range();
        assert!(
            SEGMENT_RANGE.start <= page_range.start && page_range.end <= SEGMENT_RANGE.end,
            "segment outside user::SEGMENT_RANGE"
        );
        let mut data = segment.data();
        let mut offset = segment.address() % PAGE_SIZE;
        for vaddr in page_range.step_by(PAGE_SIZE) {
            let page = space.map_user(pages, vaddr, segment.permissions())?;
            let (chunk, rest) = data.split_at(data.len().min(PAGE_SIZE - offset));
            // SAFETY: `page` is a fresh page, and `offset + chunk.len()` is at most its size.
            unsafe {
                ptr::copy_nonoverlapping(chunk.as_ptr(), page.as_ptr().add(offset), chunk.len());
            }
            data = rest;
            offset = 0;
        }
    }
    let stack = space.map_user(pages, STACK_BOTTOM, Permissions::ReadWrite)?;
    let text_offset = PAGE_SIZE - text.len();
    // SAFETY: `stack` is a fresh page with `text.len()` bytes from `text_offset`.
    unsafe {
        ptr::copy_nonoverlapping(text.as_ptr(), stack.as_ptr().add(text_offset), text.len());
    }
    let text_address = STACK_BOTTOM + text_offset;
    // The stack pointer stays 16-byte aligned.
    let stack_pointer = text_address - text_address % 16;
    Ok(TrapFrame::at_entry(
        program.entry(),
        stack_pointer,
        [text_address, text.len()],
    ))
}
