use core::fmt;

use crate::lock::InterruptLock;
use crate::page;
use crate::paging::{AddressSpace, OutOfMemory};
use crate::trap;
use crate::user;

/// The process U-mode runs, from the first `Process::run` on.
pub static CURRENT: InterruptLock<Option<Process>> = InterruptLock::new(None);

/// A user program and the address space it runs in.
pub struct Process {
    address_space: AddressSpace,
    entry: usize,
    stack_top: usize,
}

impl Process {
    /// Builds an address space that shares the mappings of `kernel`, the space built by
    /// `AddressSpace::kernel`, and loads the user program into it.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range, or if the user program is larger than a page.
    pub fn new(kernel: &AddressSpace, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let mut address_space = AddressSpace::process(kernel, pages)?;
        user::load(&mut address_space, pages)?;
        Ok(Self {
            address_space,
            entry: user::ENTRY,
            stack_top: user::STACK_TOP,
        })
    }

    /// The value `satp` holds while this process runs.
    pub fn satp(&self) -> usize {
        self.address_space.satp()
    }

    /// Switches to this process's address space, makes it `CURRENT` and drops to U-mode at its
    /// entry point. The current stack becomes the stack of every later trap from U-mode.
    ///
    /// # Safety
    ///
    /// `trap::init` must have run, `sstatus.SIE` must be clear, and the process must have been
    /// built from the address space the kernel is running in.
    pub unsafe fn run(self) -> ! {
        let (entry, stack_top) = (self.entry, self.stack_top);
        // SAFETY: the caller built the process from the active space, so its space holds every
        // mapping of the kernel's at the same addresses. Nothing maps into it or frees it
        // afterwards.
        unsafe { self.address_space.activate() };
        // The guard is dropped here: none may be alive across `enter_user`, which never returns.
        *CURRENT.lock() = Some(self);
        // SAFETY: the caller guarantees `trap::init` and `sstatus.SIE`, and `Process::new` mapped
        // the entry point and the stack in the space activated above.
        unsafe { trap::enter_user(entry, stack_top) }
    }
}

impl fmt::Display for Process {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "satp {:#x}, entry {:#x}, stack top {:#x}",
            self.satp(),
            self.entry,
            self.stack_top
        )
    }
}
