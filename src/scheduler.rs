use core::arch::asm;

use memory::paging;

use crate::hart;
use crate::lock::SpinLock;
use crate::process::Process;
use crate::sswi;
use crate::timer;
use crate::trap::{self, TrapFrame};
use crate::uart::println;

/// Empty until `kmain` adds the processes.
pub static SCHEDULER: SpinLock<Scheduler> = SpinLock::new(Scheduler::new());

/// How many processes can exist at once.
pub const MAX_PROCESSES: usize = 8;

// `page::Allocator` counts the owners of a page, at most one per process, in a byte.
const _: () = assert!(MAX_PROCESSES <= u8::MAX as usize);

/// The processes, and which one each hart runs. A process no hart runs is ready: a hart takes
/// the next one in the order of the slots. A process's index in the table is its number, and
/// stays its number until it exits: its slot is then `None`, and the next process added takes the
/// first such slot.
///
/// Every process was built by `Process::new` from the space `KernelSpace::new` returned,
/// the one a hart holds while it runs no process, or by `Process::replacement` or
/// `Process::fork` from such a process: `add` and `replace_current` require it, `switch` and `run`
/// rely on it.
///
/// Whenever the lock on the scheduler is released, the `satp` of each hart holds the address
/// space of the process `current` names for it, or the kernel's when it names none. So no hart
/// holds a translation of a space another hart changes or frees.
pub struct Scheduler {
    processes: [Option<Process>; MAX_PROCESSES],
    /// The process each hart runs, `None` while the hart idles.
    current: [Option<usize>; hart::MAX_HARTS],
}

/// What a hart does once its trap handler is done.
#[must_use = "a hart left idle must call `run`"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Returns to U-mode, in the process whose state the trap's frame holds.
    Resume,
    /// Has no process to return to: its frame is stale, and it must call `run`.
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoOtherProcess;

