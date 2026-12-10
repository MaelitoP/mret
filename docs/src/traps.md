# Traps

A trap is the hart leaving the code it was running to enter the kernel. It happens on an exception, which the current instruction caused, or an interrupt, which came from outside.

Every way into the kernel after boot is a trap: a system call, a page fault, a timer tick, a key pressed on the console. They all arrive at one address, with the interrupted code’s registers still in place.

## What the hart does

`_start` delegated exceptions and supervisor interrupts to S-mode, so the hart handles a trap with the supervisor registers.

| Register | What the hart writes on a trap |
|---|---|
| `scause` | The cause; bit 63 is set for an interrupt |
| `sepc` | The address of the interrupted instruction |
| `stval` | Extra detail, such as the faulting address |
| `sstatus.SPP` | The mode the trap came from: 0 for U-mode, 1 for S-mode |
| `sstatus.SIE` | Cleared, so no interrupt arrives inside the handler |

Then it jumps to the address in `stvec`. `sret` does the reverse: it jumps to `sepc` in the mode held in `SPP`.

The hart saves no general-purpose register and doesn’t switch stacks. Both are the kernel’s job.

## Finding a stack

The handler has to save 31 registers before it can use any of them, and it needs a stack to save them on. It can’t use the current `sp`. A trap from U-mode arrives with the user’s stack pointer, and a trap from the kernel might be the kernel stack overflowing.

`sscratch` is a register the hart never touches, set aside for this. mret keeps in it the stack pointer the next trap should start on.

| While the hart runs | `sscratch` holds |
|---|---|
| Kernel code | The top of the hart’s trap stack |
| A process | The hart’s kernel stack pointer |

The first instruction of the handler swaps `sp` and `sscratch`. That takes one instruction, no free register, and no test.

From `src/trap.rs`:

```rust
"trap_entry:",
"csrrw sp, sscratch, sp",
"addi sp, sp, -{frame_size}",
for_each_register!(r"sd x\n, (\n-1)*8(sp)"),
"ld t1, {frame_size}+{kernel_sscratch}(sp)",
"ld tp, {frame_size}+{hart_id}(sp)",
"csrrw t0, sscratch, t1",
"sd t0, 8(sp)",
"csrr t0, sepc",
"sd t0, {sepc}(sp)",
"mv a0, sp",
"call {handler}",
```

## The trap frame

The handler pushes a `TrapFrame`: registers `x1` to `x31`, then `sepc`. It saves all of them, including the ones a C function would be free to clobber, because they belong to the interrupted program.

```rust
#[repr(C)]
pub struct TrapFrame {
    registers: [usize; 31],
    sepc: usize,
}
```

Above the frame sit two words the handler needs to become the kernel again: the value `sscratch` holds during kernel code, and the hart’s ID. `trap::init` writes them at the top of the trap stack. `enter_user` pushes a copy on the kernel stack before it drops to U-mode. So the handler finds them at the same offset on either stack.

It loads the hart ID into `tp`. While a process runs, `tp` is the process’s register, so the kernel can’t rely on it surviving.

## The handler

The assembly calls `trap_handler` in Rust with a pointer to the frame. It reads `scause` and dispatches.

| Cause | From | What the kernel does |
|---|---|---|
| Timer interrupt | U-mode | Re-arms the timer and switches to the next process |
| External interrupt | U-mode | Asks the PLIC which device, and runs its driver |
| Software interrupt | U-mode | Clears it; another hart sent it as a wake-up |
| `ecall` | U-mode | Runs the system call |
| Page fault | U-mode | Resolves it, or ends the process |
| Breakpoint | S-mode | Prints the address and skips the instruction |
| Anything else | Either | Panics with the cause, `sepc`, and `stval` |

A fault in kernel code is a kernel bug, so it panics. If `stval` is in the guard page under the hart’s kernel stack, the message says so, and a stack overflow reads as one.

## Returning

The frame is everything a process needs to resume. The handler changes where a trap returns by writing to it.

| To do this | The handler |
|---|---|
| Return a value from a system call | Writes `a0` in the frame |
| Skip the `ecall` instruction | Adds 4 to the frame’s `sepc` |
| Retry a faulting instruction | Leaves the frame alone |
| Switch to another process | Replaces the whole frame with that process’s |

The last row is the context switch. The handler copies the current frame into the process it belongs to and copies the next process’s frame onto the stack. The return path doesn’t know the difference.

```rust
"csrr t0, sstatus",
"andi t0, t0, {spp}",
"bnez t0, trap_return",
"addi t0, sp, {frame_size}",
"csrw sscratch, t0",
"trap_return:",
"ld t0, {sepc}(sp)",
"csrw sepc, t0",
for_each_register!(r"ld x\n, (\n-1)*8(sp)"),
"ld sp, 8(sp)",
"sret",
```

If the trap returns to U-mode, the kernel stack pointer goes back into `sscratch` for the next trap. Then the registers are restored, `sp` last, and `sret` returns.

## Which stack

| Trap taken from | Runs on |
|---|---|
| U-mode | The hart’s kernel stack |
| S-mode | The hart’s trap stack, from its top |
| S-mode, already on the trap stack | The trap stack again, from its top |

The third case overwrites the frame of the trap in progress. That loses nothing. Interrupts are masked in the handler, so a trap taken there is an exception, and every exception from S-mode ends in a panic. The outer trap never resumes.

`sstatus` isn’t in the frame for the same reason. Every process runs with the same `sstatus`, and the kernel never returns from a nested trap.

## Trade-offs

- **One entry point.** `stvec` is in direct mode, so every cause goes through the same code and a `match` on `scause`. Vectored mode jumps to a different address per interrupt, which saves the dispatch on hot paths.
- **Saving everything.** Each trap stores and reloads 31 registers, even for a system call where the caller-saved ones could be dropped. One frame layout for every cause is what lets the scheduler swap frames freely. The floating-point registers aren’t saved at all, so user programs can’t use them.
- **No nested traps.** The kernel runs with interrupts off from entry to `sret`. A long system call delays every interrupt on that hart. Linux re-enables interrupts inside most system calls and can preempt kernel code.
- **A separate trap stack.** It costs 16 KiB per hart and exists for one case: reporting a kernel stack overflow. Without it, that fault would try to push a frame on the stack that just overflowed.

## References

- The privileged specification describes trap entry, `sret`, and the supervisor registers. [Supervisor-level ISA](https://docs.riscv.org/reference/isa/priv/supervisor.html)
- xv6 handles the same problem with a trampoline page and a per-process trap frame, since its kernel isn’t mapped in user page tables. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf), chapter 4 · [xv6 `kernel/trampoline.S`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/trampoline.S)
- Stephen Marz’s trap chapter stays in machine mode and introduces the `mscratch` swap. [The Adventures of OS, chapter 4](https://osblog.stephenmarz.com/ch4.html)
