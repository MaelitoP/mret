# Scheduler

There are more processes than harts. The scheduler decides which process each hart runs and moves a hart from one process to the next.

mret’s scheduler is round-robin. Every process gets a turn in order, and a turn ends on a timer tick, a `yield`, or the process’s end.

## The table

`scheduler::SCHEDULER` is a static behind a spinlock (`src/scheduler.rs`). It holds an array of 8 process slots and, for each hart, the index of the process it’s running.

| State of a process | How the table shows it |
|---|---|
| Running | Some hart’s `current` names its slot |
| Ready | Its slot is full and no hart names it |
| Gone | Its slot is `None` |

A process’s index is its number in the console output. When it exits, its slot becomes empty and the next `fork` reuses the number.

One rule holds whenever the lock is released: each hart’s `satp` holds the address space of the process `current` names for it, or the kernel’s address space if it names none. Every method that changes `current` moves `satp` before it returns.

## Switching

On a timer tick or a `yield`, the trap handler calls `switch` with the trap frame on the stack.

```rust
pub fn switch(&mut self, frame: &mut TrapFrame) {
    let Some(next) = self.next_ready(self.current_index()) else {
        return;
    };
    self.current_mut().suspend(frame);
    self.current[hart::id()] = Some(next);
    self.resume_current(frame);
}
```

`next_ready` looks for the first ready process after the current slot, wrapping around. If none is ready, the hart keeps its process and nothing is copied.

Otherwise the switch is three steps.

| Step | Effect |
|---|---|
| Suspend | Copy the frame from the stack into the outgoing process |
| Resume | Write `satp` with the incoming process’s root table |
| | Copy the incoming process’s saved frame onto the stack |

The trap handler then returns as it would after any trap. It restores the registers from the frame, and `sret` lands in the other process.

```mermaid
flowchart LR
    a["Process A in U-mode"] -->|"Timer interrupt"| save["trap_entry saves A's registers in a frame"]
    save --> switch["switch: store the frame in A, load B's frame, write satp"]
    switch --> restore["trap_return restores registers from the frame"]
    restore -->|"sret"| b["Process B in U-mode"]
```

## Copying frames, not switching stacks

Most kernels give each process its own kernel stack and switch by changing the stack pointer. mret has one kernel stack per hart and copies the 256-byte frame.

That works because a switch only happens at the end of a trap handler. By then the handler’s own stack frames are gone. Nothing of the outgoing process is left on the kernel stack except the trap frame, and that has been copied out.

The limit shows up with a process that has to wait in the middle of a system call. Its kernel stack frames would have to survive while another process traps onto the same stack. That’s why no system call in mret blocks.

## The idle loop

`scheduler::run` is where a hart goes when it has no process. `kmain` and `hart_main` end with it, and the trap handler calls it when the hart’s last process exits while the others are running elsewhere.

It resets `sp` to the top of the hart’s kernel stack, abandoning whatever was there, and loops.

```rust
extern "C" fn idle() -> ! {
    loop {
        timer::arm();
        sswi::clear_pending();
        let claimed = SCHEDULER.lock().claim_ready();
        if let Some((index, frame)) = claimed {
            println!("hart {} runs process {index}", hart::id());
            unsafe { trap::enter_user(&frame) }
        }
        trap::wait_for_interrupt();
    }
}
```

`claim_ready` names the first ready process as this hart’s and activates its address space. With a process, the hart drops to U-mode and never comes back to this loop iteration. Without one, it sleeps in `wfi`.

The lock guard is dropped at the end of the `claim_ready` statement, before `enter_user`. That function never returns, so a guard still alive there would hold the lock forever.

Three things wake a sleeping hart: its own timer, a device interrupt routed to it, or a software interrupt from another hart that just forked.

## When a process ends

`exit_current` takes the process out of its slot without saving its frame, and tells the trap handler what the hart should do next.

| Situation | Result |
|---|---|
| Another process is ready | The hart resumes it, as in `switch` |
| The others all run on other harts | The hart switches to the kernel’s address space and idles |
| No other process exists | Nothing changes; the caller loads the shell or powers off |

## Trade-offs

- **Round-robin.** Every process is equal. Nothing favors a process that just received input over one that’s computing. Linux’s scheduler tracks how much processor time each task has had and picks the one furthest behind.
- **A one-second quantum.** Combined with round-robin, an interactive program can wait several seconds behind busy ones. It makes the switches easy to follow on the console.
- **No sleeping.** The shell at an idle prompt polls and yields in a loop, so QEMU uses a full host core doing nothing. A `read` that sleeps could work without per-process kernel stacks if the call restarts: rewind `sepc` to the `ecall`, mark the process as waiting, and resume it when a byte arrives.
- **One global table.** Every switch on every hart takes the same lock and scans the same array. Linux gives each processor its own run queue and balances between them.
- **No affinity.** A process runs on whichever hart takes it next and loses its warm caches each time it moves.

## References

- *Operating Systems: Three Easy Pieces* covers scheduling policies from round-robin to multi-level feedback queues. [Scheduling: Introduction](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-sched.pdf) · [Multiprocessor Scheduling](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-sched-multi.pdf)
- The xv6 book’s scheduling chapter describes the other design: a kernel stack per process and a `swtch` routine that changes stack pointers. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf), chapter 7 · [xv6 `kernel/swtch.S`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/swtch.S)
- Stephen Marz builds a round-robin scheduler on the machine timer. [The Adventures of OS, chapter 8](https://osblog.stephenmarz.com/ch8.html)
- The Linux documentation describes EEVDF, its current scheduler. [EEVDF Scheduler](https://docs.kernel.org/scheduler/sched-eevdf.html)
