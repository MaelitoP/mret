use alloc::vec::Vec;

use crate::lock::InterruptLock;
use crate::process::Process;
use crate::trap::{self, TrapFrame};

/// Empty until `kmain` adds the processes.
pub static SCHEDULER: InterruptLock<Scheduler> = InterruptLock::new(Scheduler::new());

/// The processes, and which one U-mode runs. They take turns in the order they were added. A
/// process's index in the table is its number, and stays its number after it exits: its slot is
/// then `None`.
///
/// Every process was built by `Process::new` from the space `KernelSpace::new` returned,
/// the one the kernel ran in before the first process, or by `Process::replacement` from such a
/// process: `add` and `replace_current` require it, `switch` and `run` rely on it.
pub struct Scheduler {
    processes: Vec<Option<Process>>,
    current: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoProcessLeft;

impl Scheduler {
    const fn new() -> Self {
        Self {
            processes: Vec::new(),
            current: 0,
        }
    }

    /// # Safety
    ///
    /// `process` must have been built by `Process::new` from the kernel's address space
    /// (`KernelSpace::new`), or by `Process::replacement` from a process that meets this requirement.
    ///
    /// # Panics
    ///
    /// If the table cannot grow: it holds at most 8 processes while the heap serves at most one
    /// page.
    pub unsafe fn add(&mut self, process: Process) {
        self.processes.push(Some(process));
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    /// # Panics
    ///
    /// If no process was added, or if the current process has exited.
    pub fn current(&self) -> &Process {
        self.processes[self.current]
            .as_ref()
            .expect("the current process has not exited")
    }

    /// Suspends the current process with `frame`, the state its trap interrupted, and makes the
    /// next process current: `satp` holds its address space and `frame` the state it resumes from.
    /// When no other process is left, the next one is the current one.
    ///
    /// # Panics
    ///
    /// If no process was added, or if the current process has exited.
    pub fn switch(&mut self, frame: &mut TrapFrame) {
        self.processes[self.current]
            .as_mut()
            .expect("the current process has not exited")
            .suspend(frame);
        self.resume_next(frame)
            .expect("the current process is still in the table");
    }

    /// Takes the current process out of the round-robin for good, without saving `frame`, makes
    /// the next process current as `switch` does, and returns the one that exited: `satp` no
    /// longer holds its address space, so the caller can free it.
    ///
    /// # Errors
    ///
    /// `NoProcessLeft` if it was the last process. `frame` is unchanged, and the kernel must not
    /// return to U-mode. `satp` still holds that process's address space, which is not freed.
    ///
    /// # Panics
    ///
    /// If no process was added, or if the current process has exited.
    pub fn exit_current(&mut self, frame: &mut TrapFrame) -> Result<Process, NoProcessLeft> {
        let exited = self.processes[self.current]
            .take()
            .expect("the current process has not exited");
        self.resume_next(frame)?;
        Ok(exited)
    }

    /// Puts `process` in the current process's slot, under the same number, and makes it
    /// current: `satp` holds its address space and `frame` the state it starts from. Returns the
    /// process it replaced, whose address space `satp` no longer holds, so the caller can free it.
    ///
    /// # Safety
    ///
    /// As for `add`.
    ///
    /// # Panics
    ///
    /// If no process was added, or if the current process has exited.
    pub unsafe fn replace_current(&mut self, process: Process, frame: &mut TrapFrame) -> Process {
        let replaced = self.processes[self.current]
            .replace(process)
            .expect("the current process has not exited");
        // SAFETY: the caller guarantees what `add` requires of `process`.
        *frame = unsafe { self.current().resume() };
        replaced
    }

    /// Makes the first process still in the table after the current one, in round-robin order,
    /// current, and resumes it into `frame`. The current process comes last.
    fn resume_next(&mut self, frame: &mut TrapFrame) -> Result<(), NoProcessLeft> {
        let count = self.processes.len();
        self.current = (1..=count)
            .map(|step| (self.current + step) % count)
            .find(|&index| self.processes[index].is_some())
            .ok_or(NoProcessLeft)?;
        // SAFETY: `add` and `replace_current` guarantee where every process was built from.
        *frame = unsafe { self.current().resume() };
        Ok(())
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
    // SAFETY: `add` guarantees where the process was built from.
    let frame = unsafe { SCHEDULER.lock().current().resume() };
    // SAFETY: the caller guarantees `trap::init` and `sstatus.SIE`, and `Process::new` mapped the
    // frame's entry point and stack in the space activated above, through `user::load`, which
    // ends with a `fence.i`.
    unsafe { trap::enter_user(&frame) }
}
