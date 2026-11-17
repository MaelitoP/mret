use core::ops::Range;
use core::ptr::{self, NonNull};

use crate::lock::InterruptLock;

pub const PAGE_SIZE: usize = 4096;
const FDT_MAGIC: u32 = 0xd00d_feed;

unsafe extern "C" {
    static _free_ram_start: [u8; 0];
    static _ram_end: [u8; 0];
}

fn free_ram() -> Range<usize> {
    (&raw const _free_ram_start).addr()..(&raw const _ram_end).addr()
}

struct FreePage {
    next: Option<NonNull<FreePage>>,
}

pub struct Allocator {
    head: Option<NonNull<FreePage>>,
}

// SAFETY: the allocator exclusively owns the pages on its list, and nothing ties them to a hart.
unsafe impl Send for Allocator {}

/// Holds no page until `kmain` replaces it with `Allocator::new`.
pub static ALLOCATOR: InterruptLock<Allocator> = InterruptLock::new(Allocator::empty());

impl Allocator {
    const fn empty() -> Self {
        Self { head: None }
    }

    /// # Safety
    ///
    /// Must be called at most once, and `dtb` must be the address of the device tree blob. The
    /// range `_free_ram_start.._ram_end` must be RAM that nothing else uses, apart from that blob,
    /// and it must stay accessible at its physical address (paging off, or identity-mapped) for as
    /// long as the allocator is used.
    ///
    /// # Panics
    ///
    /// If there is no device tree at `dtb`.
    pub unsafe fn new(dtb: usize) -> Self {
        // SAFETY: the caller guarantees `dtb` points to a device tree blob.
        let reserved = unsafe { device_tree_pages(dtb) };
        let mut allocator = Self::empty();
        // Pushed from the top down, so pages are handed out in ascending order.
        for addr in free_ram().step_by(PAGE_SIZE).rev() {
            if reserved.contains(&addr) {
                continue;
            }
            let page = NonNull::new(ptr::with_exposed_provenance_mut(addr))
                .expect("free RAM starts above address 0");
            // SAFETY: the page is unused RAM that no one else owns.
            unsafe { allocator.free(page) };
        }
        allocator
    }

    /// Returns a zeroed page, or `None` when RAM is exhausted.
    pub fn alloc(&mut self) -> Option<NonNull<u8>> {
        let page = self.head?;
        // SAFETY: every page on the list is exclusively owned by the allocator and holds a
        // `FreePage` written by `free`.
        unsafe {
            self.head = page.read().next;
            page.cast::<u8>().write_bytes(0, PAGE_SIZE);
        }
        Some(page.cast())
    }

    /// # Safety
    ///
    /// The caller must own `page` exclusively (for example, it came from `alloc`), it must not
    /// already be on the free list, and it must not be used afterwards.
    ///
    /// # Panics
    ///
    /// If `page` is not a page boundary inside free RAM.
    pub unsafe fn free(&mut self, page: NonNull<u8>) {
        let addr = page.addr().get();
        assert!(
            addr.is_multiple_of(PAGE_SIZE) && free_ram().contains(&addr),
            "free of invalid page {addr:#x}"
        );
        let page = page.cast::<FreePage>();
        // SAFETY: the caller hands over a whole page, which is aligned for a `FreePage`.
        unsafe { page.write(FreePage { next: self.head }) };
        self.head = Some(page);
    }
}

/// # Safety
///
/// `dtb` must be the address of a device tree blob.
unsafe fn device_tree_pages(dtb: usize) -> Range<usize> {
    let header = ptr::with_exposed_provenance::<u32>(dtb);
    // SAFETY: a device tree blob is 8-byte aligned and starts with big-endian `magic` and
    // `totalsize` words.
    let (magic, total_size) = unsafe {
        (
            u32::from_be(header.read()),
            u32::from_be(header.add(1).read()),
        )
    };
    assert!(
        magic == FDT_MAGIC,
        "no device tree at {dtb:#x} (magic {magic:#x})"
    );
    let start = dtb - dtb % PAGE_SIZE;
    let end = (dtb + total_size as usize).next_multiple_of(PAGE_SIZE);
    start..end
}
