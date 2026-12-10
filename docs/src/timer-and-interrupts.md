# Timer and interrupts

A kernel that only ran when a process asked would never get the processor back from a loop. The timer interrupt takes it back on a schedule. Device interrupts tell the kernel that a key was pressed or a disk read finished.

Both reach S-mode directly. No machine-mode code runs after boot.

## Timer

mret uses the Sstc extension. S-mode writes a deadline to `stimecmp`, and the hart raises the supervisor timer interrupt for as long as `time >= stimecmp`. Each hart has its own `stimecmp`.

`time` counts at the frequency the device tree gives, 10 MHz on QEMU. `timer::arm` sets the deadline one second ahead.

From `src/timer.rs`:

```rust
pub fn arm() {
    let ticks_per_second = TICKS_PER_SECOND.load(Ordering::Relaxed);
    let now: usize;
    unsafe {
        asm!("rdtime {}", out(reg) now);
        asm!("csrw stimecmp, {}", in(reg) now + ticks_per_second);
    }
}
```

Writing `stimecmp` is also what clears the pending interrupt. The handler has to re-arm before it returns, or the hart traps again at once.

On a tick, the trap handler re-arms the timer and asks the scheduler to switch to the next process. A late tick pushes the next one back. The timer never fires a burst to catch up.

## PLIC

Devices don’t interrupt a hart directly. Their lines go to the PLIC, the platform-level interrupt controller, which raises the supervisor external interrupt while an enabled source is pending.

| Source | Device |
|---:|---|
| 1 to 8 | VirtIO slots |
| 10 | UART |

Each hart has two PLIC contexts, one for M-mode and one for S-mode. A context has its own enable bits, a priority threshold, and a claim register.

```mermaid
flowchart LR
    uart["UART"] -->|"source 10"| plic["PLIC"]
    disk["Disk"] -->|"source 8"| plic
    plic -->|"external interrupt"| hart["Hart, S-mode context"]
    hart -->|"claim"| plic
    hart -->|"complete"| plic
```

Handling an interrupt takes three steps. The hart reads the claim register, which returns the pending source and masks it. It runs the driver. Then it writes the same number back to complete it.

From `src/trap.rs`:

```rust
fn external_interrupt() {
    let Some(source) = plic::claim() else { return };
    match source {
        plic::Source::UART => uart::handle_interrupt(),
        source if virtio_block::interrupt_source() == Some(source) => {
            virtio_block::handle_interrupt()
        }
        source => panic!("unexpected PLIC source {}", source.number()),
    }
    plic::complete(source);
}
```

A source interrupts every hart that has it enabled, and the first to claim it wins. mret enables each source on one hart only. The UART goes to hart 0 for good. The disk goes to whichever hart is waiting for a request, for the length of that request.

## Console input

The UART raises its line while its receive FIFO holds data. The handler reads bytes until the FIFO is empty, since leaving one would raise the interrupt again right after the completion.

Each byte goes into a ring buffer of 256 bytes behind a lock. A byte that arrives when the buffer is full is dropped. The `read` system call takes bytes out, oldest first.

The console is raw. The kernel doesn’t echo and knows nothing about lines. The process that reads a byte echoes it, so the shell does the echo and the line editing. Keys typed ahead of a prompt show up after the prompt.

## Waiting inside the kernel

The kernel runs with `sstatus.SIE` clear, so an interrupt never arrives as a trap while kernel code runs. That’s a problem when the kernel itself has to wait: for the disk, or in the idle loop for something to do.

`wfi` solves it. The instruction resumes as soon as an interrupt enabled in `sie` is pending, whatever `sstatus.SIE` holds. The kernel then handles the interrupt by hand.

```rust
pub fn wait_for_interrupt() {
    unsafe { asm!("wfi", options(nomem, nostack)) };
    external_interrupt();
}
```

The line stays pending until it’s claimed, so an interrupt raised just before the `wfi` isn’t lost. The function may return having handled nothing, so the caller loops on its own condition.

| Where the hart is | How an interrupt is handled |
|---|---|
| In a process | As a trap, through `trap_handler` |
| In the kernel, waiting | `wfi` returns and the kernel claims the source |
| In the kernel, working | It stays pending until one of the two above |

## Trade-offs

- **Sstc.** Programming `stimecmp` from S-mode needs no firmware. A hart without the extension would need a machine-mode handler that programs `mtimecmp` and forwards the interrupt, which is what OpenSBI provides through the SBI timer call.
- **A one-second tick.** A process that never yields keeps its hart for up to a second. That was fine for watching the scheduler work. Linux ticks 100 to 1000 times a second, or programs the timer for the next event it needs.
- **Polling console.** `read` never blocks. It returns 0 when nothing has arrived, and the shell calls `yield` and tries again. A blocking `read` would need a way to put a process to sleep and wake it from the interrupt handler.
- **Hardcoded numbering.** The UART’s source number and the layout of the PLIC contexts are constants. The device tree has both, in `interrupts` and `interrupts-extended`.

## References

- The Sstc specification is short and defines `stimecmp` and `menvcfg.STCE`. [RISC-V Sstc extension](https://github.com/riscv/riscv-time-compare)
- The PLIC specification covers sources, contexts, priorities, and the claim and complete protocol. [RISC-V PLIC specification](https://github.com/riscv/riscv-plic-spec)
- Stephen Marz’s chapter on external interrupts programs the same PLIC from machine mode. [The Adventures of OS, chapter 5](https://osblog.stephenmarz.com/ch5.html)
- The 16550 UART’s registers are documented in many places; this one is concise. [Serial UART information](https://www.lammertbies.nl/comm/info/serial-uart)
