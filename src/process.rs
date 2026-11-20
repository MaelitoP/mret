use core::fmt;

use crate::page;
use crate::paging::{AddressSpace, BadAddress, OutOfMemory};
use crate::trap::TrapFrame;
use crate::user;

/// A user program, the address space it runs in, and its state while it is not running.
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
}

impl Process {
    /// Builds an address space that shares the mappings of `kernel`, the space built by
    /// `AddressSpace::kernel`, and loads the user program into it with `text`, which the program
    /// writes (see `user::load`).
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range, if the user program is larger than a page, or
    /// if `text` is larger than half a page.
    pub fn new(
        kernel: &AddressSpace,
        pages: &mut page::Allocator,
        text: &[u8],
    ) -> Result<Self, OutOfMemory> {
        let mut address_space = AddressSpace::process(kernel, pages)?;
        let frame = user::load(&mut address_space, pages, text)?;
        Ok(Self {
            address_space,
            frame,
        })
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
    /// The process must have been built from the kernel's address space (`AddressSpace::kernel`),
    /// which must be the one the kernel was running in when it entered the first process.
    pub unsafe fn resume(&self) -> TrapFrame {
        // SAFETY: the caller guarantees that this space holds every mapping of the kernel's at
        // the same addresses. Nothing maps into it or frees it afterwards.
        unsafe { self.address_space.activate() };
        self.frame
    }
}

impl fmt::Display for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "satp {:#x}, entry {:#x}, stack top {:#x}",
            self.satp(),
            user::ENTRY,
            user::STACK_TOP
        )
    }
}
