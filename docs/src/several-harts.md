# Several harts

`cargo run -- -smp 4` gives the machine four harts. Hart 0 boots the kernel, the others join, and from then on they’re equal. Each runs a process when one is ready and sleeps when none is.

Two problems come with that. Harts share the kernel’s data and can touch it at the same instant. And a hart caches things, such as address translations, that another hart can make stale.

## What each hart owns

| Per hart | Shared |
|---|---|
| Registers, including `satp`, `stvec`, and `sscratch` | The kernel image and its statics |
| A kernel stack and a trap stack | The page allocator and the heap |
| A timer (`stimecmp`) | The scheduler’s table |
| A PLIC context | The kernel’s page tables |
| The process it’s running | The devices |

The kernel needs to know which hart it’s on to find the right column. No supervisor register holds the hart ID, so `_start` copies it from `mhartid` into `tp`, and the kernel never writes `tp` again. `hart::id()` reads it.

While a process runs, `tp` belongs to the process. The trap entry saves it with the other registers and loads the hart ID back from the stack.

## Bringing a hart up

The secondary harts wait in `_start` until hart 0 writes to their `msip` register, as the boot chapter describes. Hart 0 does that after it has built the kernel’s address space and recorded what the others will need.

A released hart arrives in `hart_main` (`src/hart.rs`):

```rust
pub extern "C" fn hart_main() -> ! {
    trap::init();
    let satp = loop {
        match KERNEL_SATP.load(Ordering::Acquire) {
            0 => hint::spin_loop(),
            satp => break satp,
        }
    };
    unsafe { paging::activate(satp) };
    println!("hart {} running in S-mode", id());
    timer::init_hart();
    plic::init_hart();
    sswi::init_hart();
    // ...
}
```

The load of `KERNEL_SATP` does two jobs. It gives the hart the address space to switch to. And because hart 0 stores it with `Release` and this load uses `Acquire`, it guarantees the new hart sees everything hart 0 wrote to memory before the store, including the driver addresses.

Hart 0 releases one hart at a time and waits for each to report in. The boot lines come out in order whatever the host’s threads do.

## Spinlock

`SpinLock<T>` wraps a value that more than one hart uses (`src/lock.rs`). It stores the value and an `owner`: the ID of the hart holding it, or a sentinel when it’s free.

```rust
pub fn lock(&self) -> SpinLockGuard<'_, T> {
    let sstatus: usize;
    unsafe { asm!("csrrci {}, sstatus, {sie}", out(reg) sstatus, sie = const SSTATUS_SIE) };
    let this_hart = hart::id();
    loop {
        if PANICKING.load(Ordering::Relaxed) {
            hart::halt();
        }
        match self.owner.compare_exchange_weak(
            UNLOCKED,
            this_hart,
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(owner) => assert_ne!(owner, this_hart, "lock is already held by this hart"),
        }
        hint::spin_loop();
    }
    // ...
}
```

Taking the lock is one atomic compare-and-exchange: write my ID if the owner is “nobody”. If another hart holds it, the caller spins and tries again.

| Design choice | Reason |
|---|---|
| Interrupts are masked while the lock is held | An interrupt handler that needed the same lock would wait for code that can’t run until the handler returns |
| The owner is a hart ID, not a boolean | A hart that takes a lock it already holds gets a panic with the caller’s location, in place of a silent hang |
| The guard can’t move to another hart | Dropping it restores the interrupt state of the hart that took it |

Dropping the guard releases the lock. Rust’s borrow rules do the rest: the only way to reach the value is through a guard.

## Lock order

Two harts that take the same two locks in opposite orders can each end up waiting for the other forever. The kernel avoids it by always nesting its eight locks in one order.

| Order | Lock | Notes |
|---:|---|---|
| 1 | Scheduler | Held by most system calls |
| 2 | Page allocator | Also taken inside the heap’s lock, on a refill |
| 3 | Block request | Held for a whole disk read |
| 4 | Block device state, UART input | Taken by interrupt handlers |
| 5 | UART output | Nothing is locked while it’s held |

A hart may skip levels but never goes back up. The filesystem’s lock sits outside the order: it’s only ever held alone, for the one statement that copies the mounted filesystem out.

