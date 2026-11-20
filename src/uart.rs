use core::fmt::{self, Write};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

const RBR: usize = 0;
const THR: usize = 0;
const IER: usize = 1;
const FCR: usize = 2;
const LCR: usize = 3;
const LSR: usize = 5;
const IER_RX_AVAILABLE: u8 = 1 << 0;
const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THR_EMPTY: u8 = 1 << 5;

const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;

/// 0 until `init`: there is no console yet, and no device is at address 0.
static BASE: AtomicUsize = AtomicUsize::new(0);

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

// The interrupt is level-triggered: it stays asserted until the receive FIFO is empty.
pub fn handle_interrupt() {
    while let Some(byte) = try_get() {
        match byte {
            b'\r' => {
                put(b'\r');
                put(b'\n');
            }
            BACKSPACE | DELETE => {
                put(BACKSPACE);
                put(b' ');
                put(BACKSPACE);
            }
            _ => put(byte),
        }
    }
}

fn put_bytes(bytes: &[u8]) {
    for &byte in bytes {
        if byte == b'\n' {
            put(b'\r');
        }
        put(byte);
    }
}

struct Uart;

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        put_bytes(s.as_bytes());
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    if BASE.load(Ordering::Relaxed) != 0 {
        let _ = Uart.write_fmt(args);
    }
}

/// Prints bytes that need not be UTF-8, with the same `\n` to `\r\n` translation as `print`.
pub fn print_bytes(bytes: &[u8]) {
    if BASE.load(Ordering::Relaxed) != 0 {
        put_bytes(bytes);
    }
}

macro_rules! println {
    ($($arg:tt)*) => {
        $crate::uart::print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
pub(crate) use println;
