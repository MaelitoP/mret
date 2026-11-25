use core::fmt::{self, Write};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::lock::SpinLock;

const RBR: usize = 0;
const THR: usize = 0;
const IER: usize = 1;
const FCR: usize = 2;
const LCR: usize = 3;
const LSR: usize = 5;
const IER_RX_AVAILABLE: u8 = 1 << 0;
const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THR_EMPTY: u8 = 1 << 5;

const INPUT_CAPACITY: usize = 256;

/// 0 until `init`: there is no console yet, and no device is at address 0.
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Held for a whole `print`, so that the lines of two harts do not mix. Nothing is locked while
/// it is held.
static OUTPUT: SpinLock<Uart> = SpinLock::new(Uart);

/// An innermost lock, as the block driver's is: nothing is locked while it is held, and it is
/// never held across a wait.
static INPUT: SpinLock<Input> = SpinLock::new(Input::new());

/// The bytes received and not read yet, oldest first.
struct Input {
    bytes: [u8; INPUT_CAPACITY],
    start: usize,
    length: usize,
}

impl Input {
    const fn new() -> Self {
        Self {
            bytes: [0; INPUT_CAPACITY],
            start: 0,
            length: 0,
        }
    }

    /// Drops `byte` when `INPUT_CAPACITY` bytes are waiting.
    fn push(&mut self, byte: u8) {
        if self.length < INPUT_CAPACITY {
            self.bytes[(self.start + self.length) % INPUT_CAPACITY] = byte;
            self.length += 1;
        }
    }

    fn pop(&mut self) -> Option<u8> {
        self.length = self.length.checked_sub(1)?;
        let byte = self.bytes[self.start];
        self.start = (self.start + 1) % INPUT_CAPACITY;
        Some(byte)
    }
}

fn reg(offset: usize) -> *mut u8 {
    ptr::with_exposed_provenance_mut(BASE.load(Ordering::Relaxed) + offset)
}

fn read(offset: usize) -> u8 {
    // SAFETY: `init` set BASE to the NS16550A's MMIO block. Before `init` only `print` and
    // `print_bytes` can be called, and they stop when BASE is 0.
    unsafe { reg(offset).read_volatile() }
}

fn write(offset: usize, value: u8) {
    // SAFETY: same MMIO block as `read`.
    unsafe { reg(offset).write_volatile(value) }
}

/// Until this runs, `print` drops its output.
///
/// # Safety
///
/// `base` must be the address of the NS16550A's MMIO block, and the block must be identity-mapped
/// once paging is on.
pub unsafe fn init(base: usize) {
    BASE.store(base, Ordering::Relaxed);
    // QEMU ignores the baud divisor; real hardware also needs DLL/DLM set.
    write(LCR, 0b11);
    write(FCR, 1);
    write(IER, IER_RX_AVAILABLE);
}

fn put(byte: u8) {
    while read(LSR) & LSR_THR_EMPTY == 0 {}
    write(THR, byte);
}

fn try_get() -> Option<u8> {
    (read(LSR) & LSR_DATA_READY != 0).then(|| read(RBR))
}

// The interrupt is level-triggered: it stays asserted until the receive FIFO is empty, so a
// byte the buffer has no room for is still read.
pub fn handle_interrupt() {
    let mut input = INPUT.lock();
    while let Some(byte) = try_get() {
        input.push(byte);
    }
}

/// Moves the oldest bytes received to the start of `destination` and returns how many: fewer
/// than its length when no more has arrived.
pub fn read_input(destination: &mut [u8]) -> usize {
    let mut input = INPUT.lock();
    let mut count = 0;
    for slot in destination {
        let Some(byte) = input.pop() else { break };
        *slot = byte;
        count += 1;
    }
    count
}

struct Uart;

impl Uart {
    fn put_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte == b'\n' {
                put(b'\r');
            }
            put(byte);
        }
    }
}

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.put_bytes(s.as_bytes());
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    if BASE.load(Ordering::Relaxed) != 0 {
        let _ = OUTPUT.lock().write_fmt(args);
    }
}

/// `print` without `OUTPUT`, for the panic handler only: a panic can start while this hart or
/// another holds the lock, and its message may land inside another hart's line.
pub fn print_from_panic(args: fmt::Arguments) {
    if BASE.load(Ordering::Relaxed) != 0 {
        let _ = Uart.write_fmt(args);
    }
}

/// Prints bytes that need not be UTF-8, with the same `\n` to `\r\n` translation as `print`.
pub fn print_bytes(bytes: &[u8]) {
    if BASE.load(Ordering::Relaxed) != 0 {
        OUTPUT.lock().put_bytes(bytes);
    }
}

macro_rules! println {
    ($($arg:tt)*) => {
        $crate::uart::print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
pub(crate) use println;
