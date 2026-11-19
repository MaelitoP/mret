use core::fmt;

use crate::page;
use crate::paging::{AddressSpace, OutOfMemory};
use crate::trap::TrapFrame;
use crate::user;

/// A user program, the address space it runs in, and its state while it is not running.
pub struct Process {
    address_space: AddressSpace,
    frame: TrapFrame,
}

impl Process {
    /// Builds an address space that shares the mappings of `kernel`, the space built by
    /// `AddressSpace::kernel`, and loads the user program into it. The program starts with
    /// `arguments` in `a0` and `a1`.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range, or if the user program is larger than a page.
    pub fn new(
        kernel: &AddressSpace,
        pages: &mut page::Allocator,
        arguments: [usize; 2],
    ) -> Result<Self, OutOfMemory> {
        let mut address_space = AddressSpace::process(kernel, pages)?;
        user::load(&mut address_space, pages)?;
        Ok(Self {
            address_space,
            frame: TrapFrame::at_entry(user::ENTRY, user::STACK_TOP, arguments),
        })
    }

    /// The value `satp` holds while this process runs.
    pub fn satp(&self) -> usize {
        self.address_space.satp()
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
