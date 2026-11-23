use crate::filesystem::File;
use crate::page;
use crate::paging::{AddressSpace, BadAddress, KernelSpace};
use crate::trap::TrapFrame;
use crate::user;

/// A user program, the address space it runs in, and its state while it is not running.
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
    page_count: usize,
    is_shell: bool,
}

impl Process {
    /// Builds an address space that shares the mappings of `kernel` and loads the program in
    /// `file` into it with `text`, which the program receives (see `user::load`). When it fails,
    /// every page it took is back in `pages`.
    ///
    /// # Errors
    ///
    /// As for `user::load`.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range, or if `text` is larger than half a page.
    pub fn new(
        kernel: &KernelSpace,
        pages: &mut page::Allocator,
        file: &File,
        text: &[u8],
    ) -> Result<Self, user::Error> {
        let free_before = pages.free_count();
        let address_space = AddressSpace::process(kernel, pages)?;
        Self::load(address_space, free_before, pages, file, text)
    }

    /// Builds the process that takes this one's place when it runs the program in `file`, with an
    /// empty text: a new address space with the same kernel mappings, as `new` builds from the
    /// kernel's. The caller says whether that program is the shell. This process is not changed,
    /// and when it fails, every page it took is back in `pages`.
    ///
    /// # Errors
    ///
    /// As for `user::load`.
    pub fn replacement(
        &self,
        pages: &mut page::Allocator,
        file: &File,
        is_shell: bool,
    ) -> Result<Self, user::Error> {
        let free_before = pages.free_count();
        let address_space = self.address_space.empty_sibling(pages)?;
        Self::load(address_space, free_before, pages, file, &[]).map(|process| Self {
            is_shell,
            ..process
        })
    }

    /// `free_before` is the count of free pages before `address_space` took its root.
    fn load(
        mut address_space: AddressSpace,
        free_before: usize,
        pages: &mut page::Allocator,
        file: &File,
        text: &[u8],
    ) -> Result<Self, user::Error> {
        match user::load(&mut address_space, pages, file, text) {
            Ok(frame) => Ok(Self {
                address_space,
                frame,
                page_count: free_before - pages.free_count(),
                is_shell: false,
            }),
            Err(error) => {
                address_space.free(pages);
                assert_eq!(pages.free_count(), free_before, "a failed load kept pages");
                Err(error)
            }
        }
    }

    /// Returns the process's pages and page tables to `pages`, and whether `pages` got back as
    /// many pages as `new` or `replacement` took.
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

    /// Copies `source` to user address `destination`, as `AddressSpace::write_user` does.
    ///
    /// # Errors
    ///
    /// `BadAddress` if a byte of the range is not on a writable user page of this process.
    pub fn write_user(&self, destination: usize, source: &[u8]) -> Result<(), BadAddress> {
        self.address_space.write_user(destination, source)
    }

    /// Checks that `write_user` would accept `length` bytes at user address `start`, as
    /// `AddressSpace::check_write_user` does.
    ///
    /// # Errors
    ///
    /// `BadAddress` if one of the `length` bytes at user address `start` is not on a writable
    /// user page of this process.
    pub fn check_write_user(&self, start: usize, length: usize) -> Result<(), BadAddress> {
        self.address_space.check_write_user(start, length)
    }

    /// Whether the program is the shell: the kernel does not start another when it exits.
    pub fn is_shell(&self) -> bool {
        self.is_shell
    }

    /// Records `frame`, the state U-mode was interrupted in, as where this process resumes.
    pub fn suspend(&mut self, frame: &TrapFrame) {
        self.frame = *frame;
    }

    /// Switches to this process's address space and returns the frame U-mode resumes from.
    ///
    /// # Safety
    ///
    /// The process must have been built by `new` from the kernel's address space
    /// (`KernelSpace::new`), which must be the one the kernel was running in when it entered the
    /// first process, or by `replacement` from a process that meets this requirement.
    pub unsafe fn resume(&self) -> TrapFrame {
        // SAFETY: the caller guarantees that this space holds every mapping of the kernel's at
        // the same addresses. Nothing maps into it afterwards, and `free` refuses the space `satp`
        // holds.
        unsafe { self.address_space.activate() };
        self.frame
    }
}
