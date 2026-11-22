use core::ops::Range;
use core::ptr::{self, NonNull};

use crate::lock::InterruptLock;

pub const PAGE_SIZE: usize = 4096;

unsafe extern "C" {
    static _free_ram_start: [u8; 0];
}

struct FreePage {
    next: Option<NonNull<FreePage>>,
}

pub struct Allocator {
    head: Option<NonNull<FreePage>>,
    free_count: usize,
    free_ram: Range<usize>,
}

// SAFETY: the allocator exclusively owns the pages on its list, and nothing ties them to a hart.
unsafe impl Send for Allocator {}

/// Holds no page until `kmain` replaces it with `Allocator::new`.
pub static ALLOCATOR: InterruptLock<Allocator> = InterruptLock::new(Allocator::empty());

impl Allocator {
    const fn empty() -> Self {
        Self {
            head: None,
            free_count: 0,
            free_ram: 0..0,
        }
    }

    /// Takes every page between the kernel image and `ram_end`, except the ones that overlap
    /// `reserved`.
    ///
    /// # Safety
    ///
    /// Must be called at most once. The range `_free_ram_start..ram_end` must be RAM that nothing
    /// else uses, apart from `reserved`, and it must stay accessible at its physical address
    /// (paging off, or identity-mapped) for as long as the allocator is used.
    pub unsafe fn new(ram_end: usize, reserved: Range<usize>) -> Self {
        let start = (&raw const _free_ram_start).addr();
        let mut allocator = Self {
            head: None,
            free_count: 0,
            free_ram: start..ram_end - ram_end % PAGE_SIZE,
        };
        // Pushed from the top down, so pages are handed out in ascending order.
        for addr in allocator.free_ram.clone().step_by(PAGE_SIZE).rev() {
            if addr < reserved.end && reserved.start < addr + PAGE_SIZE {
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
        self.free_count -= 1;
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
            addr.is_multiple_of(PAGE_SIZE) && self.free_ram.contains(&addr),
            "free of invalid page {addr:#x}"
        );
        let page = page.cast::<FreePage>();
        // SAFETY: the caller hands over a whole page, which is aligned for a `FreePage`.
        unsafe { page.write(FreePage { next: self.head }) };
        self.head = Some(page);
        self.free_count += 1;
    }

    /// The number of pages `alloc` can still return.
    pub fn free_count(&self) -> usize {
        self.free_count
    }
}
