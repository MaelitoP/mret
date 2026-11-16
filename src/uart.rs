use core::fmt::{self, Write};
use core::ops::Range;
use core::ptr;

const BASE: usize = 0x1000_0000;
pub const MMIO: Range<usize> = BASE..BASE + 0x100;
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

fn reg(offset: usize) -> *mut u8 {
    ptr::with_exposed_provenance_mut(BASE + offset)
}

fn read(offset: usize) -> u8 {
    // SAFETY: BASE is the NS16550A MMIO block of QEMU's virt machine, identity-mapped once paging is on.
    unsafe { reg(offset).read_volatile() }
}

fn write(offset: usize, value: u8) {
    // SAFETY: same MMIO block as `read`.
    unsafe { reg(offset).write_volatile(value) }
}

pub fn init() {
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

struct Uart;

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                put(b'\r');
            }
            put(byte);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    let _ = Uart.write_fmt(args);
}

macro_rules! println {
    ($($arg:tt)*) => {
        $crate::uart::print(format_args!("{}\n", format_args!($($arg)*)))
    };
}
pub(crate) use println;
