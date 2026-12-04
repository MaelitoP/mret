use core::ops::Range;
use core::ptr::{self, NonNull};
use core::slice;

pub const PAGE_SIZE: usize = 4096;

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

impl Allocator {
    pub const fn empty() -> Self {
        Self {
            head: None,
            free_count: 0,
            free_ram: 0..0,
            owner_counts: &mut [],
        }
    }

    /// Takes every page of `free_ram`, except the ones that overlap `reserved` and the first
    /// ones, which it keeps for its count of owners per page. Both are kernel addresses.
    ///
    /// # Safety
    ///
    /// Must be called at most once for a range. `free_ram` must be RAM that nothing else uses,
    /// apart from `reserved`, and it must stay mapped at these addresses for as long as the
    /// allocator exists.
    ///
    /// # Panics
    ///
    /// If `reserved` starts below the pages it hands out, as a physical address or one of those
    /// first pages would, or if `free_ram` does not start on a page boundary.
    pub unsafe fn new(free_ram: Range<usize>, reserved: Range<usize>) -> Self {
        let counts_start = free_ram.start;
        assert!(
            counts_start.is_multiple_of(PAGE_SIZE),
            "free RAM starts on a page boundary"
        );
        let end = free_ram.end - free_ram.end % PAGE_SIZE;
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
    pub(crate) fn add_owner(&mut self, page: NonNull<u8>) {
        let count = &mut self.owner_counts[self.index(page)];
        assert!(*count > 0, "a free page cannot get an owner");
        *count = count.checked_add(1).expect("a page has at most 255 owners");
    }

    /// Whether `page` has more than one owner.
    ///
    /// # Panics
    ///
    /// If `page` is not a page boundary inside free RAM.
    pub(crate) fn is_shared(&self, page: NonNull<u8>) -> bool {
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const PAGE_COUNT: usize = 32;

    #[repr(C, align(4096))]
    struct Page([u8; PAGE_SIZE]);

    fn host_pages() -> Range<usize> {
        let pages: Vec<Page> = (0..PAGE_COUNT).map(|_| Page([0; PAGE_SIZE])).collect();
        let range = Box::leak(pages.into_boxed_slice()).as_mut_ptr_range();
        range.start.expose_provenance()..range.end.expose_provenance()
    }

    /// An allocator over `PAGE_COUNT` pages of host memory, the first of which holds its counts.
    pub(crate) fn allocator() -> Allocator {
        let free_ram = host_pages();
        // SAFETY: the pages are leaked: nothing else uses them, and they stay where they are.
        unsafe { Allocator::new(free_ram.clone(), free_ram.end..free_ram.end) }
    }

    #[test]
    fn new_keeps_the_counts_and_the_reserved_pages() {
        let free_ram = host_pages();
        let reserved = free_ram.start + 3 * PAGE_SIZE + 1..free_ram.start + 5 * PAGE_SIZE;
        // SAFETY: as in `allocator`.
        let mut pages = unsafe { Allocator::new(free_ram.clone(), reserved) };
        assert_eq!(pages.free_count(), PAGE_COUNT - 3);
        let mut handed_out = Vec::new();
        while let Some(page) = pages.alloc() {
            handed_out.push(page.addr().get());
        }
        let expected: Vec<usize> = (1..PAGE_COUNT)
            .filter(|index| ![3, 4].contains(index))
            .map(|index| free_ram.start + index * PAGE_SIZE)
            .collect();
        assert_eq!(handed_out, expected);
        assert_eq!(pages.free_count(), 0);
    }

    #[test]
    fn a_page_goes_back_zeroed_when_its_last_owner_frees_it() {
        let mut pages = allocator();
        let free_before = pages.free_count();
        let page = pages.alloc().expect("a page");
        // SAFETY: `page` is a whole page that `alloc` just handed out.
        unsafe { page.write_bytes(0xff, PAGE_SIZE) };
        assert!(!pages.is_shared(page));
        pages.add_owner(page);
        assert!(pages.is_shared(page));

        // SAFETY: the test is both owners of `page`, and gives it up once for each.
        unsafe { pages.free(page) };
        assert!(!pages.is_shared(page));
        assert_eq!(pages.free_count(), free_before - 1);
        // SAFETY: as above.
        unsafe { pages.free(page) };
        assert_eq!(pages.free_count(), free_before);

        assert_eq!(pages.alloc(), Some(page));
        // SAFETY: `page` is a whole page that `alloc` just handed out again.
        let bytes = unsafe { core::slice::from_raw_parts(page.as_ptr(), PAGE_SIZE) };
        assert!(bytes.iter().all(|&byte| byte == 0));
    }
}
