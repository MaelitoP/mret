use core::fmt::{self, Write};
use core::ptr;

const BASE: usize = 0x1000_0000;
const THR: usize = 0;
const FCR: usize = 2;
const LCR: usize = 3;
const LSR: usize = 5;
const LSR_THR_EMPTY: u8 = 1 << 5;

fn reg(offset: usize) -> *mut u8 {
    ptr::with_exposed_provenance_mut(BASE + offset)
}

fn read(offset: usize) -> u8 {
    // SAFETY: BASE is the NS16550A MMIO block of QEMU's virt machine, and paging is off.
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
}

fn put(byte: u8) {
    while read(LSR) & LSR_THR_EMPTY == 0 {}
    write(THR, byte);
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
