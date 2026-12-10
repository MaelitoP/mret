# Several harts

Run `cargo run -- -smp 4` to boot with four harts. Hart 0 sets up the kernel and starts the others. After that, any hart can run a ready process or go idle when there’s no work.

Harts share the scheduler, allocators, and devices, so access to that state needs coordination. Each hart also caches address translations. The kernel has to account for those when it changes a mapping or moves a process.

## Per-hart state

| Per hart | Shared |
|---|---|
| Registers, including `satp`, `stvec`, and `sscratch` | Kernel image and statics |
| Kernel stack and trap stack | Page allocator and heap |
| Timer compare register (`stimecmp`) | Scheduler table |
| PLIC context | Kernel page tables |
| Current process | Devices |

`_start` reads the hart ID from `mhartid` in machine mode and puts it in `tp`. Kernel code leaves `tp` alone, and `hart::id()` reads it when it needs to find per-hart state.

In user mode, `tp` belongs to the process. On a trap, the entry code saves the user value in the trap frame and reloads the hart ID from the kernel stack.

## Starting secondary harts

Secondary harts wait in `_start` until hart 0 writes to their `msip` register. By then, hart 0 has built the kernel page tables and initialized the shared state the other harts need.

Each secondary hart enters `hart_main` in `src/hart.rs`.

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

Hart 0 publishes `KERNEL_SATP` with a `Release` store. When a secondary hart reads that value with `Acquire`, it gets the address space to activate and sees the writes hart 0 made before publishing it, including the driver addresses.

Hart 0 waits for each hart to report online before releasing the next one. That keeps the boot messages in hart order.

## Spinlocks

`SpinLock<T>` in `src/lock.rs` stores a value and an atomic owner field. The owner is either a hart ID or `UNLOCKED`.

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

The caller masks interrupts on its hart, then uses a compare-and-exchange to claim the lock. If another hart holds it, the caller spins. If the owner is the caller itself, the assertion points to the recursive lock attempt.

Interrupts stay masked while the guard is alive. Otherwise, a handler on the same hart could try to take the lock and spin forever, since the code holding it can’t resume until the handler returns. Dropping the guard releases the lock and restores the previous interrupt state. The guard stays on the hart that acquired it.

## Lock order

If two harts take the same locks in opposite orders, each can end up waiting for the other. When mret nests locks, it takes them in order from top to bottom.

| Order | Lock | Where it’s used |
|---:|---|---|
| 1 | Scheduler | Most system calls |
| 2 | Page allocator | Page operations and heap refills |
| 3 | Block request | Held across a disk read |
| 4 | Block device state, UART input | Also taken by interrupt handlers |
| 5 | UART output | Held while printing a line |

A hart can skip levels. The filesystem lock is held on its own, just long enough to copy out the mounted filesystem. The UART output lock comes last because code can print while holding any of the other locks. Holding it for a whole line keeps output from different harts from mixing on that line.

The heap lock also comes before the page allocator lock, since a refill needs a page. Code that already holds the page allocator lock has to avoid heap allocations. That’s why an address space stores its regions in a fixed array.

## Panics

A panic can happen inside `println!` while the UART output lock is held. The panic handler writes directly to the UART without taking a lock.

It also sets `PANICKING`. Other harts check the flag when they try to acquire a spinlock and halt if it’s set. A hart running user code sees the flag when its next timer trap reaches the scheduler lock.

## Address translations and instruction caches

A TLB shootdown asks another hart to discard cached address translations after a page table changes. mret avoids remote flushes by keeping each process address space active on at most one hart. Only the hart running the process changes its active mappings.

| Event | What happens |
|---|---|
| A page fault maps or unshares a page | The faulting hart updates the mapping and flushes its local TLB. |
| `fork` clears the parent’s write bits | The parent’s hart flushes locally. The child’s address space is still inactive. |
| A process exits | Its hart switches away from the address space and flushes before the tables are freed. |
| A process moves to another hart | The old hart flushes when switching away. The new hart flushes when activating the address space. |

The kernel page tables stay fixed after boot.

Instruction fetches need separate synchronization. `fence.i` affects only the hart that executes it. The loader finishes with a data fence to order its writes, and every hart executes `fence.i` before resuming a process. That covers the case where one hart loads a program and another runs it.

## Waking an idle hart

After `fork` makes a child ready, the scheduler can wake an idle hart in `wfi` with a supervisor software interrupt. mret uses ACLINT SSWI directly. Writing `1` to a hart’s SSWI register sets its pending bit.

```rust
pub fn wake_idle_harts(&self) {
    let idle = (0..hart::online_count()).filter(|&hart| self.current[hart].is_none());
    for hart in idle.take(self.ready_count()) {
        sswi::raise(hart);
    }
}
```

The interrupt tells the hart to check the scheduler table again. If another hart has already taken the work, it goes back to sleep.

The idle loop clears the pending bit **before** checking the table. If work is already queued, the check finds it. If an interrupt arrives after the check, it stays pending and wakes `wfi`. Clearing the bit after the check could lose that wakeup.

Without SSWI, an idle hart checks for work at its next timer tick.

## Trade-offs

- **Coarse spinlocks.** `exec` can hold the scheduler lock while it reads from disk. Other harts wait for that read before they can switch processes. Sleeping locks would let those harts do other work, but require a scheduler that can put a task to sleep and resume it.
- **One hart per address space.** Threads sharing an address space could run on different harts. Supporting that would require a way to invalidate stale translations on the other harts when a mapping changes.
- **`fence.i` on every resume.** This keeps the resume path simple. It also pays for instruction-fetch synchronization when the process resumes on the same hart and its code is unchanged.
- **Device ordering.** The lock orders access to shared memory. On real hardware, MMIO can require an explicit I/O fence too. For example, the last UART write from one hart could reach the device after the first write from the next hart. QEMU’s device model makes those writes visible immediately.

## References

- Chapter 6 of the xv6 book covers spinlocks, interrupt masking, and lock ordering. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/spinlock.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/spinlock.c)
- Mara Bos explains Rust atomics and what `Acquire` and `Release` guarantee. [Rust Atomics and Locks](https://marabos.nl/atomics/)
- The ACLINT specification defines the MSWI and SSWI devices. [RISC-V ACLINT](https://github.com/riscv/riscv-aclint)
- *Operating Systems: Three Easy Pieces* introduces locks and the problems they solve. [Locks](https://pages.cs.wisc.edu/~remzi/OSTEP/threads-locks.pdf)
