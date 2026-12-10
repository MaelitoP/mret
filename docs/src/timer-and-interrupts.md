# Timer and interrupts

The timer lets the kernel take control from a process that never yields. Device interrupts tell it when input arrives or a disk read finishes. Both reach the kernel in S-mode.

## Timer

mret uses the RISC-V Sstc extension. Each hart has its own `stimecmp` register, which the kernel can write from S-mode. The supervisor timer interrupt becomes pending when `time` reaches that deadline.

The device tree gives the rate of the `time` counter, 10 MHz on QEMU’s `virt` machine. `timer::arm` reads the counter and sets a deadline one second ahead.

From `src/timer.rs`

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

On a timer trap, the handler moves the deadline into the future to clear the pending interrupt, then asks the scheduler to pick the next process. It sets the deadline from the current time, so a late tick shifts the next one back.

## PLIC

The UART and VirtIO devices signal the platform-level interrupt controller (PLIC). It raises a supervisor external interrupt on a hart when a pending source is enabled for that hart’s S-mode context and its priority is above the context’s threshold.

| Source | Device |
|---:|---|
| 1–8 | VirtIO MMIO slots |
| 10 | UART |

On QEMU’s `virt` machine, each hart has a machine-mode context and a supervisor-mode context. Each context has its own enable bits, priority threshold, and claim/complete register.

```mermaid
flowchart LR
    uart["UART"] -->|"Source 10"| plic["PLIC"]
    disk["VirtIO disk"] -->|"Source 8 in this setup"| plic
    plic -->|"External interrupt"| hart["Hart in S-mode"]
    hart -->|"Claim and complete"| plic
```

The handler reads the claim register to get the source and clear its pending bit in the PLIC. It calls the driver, then completes the interrupt by writing the source number back. Completion lets the controller accept another interrupt from that source.

From `src/trap.rs`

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

Multiple contexts can enable the same source, and the first one to claim a pending interrupt gets it. mret routes each source to one hart at a time. Hart 0 handles UART input. The hart waiting for a disk request handles its completion interrupt.

## Console input

The UART handler drains the receive FIFO before completing the interrupt. If bytes are still waiting in the FIFO, the UART can raise the interrupt again as soon as the handler completes it.

The handler puts the bytes in a 256-byte ring buffer protected by a lock. When the buffer is full, new bytes are dropped. The `read` system call takes the oldest bytes first.

The kernel leaves echo and line editing to the shell. Input typed before a prompt stays in the buffer until the shell reads it.

## Waiting inside the kernel

The kernel keeps `sstatus.SIE` clear while it runs, so supervisor interrupts stay pending instead of entering a handler. An idle hart or one waiting for disk I/O can still use `wfi`. A pending interrupt can wake it if that interrupt is enabled in `sie`, even with `sstatus.SIE` clear.

```rust
pub fn wait_for_interrupt() {
    unsafe { asm!("wfi", options(nomem, nostack)) };
    external_interrupt();
}
```

After `wfi`, the kernel tries to claim a PLIC source. An external interrupt that becomes pending just before `wfi` can still wake the hart. The instruction can also return when there’s no external source to claim, so the caller rechecks whatever it was waiting for.

| Where the hart is | What happens |
|---|---|
| Running a process | The interrupt enters the kernel through `trap_handler`. |
| Waiting in the kernel | `wfi` returns. The kernel checks the PLIC, then the caller checks its wait condition. |
| Working in the kernel | The interrupt stays pending until the hart waits or returns to user mode. |

## Trade-offs

- **Sstc.** Writing `stimecmp` directly keeps timer setup in S-mode. On a hart without Sstc, mret would need a machine-mode timer handler or firmware such as OpenSBI to provide the SBI timer call.
- **One-second ticks.** I picked a long interval so context switches are easy to follow on the console. A CPU-bound process can keep its hart for about a second before the scheduler gets another turn.
- **Polling for input.** When the console buffer is empty, the shell yields and tries `read` again. A blocking `read` would need a way to sleep until the UART handler has bytes ready.
- **Fixed PLIC numbering.** The UART source and PLIC context layout are constants in mret. QEMU’s device tree describes them in `interrupts` and `interrupts-extended`.

## References

- The Sstc specification defines `stimecmp` and `menvcfg.STCE`. [RISC-V Sstc extension](https://github.com/riscv/riscv-time-compare)
- The PLIC specification covers contexts, priorities, and the claim/complete protocol. [RISC-V PLIC specification](https://github.com/riscv/riscv-plic-spec)
- Stephen Marz’s external interrupts chapter programs the PLIC from machine mode. [The Adventures of OS, chapter 5](https://osblog.stephenmarz.com/ch5.html)
- A register reference for the 16550 UART. [Serial UART information](https://www.lammertbies.nl/comm/info/serial-uart)
