use core::fmt;
use core::ops::Range;
use core::ptr;
use core::slice;
use core::sync::atomic::{self, Ordering};

use crate::elf::{self, Elf};
use crate::filesystem::{self, File};
use crate::page::{self, PAGE_SIZE};
use crate::paging::{self, AddressSpace, OutOfMemory, Permissions};

// A region per segment, and the stack's.
const _: () = assert!(elf::MAX_SEGMENTS < paging::MAX_REGIONS);
use crate::trap::TrapFrame;

// The last page of the user range is never mapped: an access that runs past the stack faults.
const STACK_TOP: usize = paging::USER_END - PAGE_SIZE;
const STACK_PAGE_COUNT: usize = 16;
/// The lowest address the stack may grow down to.
const STACK_LIMIT: usize = STACK_TOP - STACK_PAGE_COUNT * PAGE_SIZE;
const FIRST_STACK_PAGE: usize = STACK_TOP - PAGE_SIZE;
/// Where a program's segments may be mapped: the user range below the stack, less one page that
/// is never mapped, so that a stack that grows past its limit faults.
const SEGMENT_RANGE: Range<usize> = paging::USER_START..STACK_LIMIT - PAGE_SIZE;

#[derive(Debug)]
pub enum Error {
    File(filesystem::Error),
    Format(elf::Error),
    OutOfMemory,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(f, "{error}"),
            Self::Format(error) => write!(f, "{error}"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

impl From<filesystem::Error> for Error {
    fn from(error: filesystem::Error) -> Self {
        Self::File(error)
    }
}

impl From<elf::Error> for Error {
    fn from(error: elf::Error) -> Self {
        Self::Format(error)
    }
}

impl From<OutOfMemory> for Error {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}

/// Reads the program in `file`, an ELF executable that is not trusted, and checks it with
/// `Elf::parse` before it maps anything. Then records every segment as a region of `space`, maps
/// its pages with the segment's permissions and reads the segment's bytes from the file into them,
/// except the pages of a writable segment that hold no byte of the file: those are allocated when
/// the program first touches them. The stack is a region of `STACK_PAGE_COUNT` pages below
/// `STACK_TOP`, of which only the first is mapped. Copies `text` to the top of that page, and
/// returns the frame the program starts from: its entry point, the text's address and length in
/// `a0` and `a1`, and the stack pointer below the text.
///
/// It waits for the disk as `virtio_block::read_sector` does, with `pages` borrowed all along.
///
/// # Errors
///
/// If the file cannot be read, is not an executable `Elf::parse` accepts inside `SEGMENT_RANGE`,
/// or if `pages` runs out. `space` may then hold part of the program: the caller frees it.
///
/// # Panics
///
/// If `space` already maps one of the program's pages or the first stack page, if it has too few
/// free region slots for the segments and the stack, or if `text` is larger than half a page.
pub fn load(
    space: &mut AddressSpace,
    pages: &mut page::Allocator,
    file: &File,
    text: &[u8],
) -> Result<TrapFrame, Error> {
    assert!(
        text.len() <= PAGE_SIZE / 2,
        "user text is larger than half a page"
    );
    let mut prefix = [0; elf::PREFIX_SIZE];
    let prefix_size = file.size().min(elf::PREFIX_SIZE as u64) as usize;
    let prefix = &mut prefix[..prefix_size];
    file.read_exact_at(prefix, 0)?;
    let program = Elf::parse(prefix, file.size(), SEGMENT_RANGE)?;
    for segment in program.segments() {
        let data = segment.data_range();
        let permissions = segment.permissions();
        space.add_region(segment.page_range(), permissions);
        for vaddr in segment.page_range().step_by(PAGE_SIZE) {
            let start = data.start.max(vaddr);
            let end = data.end.min(vaddr + PAGE_SIZE);
            // Left to the first touch only where no fetch can be that touch: a page the kernel
            // zeroes and U-mode then executes needs a `fence.i`.
            if start >= end && matches!(permissions, Permissions::ReadWrite) {
                continue;
            }
            let page = space.map_user(pages, vaddr, permissions)?;
            if start < end {
                // SAFETY: `page` is a whole page that `alloc` zeroed, no reference to it exists,
                // and `vaddr <= start < end <= vaddr + PAGE_SIZE`.
                let bytes = unsafe {
                    slice::from_raw_parts_mut(page.as_ptr().add(start - vaddr), end - start)
                };
                file.read_exact_at(bytes, (segment.offset() + start - data.start) as u64)?;
            }
        }
    }
    space.add_region(STACK_LIMIT..STACK_TOP, Permissions::ReadWrite);
    let stack = space.map_user(pages, FIRST_STACK_PAGE, Permissions::ReadWrite)?;
    let text_offset = PAGE_SIZE - text.len();
    // SAFETY: `stack` is a fresh page with `text.len()` bytes from `text_offset`.
    unsafe {
        ptr::copy_nonoverlapping(text.as_ptr(), stack.as_ptr().add(text_offset), text.len());
    }
    let text_address = FIRST_STACK_PAGE + text_offset;
    // The stack pointer stays 16-byte aligned.
    let stack_pointer = text_address - text_address % 16;
    // The program was written through the kernel's mapping of its pages, and a page may have held
    // another program's code. The hart that runs it executes a `fence.i` first
    // (`Process::resume`), which only covers another hart's stores after a data fence there.
    atomic::fence(Ordering::SeqCst);
    Ok(TrapFrame::at_entry(
        program.entry(),
        stack_pointer,
        [text_address, text.len()],
    ))
}
