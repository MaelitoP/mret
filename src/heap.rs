use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, NonNull};

use crate::lock::InterruptLock;
use crate::page::{self, PAGE_SIZE};

struct FreeBlock {
    next: Option<NonNull<FreeBlock>>,
}

const MIN_BLOCK_SIZE: usize = size_of::<FreeBlock>();
const CLASS_COUNT: usize = (PAGE_SIZE.ilog2() - MIN_BLOCK_SIZE.ilog2() + 1) as usize;

/// One list of free blocks per size class. Class `n` holds blocks of `MIN_BLOCK_SIZE << n` bytes,
/// each aligned to its own size.
struct FreeLists {
    heads: [Option<NonNull<FreeBlock>>; CLASS_COUNT],
}

// SAFETY: the lists exclusively own their blocks, and nothing ties them to a hart.
unsafe impl Send for FreeLists {}

/// Serves requests of at most one page, in size and in alignment. Larger ones get a null pointer.
/// Pages taken from `page::ALLOCATOR` are never returned to it.
struct Heap {
    free_lists: InterruptLock<FreeLists>,
}

#[global_allocator]
static HEAP: Heap = Heap {
    free_lists: InterruptLock::new(FreeLists {
        heads: [None; CLASS_COUNT],
    }),
};

fn class_of(layout: Layout) -> Option<usize> {
    let needed = layout.size().max(layout.align());
    if needed > PAGE_SIZE {
        return None;
    }
    let block_size = needed.next_power_of_two().max(MIN_BLOCK_SIZE);
    Some((block_size.ilog2() - MIN_BLOCK_SIZE.ilog2()) as usize)
}

impl FreeLists {
    fn pop(&mut self, class: usize) -> Option<NonNull<FreeBlock>> {
        let block = self.heads[class]?;
        // SAFETY: every block on a list is exclusively owned by it and holds a `FreeBlock`
        // written by `push`.
        self.heads[class] = unsafe { block.read().next };
        Some(block)
    }

    /// # Safety
    ///
    /// The caller must own exclusively the `MIN_BLOCK_SIZE << class` bytes at `block`, aligned to
    /// that size, and must not use them afterwards.
    unsafe fn push(&mut self, class: usize, block: NonNull<FreeBlock>) {
        // SAFETY: the caller hands over a block that is large enough and aligned for a
        // `FreeBlock`.
        unsafe {
            block.write(FreeBlock {
                next: self.heads[class],
            });
        }
        self.heads[class] = Some(block);
    }

    /// # Safety
    ///
    /// The caller must own the page at `page` exclusively (for example, it came from
    /// `page::Allocator::alloc`) and must not use it afterwards.
    unsafe fn carve(&mut self, class: usize, page: NonNull<u8>) {
        // Pushed from the top down, so blocks are handed out in ascending order.
        for offset in (0..PAGE_SIZE).step_by(MIN_BLOCK_SIZE << class).rev() {
            // SAFETY: the offsets split the page into blocks of the class size that do not
            // overlap, and a page boundary is aligned to every class size.
            unsafe { self.push(class, page.add(offset).cast()) };
        }
    }
}

// SAFETY: a block leaves its list when `alloc` returns it and comes back only through `dealloc`,
// so no two live allocations overlap. `class_of` gives each block at least the size and the
// alignment of its layout. Nothing unwinds: the target aborts on panic.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let Some(class) = class_of(layout) else {
            return ptr::null_mut();
        };
        let mut free_lists = self.free_lists.lock();
        if free_lists.heads[class].is_none() {
            // Lock order: the heap, then the page allocator.
            let Some(page) = page::ALLOCATOR.lock().alloc() else {
                return ptr::null_mut();
            };
            // SAFETY: `page` comes from `alloc` and is only reached through the list from now on.
            unsafe { free_lists.carve(class, page) };
        }
        free_lists
            .pop(class)
            .expect("a refilled list is not empty")
            .as_ptr()
            .cast()
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let class = class_of(layout).expect("a layout that was allocated has a size class");
        let block = NonNull::new(ptr).expect("an allocated block is not null");
        // SAFETY: the caller got `ptr` from `alloc` with the same layout, so it is a block of
        // `class`, and does not use it again.
        unsafe { self.free_lists.lock().push(class, block.cast()) };
    }
}
