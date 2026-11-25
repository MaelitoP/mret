use crate::lock::InterruptLock;
use crate::process::Process;
use crate::trap::{self, TrapFrame};

/// Empty until `kmain` adds the processes.
pub static SCHEDULER: InterruptLock<Scheduler> = InterruptLock::new(Scheduler::new());

/// How many processes can exist at once.
pub const MAX_PROCESSES: usize = 8;

// `page::Allocator` counts the owners of a page, at most one per process, in a byte.
const _: () = assert!(MAX_PROCESSES <= u8::MAX as usize);

/// The processes, and which one U-mode runs. They take turns in the order of their slots. A
/// process's index in the table is its number, and stays its number until it exits: its slot is
/// then `None`, and the next process added takes the first such slot.
///
/// Every process was built by `Process::new` from the space `KernelSpace::new` returned,
/// the one the kernel ran in before the first process, or by `Process::replacement` or
/// `Process::fork` from such a process: `add` and `replace_current` require it, `switch` and `run`
/// rely on it.
pub struct Scheduler {
    processes: [Option<Process>; MAX_PROCESSES],
    current: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoOtherProcess;

impl Scheduler {
    const fn new() -> Self {
        Self {
            processes: [const { None }; MAX_PROCESSES],
            current: 0,
        }
    }

    /// Whether `add` would panic: no slot is empty.
    pub fn is_full(&self) -> bool {
        self.processes.iter().all(Option::is_some)
    }

    /// Puts `process` in the first empty slot and returns its number.
    ///
    /// # Safety
    ///
    /// `process` must have been built by `Process::new` from the kernel's address space
    /// (`KernelSpace::new`), or by `Process::replacement` or `Process::fork` from a process that
    /// meets this requirement.
    ///
    /// # Panics
    ///
    /// If the table `is_full`. The caller makes sure it is not: a process must be given to
    /// `Process::free`, not dropped.
    pub unsafe fn add(&mut self, process: Process) -> usize {
        let index = self
            .processes
            .iter()
            .position(Option::is_none)
            .expect("the caller made sure the table is not full");
        self.processes[index] = Some(process);
        index
    }

    /// Whether another process than the current one exists.
    pub fn has_other(&self) -> bool {
        self.next_other().is_some()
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

    /// # Panics
    ///
    /// As for `current`.
    pub fn current_mut(&mut self) -> &mut Process {
        self.processes[self.current]
            .as_mut()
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
        self.current_mut().suspend(frame);
        self.current = self.next_other().unwrap_or(self.current);
        self.resume_current(frame);
    }

    /// Takes the current process out of the round-robin for good, without saving `frame`, makes
    /// the next process current as `switch` does, and returns the one that exited: `satp` no
    /// longer holds its address space, so the caller can free it.
    ///
    /// # Errors
    ///
    /// `NoOtherProcess` if it is the last process. Nothing changed: it is still the current one,
    /// and `satp` still holds its address space.
    ///
    /// # Panics
    ///
    /// If the current process has exited while another is left.
    pub fn exit_current(&mut self, frame: &mut TrapFrame) -> Result<Process, NoOtherProcess> {
        let next = self.next_other().ok_or(NoOtherProcess)?;
        let exited = self.processes[self.current]
            .take()
            .expect("the current process has not exited");
        self.current = next;
        self.resume_current(frame);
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
        self.resume_current(frame);
        replaced
    }

    /// The first slot after the current one, in round-robin order, that holds another process.
    fn next_other(&self) -> Option<usize> {
        let count = self.processes.len();
        (1..count)
            .map(|step| (self.current + step) % count)
            .find(|&index| self.processes[index].is_some())
    }

    fn resume_current(&self, frame: &mut TrapFrame) {
        // SAFETY: `add` and `replace_current` guarantee where every process was built from.
        *frame = unsafe { self.current().resume() };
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
