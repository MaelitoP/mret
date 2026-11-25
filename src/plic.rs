use core::arch::asm;
use core::num::NonZeroU32;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::hart;

const PRIORITY_BASE: usize = 0;
const ENABLE_BASE: usize = 0x2000;
const ENABLE_STRIDE: usize = 0x80;
const THRESHOLD_BASE: usize = 0x20_0000;
const THRESHOLD_STRIDE: usize = 0x1000;
const CLAIM_OFFSET: usize = 4;
const SIE_SEIE: usize = 1 << 9;
const SOURCE_COUNT: u32 = 1024;
const SOURCES_PER_ENABLE_WORD: u32 = 32;

/// An interrupt source of the PLIC: 1 to 1023. Source 0 means "no interrupt".
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Source(NonZeroU32);

impl Source {
    pub const UART: Self = Self::new(10).unwrap();

    pub const fn new(number: u32) -> Option<Self> {
        if number >= SOURCE_COUNT {
            return None;
        }
        match NonZeroU32::new(number) {
            Some(number) => Some(Self(number)),
            None => None,
        }
    }

    pub const fn number(self) -> u32 {
        self.0.get()
    }
}

static BASE: AtomicUsize = AtomicUsize::new(0);

fn reg(offset: usize) -> *mut u32 {
    ptr::with_exposed_provenance_mut(BASE.load(Ordering::Relaxed) + offset)
}

fn read(offset: usize) -> u32 {
    // SAFETY: `init` set BASE to the PLIC's MMIO block, identity-mapped once paging is on, and
    // nothing reaches the PLIC before `init`.
    unsafe { reg(offset).read_volatile() }
}

fn write(offset: usize, value: u32) {
    // SAFETY: same MMIO block as `read`.
    unsafe { reg(offset).write_volatile(value) }
}

// QEMU virt gives each hart two PLIC contexts, M-mode's then S-mode's.
fn context() -> usize {
    2 * hart::id() + 1
}

fn threshold_register() -> usize {
    THRESHOLD_BASE + THRESHOLD_STRIDE * context()
}

fn claim_register() -> usize {
    threshold_register() + CLAIM_OFFSET
}

fn enable_word(source: Source) -> (usize, u32) {
    let number = source.number();
    let word =
        ENABLE_BASE + ENABLE_STRIDE * context() + 4 * (number / SOURCES_PER_ENABLE_WORD) as usize;
    (word, 1 << (number % SOURCES_PER_ENABLE_WORD))
}

/// Records the PLIC's address and sends the UART's interrupt to this hart. Hart 0 calls it once,
/// before the other harts start.
///
/// # Safety
///
/// `base` must be the address of the PLIC's MMIO block, and the block must be identity-mapped.
pub unsafe fn init(base: usize) {
    BASE.store(base, Ordering::Relaxed);
    enable(Source::UART);
}

/// Lets the sources enabled in this hart's context interrupt it. Each hart calls it once, after
/// `init`.
pub fn init_hart() {
    write(threshold_register(), 0);
    // SAFETY: the hart installed stvec before calling this, and trap_handler handles the
    // external interrupt.
    unsafe { asm!("csrs sie, {}", in(reg) SIE_SEIE) };
}

/// Lets `source` interrupt this hart. Call it after `init`.
pub fn enable(source: Source) {
    // A source only interrupts if its priority is above the threshold; priority 0 means never.
    write(PRIORITY_BASE + 4 * source.number() as usize, 1);
    let (word, bit) = enable_word(source);
    write(word, read(word) | bit);
}

/// Stops `source` from interrupting this hart.
pub fn disable(source: Source) {
    let (word, bit) = enable_word(source);
    write(word, read(word) & !bit);
}

/// The source that interrupts this hart, masked until `complete`.
pub fn claim() -> Option<Source> {
    Source::new(read(claim_register()))
}

pub fn complete(source: Source) {
    write(claim_register(), source.number());
}
