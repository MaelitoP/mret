use alloc::vec::Vec;

use crate::lock::InterruptLock;
use crate::process::Process;
use crate::trap::{self, TrapFrame};

/// Empty until `kmain` adds the processes.
pub static SCHEDULER: InterruptLock<Scheduler> = InterruptLock::new(Scheduler::new());

/// The processes, and which one U-mode runs. They take turns in the order they were added.
///
/// Every process was built by `Process::new` from the space `AddressSpace::kernel` returned,
/// the one the kernel ran in before the first process: `add` requires it, `switch` and `run`
/// rely on it.
pub struct Scheduler {
    processes: Vec<Process>,
    current: usize,
}

impl Scheduler {
    const fn new() -> Self {
        Self {
            processes: Vec::new(),
            current: 0,
        }
    }

    /// # Safety
    ///
    /// `process` must have been built from the kernel's address space (`AddressSpace::kernel`).
    ///
    /// # Panics
    ///
    /// If the table cannot grow: it holds at most 8 processes while the heap serves at most one
    /// page.
    pub unsafe fn add(&mut self, process: Process) {
        self.processes.push(process);
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    /// # Panics
    ///
    /// If no process was added.
    pub fn current(&self) -> &Process {
        &self.processes[self.current]
    }

    /// Suspends the current process with `frame`, the state its trap interrupted, and makes the
    /// next one current: `satp` holds its address space and `frame` the state it resumes from.
    ///
    /// # Panics
    ///
    /// If no process was added.
    pub fn switch(&mut self, frame: &mut TrapFrame) {
        self.processes[self.current].suspend(frame);
        self.current = (self.current + 1) % self.processes.len();
        // SAFETY: `add` guarantees that every process was built from the kernel's address space.
        *frame = unsafe { self.processes[self.current].resume() };
    }
}

/// Drops to U-mode in the current process, the first one added. The current stack becomes the
/// stack of every later trap from U-mode.
///
/// # Safety
///
/// `trap::init` must have run and `sstatus.SIE` must be clear.
///
/// # Panics
///
/// If no process was added.
pub unsafe fn run() -> ! {
    // The guard is dropped here: none may be alive across `enter_user`, which never returns.
    // SAFETY: `add` guarantees that the process was built from the kernel's address space.
    let frame = unsafe { SCHEDULER.lock().current().resume() };
    // SAFETY: the caller guarantees `trap::init` and `sstatus.SIE`, and `Process::new` mapped the
    // frame's entry point and stack in the space activated above.
    unsafe { trap::enter_user(&frame) }
}