The UART output lock is innermost because a `println!` can happen anywhere. It’s held for a whole line, so two harts’ lines never interleave.

One consequence is easy to trip over. The heap takes the page allocator’s lock when it refills, so code holding the page allocator’s lock must not allocate from the heap. That’s why an address space keeps its regions in a fixed array.

## Panics

A panic can start anywhere, including inside a `println!` with the output lock held. So the panic handler takes no lock. It writes straight to the UART.

It also has to stop the other harts, and nothing can interrupt them. The handler sets a flag, and every `lock` call checks it first. A hart that sees the flag halts where it stands. Every hart reaches a lock at its next trap, so they all stop within a tick.

## No TLB shootdown

When a kernel changes a page table, harts that cached the old translation have to be told to drop it. That’s a TLB shootdown, and it needs an interrupt to every hart using the address space.

mret doesn’t have one. It avoids the need with a rule: a process’s address space is in the `satp` of at most one hart, the one running that process, and only that hart changes it.

| Event | Why one hart is enough |
|---|---|
| A page fault maps or unshares a page | It runs on the hart running the process, which flushes its own TLB |
| `fork` clears W in the parent’s entries | Same; the child’s address space isn’t active anywhere yet |
| A process exits | Its hart switches `satp` away first, which flushes, then frees |
| A process moves to another hart | Each hart’s `satp` write flushes that hart |

The kernel’s own page tables never change after boot, so idle harts can’t hold anything stale either.

Instruction caches need one more step. `fence.i` only affects the hart that runs it, and a program may be loaded by one hart and run by another. So every resume of a process runs `fence.i`, and the loader ends with a data fence so the other hart’s `fence.i` covers its writes.

## Waking an idle hart

When `fork` makes a new process ready, an idle hart should take it right away. Idle harts sleep in `wfi`, so something has to wake one.

The kernel sends a supervisor software interrupt. With no firmware to ask, it comes from a device: the ACLINT SSWI has one register per hart, and writing 1 to it sets that hart’s pending bit.

```rust
pub fn wake_idle_harts(&self) {
    let idle = (0..hart::online_count()).filter(|&hart| self.current[hart].is_none());
    for hart in idle.take(self.ready_count()) {
        sswi::raise(hart);
    }
}
```

The interrupt carries no data. It means “look at the table again”. A hart that wakes and finds nothing goes back to sleep, and that costs nothing.

The idle loop clears its pending bit before it checks the table, never after. An interrupt sent after the clear is either for a process the check will find or still pending when the hart reaches `wfi`, which then returns at once. Clearing after the check could lose one.

Without an SSWI device, the write does nothing and an idle hart picks the child up at its next timer tick.

## Trade-offs

- **Spinning.** A hart waiting for a lock burns cycles. Some locks are held across a disk read, which is long. Linux uses spinlocks only for short sections and sleeping locks for the rest, which needs a way to put a thread to sleep.
- **Few, coarse locks.** One lock covers the whole scheduler, so `exec` on one hart holds up every context switch on the others while it reads from disk. Finer locks scale better and are much harder to order correctly.
- **No shootdown.** The single-owner rule rules out threads, since two threads of one process would share an address space on two harts. Adding them means adding shootdowns first.
- **`fence.i` on every resume.** It’s only needed when a process changes harts or its code was just loaded, and it empties the instruction cache every time.
- **Memory ordering on real hardware.** A lock’s release orders memory, not device writes. On QEMU a device write takes effect at once. On hardware, the last byte one hart sends to the UART could land after the next hart’s first without an explicit I/O fence.

## References

- The xv6 book’s locking chapter covers spinlocks, lock ordering, and why interrupts are disabled under a lock. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf), chapter 6 · [xv6 `kernel/spinlock.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/spinlock.c)
- Mara Bos’s book explains atomics and memory ordering in Rust, including what `Acquire` and `Release` promise. [Rust Atomics and Locks](https://marabos.nl/atomics/)
- The ACLINT specification defines the MSWI and SSWI devices. [RISC-V ACLINT](https://github.com/riscv/riscv-aclint)
- *Operating Systems: Three Easy Pieces* introduces locks and the problems of concurrent data structures. [Locks](https://pages.cs.wisc.edu/~remzi/OSTEP/threads-locks.pdf)
