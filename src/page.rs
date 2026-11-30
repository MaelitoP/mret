use core::ops::Range;
use core::ptr::{self, NonNull};
use core::slice;

use crate::lock::SpinLock;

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
    // How many owners each page of `free_ram` has, 0 for a page on the list.
    owner_counts: &'static mut [u8],
}

// SAFETY: the allocator exclusively owns the pages on its list, and nothing ties them to a hart.
unsafe impl Send for Allocator {}

/// Holds no page until `kmain` replaces it with `Allocator::new`.
pub static ALLOCATOR: SpinLock<Allocator> = SpinLock::new(Allocator::empty());

impl Allocator {
    const fn empty() -> Self {
        Self {
            head: None,
            free_count: 0,
            free_ram: 0..0,
            owner_counts: &mut [],
        }
    }

    /// Takes every page between the kernel image and `ram_end`, except the ones that overlap
    /// `reserved` and the first ones, which it keeps for its count of owners per page. Both are
    /// kernel addresses, as `_free_ram_start` is.
    ///
    /// # Safety
    ///
    /// Must be called at most once. The range `_free_ram_start..ram_end` must be RAM that nothing
    /// else uses, apart from `reserved`, and it must stay mapped at these addresses for as long
    /// as the allocator is used.
    ///
    /// # Panics
    ///
    /// If `reserved` starts below the pages it hands out, as a physical address or one of those
    /// first pages would, or if `_free_ram_start` is not a page boundary.
    pub unsafe fn new(ram_end: usize, reserved: Range<usize>) -> Self {
        let counts_start = (&raw const _free_ram_start).addr();
        assert!(
            counts_start.is_multiple_of(PAGE_SIZE),
            "free RAM starts on a page boundary"
        );
        let end = ram_end - ram_end % PAGE_SIZE;
        // One byte per page: a few more than the pages left once the counts have theirs.
        let counts_size = ((end - counts_start) / PAGE_SIZE).next_multiple_of(PAGE_SIZE);
        let start = counts_start + counts_size;
        assert!(
            start <= reserved.start,
            "the reserved range is below free RAM"
        );
        let counts = ptr::with_exposed_provenance_mut::<u8>(counts_start);
        // SAFETY: the caller guarantees that this RAM is unused and stays accessible, and no
        // page of it goes on the list, so the slice is its only owner.
        let owner_counts = unsafe {
            counts.write_bytes(0, counts_size);
            slice::from_raw_parts_mut(counts, (end - start) / PAGE_SIZE)
        };
        let mut allocator = Self {
            head: None,
            free_count: 0,
            free_ram: start..end,
            owner_counts,
        };
        // Pushed from the top down, so pages are handed out in ascending order.
        for addr in allocator.free_ram.clone().step_by(PAGE_SIZE).rev() {
            if addr < reserved.end && reserved.start < addr + PAGE_SIZE {
                continue;
            }
            let page = NonNull::new(ptr::with_exposed_provenance_mut(addr))
                .expect("free RAM starts above address 0");
            // SAFETY: the page is unused RAM that no one else owns.
            unsafe { allocator.push(page) };
        }
        allocator
    }

    /// Returns a zeroed page with one owner, or `None` when RAM is exhausted.
    pub fn alloc(&mut self) -> Option<NonNull<u8>> {
        let page = self.head?;
        // SAFETY: every page on the list is exclusively owned by the allocator and holds a
        // `FreePage` written by `push`.
        unsafe {
            self.head = page.read().next;
            page.cast::<u8>().write_bytes(0, PAGE_SIZE);
        }
        self.free_count -= 1;
        let page = page.cast();
        self.owner_counts[self.index(page)] = 1;
        Some(page)
    }

    /// Gives `page` one more owner: it goes back to the list when each owner has called `free`.
    ///
    /// # Panics
    ///
    /// If `page` is not an allocated page, or if it already has 255 owners.
    pub fn add_owner(&mut self, page: NonNull<u8>) {
        let count = &mut self.owner_counts[self.index(page)];
        assert!(*count > 0, "a free page cannot get an owner");
        *count = count.checked_add(1).expect("a page has at most 255 owners");
    }

    /// Whether `page` has more than one owner.
    ///
    /// # Panics
    ///
    /// If `page` is not a page boundary inside free RAM.
    pub fn is_shared(&self, page: NonNull<u8>) -> bool {
        self.owner_counts[self.index(page)] > 1
    }

    /// Gives up one owner's hold on `page`, which goes back to the list when it was the last.
    ///
    /// # Safety
    ///
    /// The caller must be an owner of `page` (it came from `alloc`, or the caller is one that
    /// `add_owner` added), and must not use it afterwards.
    ///
    /// # Panics
    ///
    /// If `page` is not a page boundary inside free RAM, or if it has no owner: it is free
    /// already.
    pub unsafe fn free(&mut self, page: NonNull<u8>) {
        let count = &mut self.owner_counts[self.index(page)];
        assert!(*count > 0, "free of a free page");
        *count -= 1;
        if *count == 0 {
            // SAFETY: the last owner gave the page up.
            unsafe { self.push(page) };
        }
    }

    /// # Panics
    ///
    /// If `page` is not a page boundary inside free RAM.
    fn index(&self, page: NonNull<u8>) -> usize {
        let addr = page.addr().get();
        assert!(
            addr.is_multiple_of(PAGE_SIZE) && self.free_ram.contains(&addr),
            "invalid page {addr:#x}"
        );
        (addr - self.free_ram.start) / PAGE_SIZE
    }

    /// # Safety
    ///
    /// `page` must be a page of free RAM that nothing owns or uses, and not on the list.
    unsafe fn push(&mut self, page: NonNull<u8>) {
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
