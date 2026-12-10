# Scheduler

The scheduler decides what each hart runs when several processes are ready. mret uses round-robin scheduling. A timer interrupt or a call to `yield` gives another process a turn. When a process exits, the scheduler picks what to run next.

## The process table

`src/scheduler.rs` defines `scheduler::SCHEDULER`, a static protected by a spinlock. It holds eight process slots and a `current` entry for each hart.

| State | How it appears in the table |
|---|---|
| Running | A hart’s `current` points to the slot |
| Ready | The slot contains a process and no hart is running it |
| Empty | The slot is `None` |

The console uses the slot index as the process number. Once a process exits, a later `fork` can reuse that number.

When the scheduler lock is released, each hart’s `satp` must match its `current` entry. A hart with no current process uses the kernel’s address space. A scheduler method that changes `current` updates `satp` before it returns.

## Switching processes

On a timer interrupt or `yield`, the trap handler passes the frame on the stack to `switch`.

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

`next_ready` starts after the current slot and wraps around the table. If it finds no ready process, the hart keeps running the current one and leaves the frame alone.

```mermaid
flowchart TD
    trap["Trap entry saves A's registers"] --> suspend["Save the frame in process A"]
    suspend --> resume["Activate B's address space and load B's frame"]
    resume --> restore["Trap return restores B's registers"]
    restore -->|"sret"| user["Process B runs in U-mode"]
```

## One kernel stack per hart

mret reuses the hart’s kernel stack and swaps the 256-byte trap frame at the end of the trap. By the time the assembly restores the registers, the Rust handler has returned and its stack frames are gone.

A system call that slept halfway through would need to keep its stack frames while another process used the hart. mret’s system calls run to completion. xv6 gives each process a kernel stack so it can switch away in the middle of a system call and resume it later.

## Idle harts

`kmain` and `hart_main` end by calling `scheduler::run`. The trap handler also goes there when the current process exits and all remaining processes are running on other harts. `run` resets `sp` to the top of the hart’s kernel stack and enters the idle loop.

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

`claim_ready` takes the first ready process, records it in `current`, and activates its address space. The lock guard drops at the end of that statement. This matters because `enter_user` never returns to release it.

If there’s no ready process, the hart waits in `wfi`. Its timer, a device interrupt routed to it, or a software interrupt sent by another hart after `fork` can wake it.

## When a process exits

`exit_current` removes the process from its slot and discards its frame. What happens next depends on what’s left in the table.

| Remaining processes | What the hart does |
|---|---|
| At least one is ready | Switches to it and restores its frame |
| All are running on other harts | Activates the kernel’s address space and idles |
| None | Leaves the next step to the caller, which loads the shell or powers off |

## Trade-offs

- **Round-robin with a one-second turn.** The scheduler treats all ready processes alike. An interactive program can wait several seconds behind busy ones. I picked a long interval so the switches are easy to follow on the console.
- **No sleeping state.** At an idle prompt, the shell polls for input and calls `yield` in a loop. It stays runnable, so QEMU can still use a full host core. A blocking `read` could work with the existing stacks by marking the process as waiting, rewinding `sepc` to the `ecall`, and retrying the call when a byte arrives.
- **One global table.** Every hart takes the same lock and scans the same eight slots. Linux uses per-CPU run queues and balances work across them.
- **No hart affinity.** A ready process can run on any hart. If it moves, it may have to warm up that hart’s caches again.

## References

- *Operating Systems: Three Easy Pieces* covers round-robin and scheduling across CPUs. [Scheduling: Introduction](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-sched.pdf) · [Multiprocessor Scheduling](https://pages.cs.wisc.edu/~remzi/OSTEP/cpu-sched-multi.pdf)
- Chapter 7 of the xv6 book explains how `swtch` switches between per-process kernel stacks. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/swtch.S`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/swtch.S)
- Stephen Marz builds a round-robin scheduler using the machine timer. [The Adventures of OS, chapter 8](https://osblog.stephenmarz.com/ch8.html)
- The Linux documentation explains how EEVDF chooses among runnable tasks. [EEVDF Scheduler](https://docs.kernel.org/scheduler/sched-eevdf.html)
