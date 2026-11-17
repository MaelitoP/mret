#![no_std]
#![no_main]

extern crate alloc;

mod boot;
mod heap;
mod lock;
mod page;
mod paging;
mod plic;
mod test_device;
mod timer;
mod trap;
mod uart;
mod user;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::arch::asm;
use core::panic::PanicInfo;
use uart::println;

extern "C" fn kmain(hart_id: usize, dtb: usize) -> ! {
    uart::init();
    trap::init();
    println!("mret: kernel running in S-mode on hart {hart_id}");
    println!("device tree at {dtb:#x}");
    let mut pages = page::ALLOCATOR.lock();
    // SAFETY: called once, paging is off, nothing else uses free RAM, and QEMU's reset code passes
    // the device tree address. The address space activated below identity-maps free RAM, so it
    // stays reachable for as long as `ALLOCATOR` is used.
    *pages = unsafe { page::Allocator::new(dtb) };
    demonstrate_pages(&mut pages);
    let mut space =
        paging::AddressSpace::kernel(&mut pages).expect("free RAM holds the page tables");
    user::load(&mut space, &mut pages).expect("free RAM holds the user program");
    // SAFETY: `space` identity-maps the kernel image, all of RAM except the guard page under the
    // kernel stack, and the UART, PLIC and test device blocks, which is everything the kernel
    // touches.
    unsafe { space.activate() };
    // `enter_user` never returns: a guard still alive there would keep the lock held forever.
    drop(pages);
    println!("paging on (Sv39, identity-mapped)");
    demonstrate_heap();
    timer::init();
    plic::init();
    // SAFETY: `trap::init` ran, `sstatus.SIE` was never set, and `user::load` mapped the entry
    // point and the stack in the active address space.
    unsafe { trap::enter_user(user::ENTRY, user::STACK_TOP) }
}

fn demonstrate_pages(pages: &mut page::Allocator) {
    let first = pages.alloc().expect("free RAM is not empty");
    let second = pages.alloc().expect("free RAM is not empty");
    println!("allocated pages at {first:p} and {second:p}");
    // SAFETY: `first` comes from `alloc` and is not used again.
    unsafe { pages.free(first) };
    let reused = pages.alloc().expect("free RAM is not empty");
    assert_eq!(reused, first, "freed page was not reused");
    // SAFETY: `reused` comes from `alloc`, and `free` left the list link in its first word.
    let first_word = unsafe { reused.cast::<usize>().read() };
    assert_eq!(first_word, 0, "reused page was not zeroed");
    println!("freed {first:p}, next allocation reuses {reused:p}");
    // SAFETY: both pages come from `alloc` and are not used again.
    unsafe {
        pages.free(second);
        pages.free(reused);
    }
}

fn demonstrate_heap() {
    let boxed = Box::new(42u64);
    let first = &raw const *boxed;
    println!("boxed {boxed} at {first:p}");
    drop(boxed);
    let reused = Box::new(7u64);
    assert_eq!(&raw const *reused, first, "freed block was not reused");
    println!("freed the box, next box reuses {reused:p}");
    // Pushed one at a time so the vector grows through realloc.
    let mut squares = Vec::new();
    for n in 0..100u64 {
        squares.push(n * n);
    }
    println!(
        "vector of {} squares at {:p}, sum {}",
        squares.len(),
        squares.as_ptr(),
        squares.iter().sum::<u64>()
    );
    let mut page_sized = Vec::<u8>::with_capacity(page::PAGE_SIZE);
    assert!(
        page_sized.try_reserve_exact(page::PAGE_SIZE + 1).is_err(),
        "a request above one page was served"
    );
    println!("a request above one page fails");
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    trap::disable_interrupts();
    // wfi wakes on any interrupt enabled in sie even with SIE clear, and the timer stays pending forever.
    unsafe { asm!("csrw sie, zero") };
    println!("{info}");
    if cfg!(feature = "boot-test") {
        test_device::power_off(test_device::ExitCode::Failure);
    }
    halt()
}

fn halt() -> ! {
    loop {
        unsafe { asm!("wfi", options(nomem, nostack)) };
    }
}
