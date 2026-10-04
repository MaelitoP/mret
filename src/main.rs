#![no_std]
#![no_main]

mod boot;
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

    unsafe { asm!("ebreak") };
    println!("back from the breakpoint");

    let mstatus: usize;
    unsafe { asm!("csrr {}, mstatus", out(reg) mstatus) };
    println!("unreachable: mstatus = {mstatus:#x}");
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
