use crate::elf::Elf;
use crate::page;
use crate::paging::{AddressSpace, BadAddress, KernelSpace, OutOfMemory};
use crate::trap::TrapFrame;
use crate::user;

/// A user program, the address space it runs in, and its state while it is not running.
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
    page_count: usize,
}

impl Process {
    /// Builds an address space that shares the mappings of `kernel` and loads `program` into it
    /// with `text`, which the program writes (see `user::load`). When it fails, every page it took
    /// is back in `pages`.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range, if a segment of `program` is outside
    /// `user::SEGMENT_RANGE`, or if `text` is larger than half a page.
    pub fn new(
        kernel: &KernelSpace,
        pages: &mut page::Allocator,
        program: &Elf,
        text: &[u8],
    ) -> Result<Self, OutOfMemory> {
        let free_before = pages.free_count();
        let mut address_space = AddressSpace::process(kernel, pages)?;
        match user::load(&mut address_space, pages, program, text) {
            Ok(frame) => Ok(Self {
                address_space,
                frame,
                page_count: free_before - pages.free_count(),
            }),
            Err(error) => {
                address_space.free(pages);
                Err(error)
            }
        }
    }

    /// Returns the process's pages and page tables to `pages`, and whether `pages` got back as
    /// many pages as `new` took.
    ///
    /// # Panics
    ///
    /// If `satp` holds this process's address space.
    #[must_use]
    pub fn free(self, pages: &mut page::Allocator) -> bool {
        let free_before = pages.free_count();
        self.address_space.free(pages);
        pages.free_count() - free_before == self.page_count
    }

    /// The value `satp` holds while this process runs.
    pub fn satp(&self) -> usize {
        self.address_space.satp()
    }

    /// Copies the bytes at user address `source` into `destination`, as
    /// `AddressSpace::read_user` does.
    ///
    /// # Errors
    ///
    /// `BadAddress` if a byte of the range is not on a readable user page of this process.
    pub fn read_user(&self, source: usize, destination: &mut [u8]) -> Result<(), BadAddress> {
        self.address_space.read_user(source, destination)
    }

    /// Records `frame`, the state U-mode was interrupted in, as where this process resumes.
    pub fn suspend(&mut self, frame: &TrapFrame) {
        self.frame = *frame;
    }

    /// Switches to this process's address space and returns the frame U-mode resumes from.
    ///
    /// # Safety
    ///
    /// The process must have been built from the kernel's address space (`KernelSpace::new`),
    /// which must be the one the kernel was running in when it entered the first process.
    pub unsafe fn resume(&self) -> TrapFrame {
        // SAFETY: the caller guarantees that this space holds every mapping of the kernel's at
        // the same addresses. Nothing maps into it afterwards, and `free` refuses the space `satp`
        // holds.
        unsafe { self.address_space.activate() };
        self.frame
    }
}
