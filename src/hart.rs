use core::arch::asm;
use core::hint;
use core::ops::Range;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use memory::paging;

use crate::page::PAGE_SIZE;
use crate::plic;
use crate::scheduler;
use crate::sswi;
use crate::timer;
use crate::trap;
use crate::uart::println;

/// How many harts have stacks: `linker.ld` reserves `MAX_HARTS * HART_STACKS_SIZE` bytes for them. A
/// hart whose id is not below it never leaves `_start`.
pub const MAX_HARTS: usize = 8;
const TRAP_STACK_SIZE: usize = 16 << 10;
const KERNEL_STACK_SIZE: usize = 64 << 10;
/// What one hart has between `_stacks_start` and `_stacks_end`, in ascending order: its trap stack,
/// a guard page that is never mapped, its kernel stack.
pub const HART_STACKS_SIZE: usize = TRAP_STACK_SIZE + PAGE_SIZE + KERNEL_STACK_SIZE;

// The guard page is left out of a mapping that is made of whole pages.
const _: () = assert!(
    TRAP_STACK_SIZE.is_multiple_of(PAGE_SIZE) && KERNEL_STACK_SIZE.is_multiple_of(PAGE_SIZE)
);

// An ACLINT MSWI is one 32-bit `msip` register per hart, and a CLINT starts with them.
const MSIP_SIZE: usize = 4;

unsafe extern "C" {
    static _stacks_start: [u8; 0];
    static _stacks_end: [u8; 0];
}

/// 0 until hart 0 has built the kernel's address space. A hart that reads another value has
/// every store hart 0 made before it, the drivers' base addresses included.
static KERNEL_SATP: AtomicUsize = AtomicUsize::new(0);
/// The harts that reached the kernel, hart 0 included.
static ONLINE_HARTS: AtomicUsize = AtomicUsize::new(1);

/// The id of the hart that runs this code. `_start` puts it in `tp`, and `trap_entry` puts it back
/// on every trap, since `tp` is the process's while U-mode runs.
pub fn id() -> usize {
    let id: usize;
    // SAFETY: reading `tp` changes nothing.
    unsafe { asm!("mv {}, tp", out(reg) id, options(nomem, nostack, preserves_flags)) };
    id
}

fn hart_stacks_start(hart: usize) -> usize {
    assert!(hart < MAX_HARTS, "hart {hart} has no stacks");
    (&raw const _stacks_start).addr() + hart * HART_STACKS_SIZE
}

/// The end of the trap stack of `hart`, which grows down from it.
///
/// # Panics
///
/// If `hart` has no stacks: it is not below `MAX_HARTS`.
pub fn trap_stack_top(hart: usize) -> usize {
    hart_stacks_start(hart) + TRAP_STACK_SIZE
}

/// The end of the kernel stack of `hart`, which grows down from it.
///
/// # Panics
///
/// As for `trap_stack_top`.
pub fn kernel_stack_top(hart: usize) -> usize {
    hart_stacks_start(hart) + HART_STACKS_SIZE
}

/// The page under the kernel stack of `hart`, which the kernel's address space leaves unmapped.
///
/// # Panics
///
/// As for `trap_stack_top`.
pub fn stack_guard(hart: usize) -> Range<usize> {
    let start = trap_stack_top(hart);
    start..start + PAGE_SIZE
}

/// # Panics
///
/// If `linker.ld` does not reserve the stacks of `MAX_HARTS` harts.
pub fn assert_stacks_reserved() {
    let reserved = (&raw const _stacks_end).addr() - (&raw const _stacks_start).addr();
    assert_eq!(
        reserved,
        MAX_HARTS * HART_STACKS_SIZE,
        "linker.ld does not reserve the stacks of {MAX_HARTS} harts"
    );
}

/// How many harts run the kernel: the harts `0..online_count()`, since hart 0 releases the others
/// in the order of their ids.
pub fn online_count() -> usize {
    ONLINE_HARTS.load(Ordering::Acquire)
}

/// Records `satp`, the value of the kernel's address space, for the other harts to start in and
/// for every hart to idle in.
///
/// # Safety
///
/// The space must be active on this hart, and its tables must never be freed or written again.
pub unsafe fn publish_kernel_satp(satp: usize) {
    KERNEL_SATP.store(satp, Ordering::Release);
}

/// The value `satp` holds on a hart that runs no process.
///
/// # Panics
///
/// Before `publish_kernel_satp`.
pub fn kernel_satp() -> usize {
    let satp = KERNEL_SATP.load(Ordering::Acquire);
    assert_ne!(satp, 0, "the kernel's address space is not published");
    satp
}

/// Releases the harts 1 to `count - 1` that have stacks from `_start`, one at a time, and returns
/// once each has printed its line: the lines come in the order of the harts. It never returns if
/// a hart does not come up.
///
/// # Safety
///
/// `mswi` must be the address the kernel maps the harts' `msip` registers at, on a machine with
/// `count` harts numbered from 0. `publish_kernel_satp`, `timer::init` and `plic::init` must
/// have run: a released hart uses all three.
pub unsafe fn start_others(count: usize, mswi: usize) {
    for hart in 1..count.min(MAX_HARTS) {
        let msip = ptr::with_exposed_provenance_mut::<u32>(mswi + MSIP_SIZE * hart);
        // SAFETY: the caller guarantees the registers and that there is one for this hart.
        unsafe { msip.write_volatile(1) };
        while ONLINE_HARTS.load(Ordering::Acquire) != hart + 1 {
            hint::spin_loop();
        }
        // SAFETY: as above. The hart cleared `mie` before it left M-mode, so it does not need the
        // interrupt pending any more.
        unsafe { msip.write_volatile(0) };
    }
}

/// Stops this hart for good.
pub fn halt() -> ! {
    // `wfi` wakes on any interrupt enabled in `sie` even with `sstatus.SIE` clear, and a timer
    // that is not armed again stays pending.
    // SAFETY: clearing `sie` only masks interrupts.
    unsafe { asm!("csrw sie, zero") };
    loop {
        // SAFETY: `wfi` only stalls the hart.
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}

/// Where `_start` sends every hart but hart 0, in S-mode with `paging::BOOT_ROOT` in `satp`, on its
/// own kernel stack. The hart then runs processes as hart 0 does.
pub extern "C" fn hart_main() -> ! {
    trap::init();
    let satp = loop {
        match KERNEL_SATP.load(Ordering::Acquire) {
            0 => hint::spin_loop(),
            satp => break satp,
        }
    };
    // SAFETY: hart 0 published the kernel's address space, which maps everything the kernel
    // touches, this hart's stacks included, and is never freed or written again.
    unsafe { paging::activate(satp) };
    println!("hart {} running in S-mode", id());
    timer::init_hart();
    plic::init_hart();
    sswi::init_hart();
    ONLINE_HARTS.fetch_add(1, Ordering::Release);
    // SAFETY: `trap::init` ran, `sstatus.SIE` was never set, this hart holds no lock and `satp`
    // holds the kernel's address space.
    unsafe { scheduler::run() }
}
