#![no_std]
#![no_main]

mod boot;
mod uart;

use core::arch::asm;
use core::panic::PanicInfo;
use uart::println;

extern "C" fn kmain(hart_id: usize, dtb: usize) -> ! {
    uart::init();
    println!("mret: kernel running in S-mode on hart {hart_id}");
    println!("device tree at {dtb:#x}");
    halt()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!("{info}");
    halt()
}

fn halt() -> ! {
    loop {
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}
