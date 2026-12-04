use core::arch::asm;

use memory::paging::{Access, AccessError, AddressSpace, KernelSpace, OutOfMemory};

use crate::filesystem::File;
use crate::page;
use crate::trap::TrapFrame;
use crate::user;

/// What `Process::free` found of the pages the process owned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freed {
    /// It gave up as many pages as it counted, and all are back in the allocator.
    All,
    /// It gave up as many pages as it counted, and fewer went back to the allocator: the others
    /// still have an owner, a process it shares them with since a `fork`.
    AllButShared,
    /// It gave up fewer or more pages than its address space counted.
    Miscounted,
}

/// A user program, the address space it runs in, and its state while it is not running.
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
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

    /// Builds the child of a `fork`: a process that runs the same program in a copy of this
    /// one's address space, which shares its pages until one of the two writes
    /// (`AddressSpace::fork`), and that resumes from `frame`, the state of this process at its
    /// system call, with 0 in `a0`.
    ///
    /// # Errors
    ///
    /// As for `AddressSpace::fork`.
    pub fn fork(
        &mut self,
        pages: &mut page::Allocator,
        frame: &TrapFrame,
    ) -> Result<Self, OutOfMemory> {
        let address_space = self.address_space.fork(pages)?;
        let mut frame = *frame;
        frame.set_a0(0);
        Ok(Self {
            address_space,
            frame,
            is_shell: self.is_shell,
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
                is_shell: false,
            }),
            Err(error) => {
                address_space.free(pages);
                assert_eq!(pages.free_count(), free_before, "a failed load kept pages");
                Err(error)
            }
        }
    }

    /// Gives up the process's pages and page tables, which go back to `pages` unless another
    /// process still shares them, and says whether it gave up as many as its address space
    /// counted, and whether they all went back.
    ///
    /// # Panics
    ///
    /// If `satp` holds this process's address space.
    #[must_use]
    pub fn free(self, pages: &mut page::Allocator) -> Freed {
        let free_before = pages.free_count();
        let page_count = self.address_space.page_count();
        let freed = self.address_space.free(pages);
        if freed != page_count {
            Freed::Miscounted
        } else if pages.free_count() - free_before == freed {
            Freed::All
        } else {
            Freed::AllButShared
        }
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
    /// As for `AddressSpace::read_user`.
    pub fn read_user(
        &mut self,
        pages: &mut page::Allocator,
        source: usize,
        destination: &mut [u8],
    ) -> Result<(), AccessError> {
        self.address_space.read_user(pages, source, destination)
    }

    /// Copies `source` to user address `destination`, as `AddressSpace::write_user` does.
    ///
    /// # Errors
    ///
    /// As for `AddressSpace::write_user`.
    pub fn write_user(
        &mut self,
        pages: &mut page::Allocator,
        destination: usize,
        source: &[u8],
    ) -> Result<(), AccessError> {
        self.address_space.write_user(pages, destination, source)
    }

    /// Makes a `write_user` of `length` bytes at user address `start` unable to fail, as
    /// `AddressSpace::prepare_write_user` does.
    ///
    /// # Errors
    ///
    /// As for `AddressSpace::prepare_write_user`.
    pub fn prepare_write_user(
        &mut self,
        pages: &mut page::Allocator,
        start: usize,
        length: usize,
    ) -> Result<(), AccessError> {
        self.address_space.prepare_write_user(pages, start, length)
    }

    /// Resolves a page fault of this process at `vaddr`, as `AddressSpace::resolve_fault` does.
    ///
    /// # Errors
    ///
    /// As for `AddressSpace::resolve_fault`.
    pub fn resolve_fault(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        access: Access,
    ) -> Result<(), AccessError> {
        self.address_space.resolve_fault(pages, vaddr, access)
    }

    /// Whether the program is the shell: the kernel does not start another when it exits.
    pub fn is_shell(&self) -> bool {
        self.is_shell
    }

    /// Records `frame`, the state U-mode was interrupted in, as where this process resumes.
    pub fn suspend(&mut self, frame: &TrapFrame) {
        self.frame = *frame;
    }

    /// Switches to this process's address space and returns the frame U-mode resumes from. The
    /// hart may then execute the process's code, whichever hart loaded it.
    ///
    /// # Safety
    ///
    /// The process must have been built by `new` from the kernel's address space
    /// (`KernelSpace::new`), which must be the one the kernel was running in when it entered the
    /// first process, or by `replacement` or `fork` from a process that meets this requirement.
    pub unsafe fn resume(&self) -> TrapFrame {
        // SAFETY: the caller guarantees that this space holds every mapping of the kernel's at
        // the same addresses. Its user mappings only change afterwards, in `resolve_fault`
        // and `fork`, which run on the hart whose `satp` holds the space and run the
        // `sfence.vma`, and `free` refuses the space `satp` holds.
        unsafe { self.address_space.activate() };
        // Another hart may have loaded the program, or run it last: this hart's instruction
        // fetches only see that hart's stores after a `fence.i` of its own.
        // SAFETY: `fence.i` only orders this hart's instruction fetches after earlier stores.
        unsafe { asm!("fence.i", options(nostack)) };
        self.frame
    }
}