impl Scheduler {
    const fn new() -> Self {
        Self {
            processes: [const { None }; MAX_PROCESSES],
            current: [None; hart::MAX_HARTS],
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

    /// Whether more than one process exists, running on a hart or ready.
    pub fn has_several(&self) -> bool {
        self.processes.iter().flatten().count() > 1
    }

    /// The number of the process this hart runs.
    ///
    /// # Panics
    ///
    /// If this hart runs no process.
    pub fn current_index(&self) -> usize {
        self.current[hart::id()].expect("this hart runs a process")
    }

    /// The process this hart runs.
    ///
    /// # Panics
    ///
    /// If this hart runs no process.
    pub fn current(&self) -> &Process {
        self.processes[self.current_index()]
            .as_ref()
            .expect("the current process has not exited")
    }

    /// # Panics
    ///
    /// As for `current`.
    pub fn current_mut(&mut self) -> &mut Process {
        self.processes[self.current_index()]
            .as_mut()
            .expect("the current process has not exited")
    }

    /// Suspends this hart's process with `frame`, the state its trap interrupted, and gives the
    /// hart the next ready process: `satp` holds its address space and `frame` the state it
    /// resumes from. When none is ready, the hart keeps its process and nothing changes.
    ///
    /// # Panics
    ///
    /// If this hart runs no process.
    pub fn switch(&mut self, frame: &mut TrapFrame) {
        let Some(next) = self.next_ready(self.current_index()) else {
            return;
        };
        self.current_mut().suspend(frame);
        self.current[hart::id()] = Some(next);
        self.resume_current(frame);
    }

    /// Takes this hart's process out of the table for good, without saving `frame`, and returns
    /// it: `satp` no longer holds its address space, so the caller can free it. The hart gets
    /// the next ready process, as in `switch`, or none when the other processes all run on other
    /// harts: `satp` then holds the kernel's address space, and `frame` is stale.
    ///
    /// # Errors
    ///
    /// `NoOtherProcess` if it is the only process. Nothing changed: the hart still runs it, and
    /// `satp` still holds its address space.
    ///
    /// # Panics
    ///
    /// If this hart runs no process.
    pub fn exit_current(
        &mut self,
        frame: &mut TrapFrame,
    ) -> Result<(Process, Next), NoOtherProcess> {
        if !self.has_several() {
            return Err(NoOtherProcess);
        }
        let current = self.current_index();
        let exited = self.processes[current]
            .take()
            .expect("the current process has not exited");
        self.current[hart::id()] = self.next_ready(current);
        let next = match self.current[hart::id()] {
            Some(_) => {
                self.resume_current(frame);
                Next::Resume
            }
            None => {
                // SAFETY: every hart ran in the kernel's address space before its first process,
                // and every process's space maps what it maps at the same addresses.
                unsafe { paging::activate(hart::kernel_satp()) };
                Next::Idle
            }
        };
        Ok((exited, next))
    }

    /// Gives this hart, which runs no process, the first ready one: `satp` holds its address
    /// space. Returns its number and the state it resumes from, or `None` when none is ready.
    ///
    /// # Panics
    ///
    /// If this hart runs a process.
    fn claim_ready(&mut self) -> Option<(usize, TrapFrame)> {
        let hart = hart::id();
        assert_eq!(self.current[hart], None, "this hart already runs a process");
        let index = (0..self.processes.len()).find(|&index| self.is_ready(index))?;
        self.current[hart] = Some(index);
        // SAFETY: `add` and `replace_current` guarantee where every process was built from.
        let frame = unsafe { self.current().resume() };
        Some((index, frame))
    }

    /// Interrupts at most as many idle harts as there are ready processes, so that each takes one
    /// now instead of at its next tick. A hart that finds none left sleeps again.
    pub fn wake_idle_harts(&self) {
        let idle = (0..hart::online_count()).filter(|&hart| self.current[hart].is_none());
        for hart in idle.take(self.ready_count()) {
            sswi::raise(hart);
        }
    }

    /// Puts `process` in the slot of this hart's process, under the same number, and makes it
    /// the hart's process: `satp` holds its address space and `frame` the state it starts from.
    /// Returns the process it replaced, whose address space `satp` no longer holds, so the caller
    /// can free it.
    ///
    /// # Safety
    ///
    /// As for `add`.
    ///
    /// # Panics
    ///
    /// If this hart runs no process.
    pub unsafe fn replace_current(&mut self, process: Process, frame: &mut TrapFrame) -> Process {
        let replaced = self.processes[self.current_index()]
            .replace(process)
            .expect("the current process has not exited");
        self.resume_current(frame);
        replaced
    }

    /// Whether the slot holds a process that no hart runs.
    fn is_ready(&self, index: usize) -> bool {
        self.processes[index].is_some() && !self.current.contains(&Some(index))
    }

    fn ready_count(&self) -> usize {
        (0..self.processes.len())
            .filter(|&index| self.is_ready(index))
            .count()
    }

    /// The first slot after `index`, in round-robin order, that holds a ready process.
    fn next_ready(&self, index: usize) -> Option<usize> {
        let count = self.processes.len();
        (1..count)
            .map(|step| (index + step) % count)
            .find(|&next| self.is_ready(next))
    }

    fn resume_current(&self, frame: &mut TrapFrame) {
        // SAFETY: `add` and `replace_current` guarantee where every process was built from.
        *frame = unsafe { self.current().resume() };
    }
}

/// Runs processes on this hart for good: takes a ready one and drops to U-mode in it, and
/// sleeps until the hart's next interrupt while none is ready: its tick, a device's, or the one
/// `Scheduler::wake_idle_harts` sends. The hart's kernel stack is used again from its top: every
/// frame on it is abandoned, the caller's included.
///
/// # Safety
///
/// `trap::init` and `timer::init_hart` must have run on this hart, `sstatus.SIE` must be clear,
/// `satp` must hold the kernel's address space, and no `SpinLock` guard may be alive on this
/// hart: none would ever be dropped.
pub unsafe fn run() -> ! {
    let stack_top = hart::kernel_stack_top(hart::id());
    // SAFETY: the caller guarantees that nothing on this stack is needed again, and `idle` never
    // returns.
    unsafe {
        asm!(
            "mv sp, {stack_top}",
            "call {idle}",
            stack_top = in(reg) stack_top,
            idle = sym idle,
            options(noreturn),
        )
    }
}

extern "C" fn idle() -> ! {
    loop {
        // Before the `wfi`: a tick that is pending would end it at once, for ever. And a process
        // taken below gets a whole turn.
        timer::arm();
        // Cleared before the claim, never after: one sent after the clear is found by the claim or
        // still pending at the `wfi`.
        sswi::clear_pending();
        // The guard is dropped here: none may be alive across `enter_user`, which never returns.
        let claimed = SCHEDULER.lock().claim_ready();
        if let Some((index, frame)) = claimed {
            println!("hart {} runs process {index}", hart::id());
            // SAFETY: `run`'s caller guarantees `trap::init` and `sstatus.SIE`, and `claim_ready`
            // activated the space of the process, whose frame this is, with the `fence.i` of
            // `Process::resume`.
            unsafe { trap::enter_user(&frame) }
        }
        trap::wait_for_interrupt();
    }
}
