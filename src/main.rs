#![no_std]
#![no_main]

extern crate alloc;

mod boot;
mod device_tree;
mod elf;
mod heap;
mod lock;
mod page;
mod paging;
mod plic;
mod process;
mod scheduler;
mod syscall;
mod test_device;
mod timer;
mod trap;
mod uart;
mod user;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::arch::asm;
use core::ops::Range;
use core::panic::PanicInfo;
use device_tree::DeviceTree;
use elf::Elf;
use uart::println;

const MIB: usize = 1 << 20;
// One process per entry, which writes it.
const PROCESS_TEXTS: [&str; 2] = ["hello from process 0\n", "hello from process 1\n"];

unsafe extern "C" {
    static _text_start: [u8; 0];
    static _free_ram_start: [u8; 0];
}

/// What the device tree says about the machine.
struct Platform {
    ram: Range<usize>,
    timebase_frequency: usize,
    uart: Range<usize>,
    plic: Range<usize>,
    test_device: Range<usize>,
    device_tree: Range<usize>,
}

/// Reads the device tree, and sets up the UART and the test device as soon as it finds them: an
/// error before the UART is found has nowhere to be printed.
///
/// # Safety
///
/// `dtb` must be the address of a device tree blob that describes this machine, and nothing may
/// write to the blob during the call.
unsafe fn probe(dtb: usize) -> Result<Platform, device_tree::Error> {
    // SAFETY: the caller guarantees the blob.
    let tree = unsafe { DeviceTree::from_addr(dtb) }?;
    let uart = tree.mmio("ns16550a")?;
    // SAFETY: the tree describes this machine, and `AddressSpace::kernel` maps `Platform::uart`.
    unsafe { uart::init(uart.start) };
    let test_device = tree.mmio("sifive,test0")?;
    // SAFETY: as for the UART, with `Platform::test_device`.
    unsafe { test_device::init(test_device.start) };
    Ok(Platform {
        ram: tree.memory()?,
        timebase_frequency: tree.timebase_frequency()?,
        uart,
        plic: tree.mmio("riscv,plic0")?,
        test_device,
        device_tree: dtb..dtb + tree.size(),
    })
}

extern "C" fn kmain(hart_id: usize, dtb: usize) -> ! {
    trap::init();
    // SAFETY: QEMU's reset code passes the address of the device tree it built for this machine,
    // and only this hart runs.
    let platform =
        unsafe { probe(dtb) }.unwrap_or_else(|error| panic!("device tree at {dtb:#x}: {error}"));
    println!("mret: kernel running in S-mode on hart {hart_id}");
    let ram = &platform.ram;
    println!(
        "device tree at {dtb:#x}: RAM {:#x}..{:#x} ({} MiB), timebase {} Hz",
        ram.start,
        ram.end,
        (ram.end - ram.start) / MIB,
        platform.timebase_frequency
    );
    println!(
        "uart at {:#x}, plic at {:#x}, test device at {:#x}",
        platform.uart.start, platform.plic.start, platform.test_device.start
    );
    assert!(
        ram.start <= (&raw const _text_start).addr()
            && (&raw const _free_ram_start).addr() <= ram.end,
        "the kernel image is outside RAM"
    );
    let mut pages = page::ALLOCATOR.lock();
    // SAFETY: called once, paging is off, the device tree says RAM ends at `ram.end`, and nothing
    // but the device tree blob uses it above the kernel image. The kernel's address space
    // activated below, and every process's space that shares its tables, identity-map free RAM, so
    // it stays reachable for as long as `ALLOCATOR` is used.
    *pages = unsafe { page::Allocator::new(ram.end, platform.device_tree.clone()) };
    demonstrate_pages(&mut pages);
    let kernel_space = paging::AddressSpace::kernel(&mut pages, &platform)
        .expect("free RAM holds the page tables");
    // SAFETY: `kernel_space` identity-maps the kernel image, all of RAM except the guard page
    // under the kernel stack, and the UART, PLIC and test device blocks, which is everything the
    // kernel touches.
    unsafe { kernel_space.activate() };
    let program = Elf::parse(user::PROGRAM, user::SEGMENT_RANGE)
        .unwrap_or_else(|error| panic!("user program: {error}"));
    let processes = PROCESS_TEXTS.map(|text| {
        process::Process::new(&kernel_space, &mut pages, &program, text.as_bytes())
            .expect("free RAM holds the process")
    });
    // The scheduler's table grows on the heap, which locks `page::ALLOCATOR` to refill, and
    // `scheduler::run` never returns: a guard still alive there would keep the lock held forever.
    drop(pages);
    println!("paging on (Sv39, identity-mapped)");
    println!(
        "user program: entry {:#x}, stack top {:#x}",
        program.entry(),
        user::STACK_TOP
    );
    demonstrate_refused_elf();
    for (index, process) in processes.into_iter().enumerate() {
        println!("created process {index}: satp {:#x}", process.satp());
        // SAFETY: `process` was built from `kernel_space`, which is active.
        unsafe { scheduler::SCHEDULER.lock().add(process) };
    }
    demonstrate_heap();
    timer::init(platform.timebase_frequency);
    // SAFETY: the device tree describes this machine, and `kernel_space` maps `platform.plic`.
    unsafe { plic::init(platform.plic.start) };
    // SAFETY: `trap::init` ran and `sstatus.SIE` was never set.
    unsafe { scheduler::run() }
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

fn demonstrate_refused_elf() {
    // The headers without the segments they describe: the first one starts on the file's second
    // page.
    let truncated = user::PROGRAM
        .get(..page::PAGE_SIZE)
        .expect("the user program is longer than a page");
    let Err(error) = Elf::parse(truncated, user::SEGMENT_RANGE) else {
        panic!("a truncated ELF was accepted");
    };
    println!("refused a truncated ELF: {error}");
    let first_page = user::SEGMENT_RANGE.start..user::SEGMENT_RANGE.start + page::PAGE_SIZE;
    let Err(error) = Elf::parse(user::PROGRAM, first_page) else {
        panic!("an ELF larger than its allowed addresses was accepted");
    };
    println!("refused an ELF larger than its allowed addresses: {error}");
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
