#![no_std]
#![no_main]

mod boot;
mod plic;
mod timer;
mod trap;
mod uart;

use core::arch::asm;
use core::panic::PanicInfo;
use uart::println;

extern "C" fn kmain(hart_id: usize, dtb: usize) -> ! {
    uart::init();
    trap::init();
    println!("mret: kernel running in S-mode on hart {hart_id}");
    println!("device tree at {dtb:#x}");
    timer::init();
    plic::init();
    trap::enable_interrupts();
    halt()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    trap::disable_interrupts();
    // wfi wakes on any interrupt enabled in sie even with SIE clear, and the timer stays pending forever.
    unsafe { asm!("csrw sie, zero") };
    println!("{info}");
    halt()
}

fn halt() -> ! {
    loop {
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}
