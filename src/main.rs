#![no_std]
#![no_main]

extern crate alloc;

mod benchmark;
mod boot;
mod filesystem;
mod hart;
mod heap;
mod lock;
mod page;
mod plic;
mod process;
mod scheduler;
mod sswi;
mod syscall;
mod test_device;
mod timer;
mod trap;
mod uart;
mod user;
mod virtio_block;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::hint;
use core::iter;
use core::ops::Range;
use core::panic::PanicInfo;
use device_tree::{DeviceTree, MmioDevice};
use filesystem::Filesystem;
use memory::paging::{self, KernelSpace, OutOfMemory, Permissions};
use process::Process;
use uart::println;

const MIB: usize = 1 << 20;
const FIRST_PROGRAM: &str = if cfg!(feature = "benchmark") {
    benchmark::PROGRAM
} else {
    "user"
};
// One process per entry, with the entry as its text. The benchmark's program must be the only
// process.
const PROCESS_TEXTS: &[&str] = if cfg!(feature = "benchmark") {
    &[""]
} else {
    &["hello from process 0\n", "hello from process 1\n"]
};
const _: () = assert!(PROCESS_TEXTS.len() <= scheduler::MAX_PROCESSES);

unsafe extern "C" {
    static _text_start: [u8; 0];
    static _rodata_start: [u8; 0];
    static _data_start: [u8; 0];
    static _free_ram_start: [u8; 0];
}

/// What the device tree says about the machine. Its ranges are physical addresses.
struct Platform {
    ram: Range<usize>,
    timebase_frequency: usize,
    hart_count: usize,
    uart: Range<usize>,
    plic: Range<usize>,
    /// The harts' `msip` registers, an ACLINT MSWI or the start of a CLINT. `None` on a machine
    /// with neither: the other harts then stay in `_start`.
    mswi: Option<Range<usize>>,
    /// `None` on a machine without an ACLINT SSWI: an idle hart then waits for its tick.
    sswi: Option<Range<usize>>,
    test_device: Range<usize>,
    block_device: Option<MmioDevice>,
    device_tree: Range<usize>,
}

/// Reads the device tree, and sets up the UART and the test device as soon as it finds them: an
/// error before the UART is found has nowhere to be printed.
///
/// # Safety
///
/// `dtb` must be the physical address of a device tree blob that describes this machine, nothing
/// may write to the blob during the call, and `satp` must hold `paging::BOOT_ROOT`, which maps
/// every device.
unsafe fn probe(dtb: usize) -> Result<Platform, device_tree::Error> {
    // SAFETY: the caller guarantees the blob.
    let tree = unsafe { DeviceTree::from_addr(paging::physical_to_virtual(dtb)) }?;
    let uart = tree.mmio("ns16550a")?;
    // SAFETY: the tree describes this machine, and `KernelSpace::new` maps `Platform::uart`.
    unsafe { uart::init(paging::physical_to_virtual(uart.start)) };
    let test_device = tree.mmio("sifive,test0")?;
    // SAFETY: as for the UART, with `Platform::test_device`.
    unsafe { test_device::init(paging::physical_to_virtual(test_device.start)) };
    // QEMU virt has eight VirtIO slots, and the ones with no device behind them are in the tree too.
    let block_device = tree.mmio_device("virtio,mmio", |slot| {
        // SAFETY: the tree describes this machine, so the slot's registers are there.
        unsafe { virtio_block::is_block_device(paging::physical_to_virtual(slot.start)) }
    })?;
    let mswi = match tree.find_mmio("riscv,aclint-mswi")? {
        None => tree.find_mmio("sifive,clint0")?,
        mswi => mswi,
    };
    Ok(Platform {
        ram: tree.memory()?,
        timebase_frequency: tree.timebase_frequency()?,
        hart_count: tree.hart_count()?,
        uart,
        plic: tree.mmio("riscv,plic0")?,
        mswi,
        sswi: tree.find_mmio("riscv,aclint-sswi")?,
        test_device,
        block_device,
        device_tree: dtb..dtb + tree.size(),
    })
}

/// Builds the kernel's address space: the kernel image (text read/execute, rodata read-only, the
/// rest read/write), the rest of RAM, and the UART, PLIC, MSWI, SSWI and test device blocks and
/// the block device's slot of `platform`. The guard page under each hart's kernel stack stays
/// unmapped.
fn kernel_space(
    pages: &mut page::Allocator,
    platform: &Platform,
) -> Result<KernelSpace, OutOfMemory> {
    let text_start = paging::virtual_to_physical((&raw const _text_start).addr());
    let rodata_start = paging::virtual_to_physical((&raw const _rodata_start).addr());
    let data_start = paging::virtual_to_physical((&raw const _data_start).addr());
    let image = [
        (text_start..rodata_start, Permissions::ReadExecute),
        (rodata_start..data_start, Permissions::Read),
    ];
    let guards = (0..hart::MAX_HARTS).map(|index| {
        let guard = hart::stack_guard(index);
        paging::virtual_to_physical(guard.start)..paging::virtual_to_physical(guard.end)
    });
    let starts = iter::once(data_start).chain(guards.clone().map(|guard| guard.end));
    let ends = guards
        .map(|guard| guard.start)
        .chain(iter::once(platform.ram.end));
    let between_guards = starts
        .zip(ends)
        .map(|(start, end)| (start..end, Permissions::ReadWrite));
    let block_device = platform.block_device.as_ref().map(|device| &device.reg);
    let devices = [&platform.uart, &platform.plic, &platform.test_device]
        .into_iter()
        .chain(&platform.mswi)
        .chain(&platform.sswi)
        .chain(block_device)
        .map(|mmio| (mmio.clone(), Permissions::ReadWrite));
    KernelSpace::new(
        pages,
        image.into_iter().chain(between_guards).chain(devices),
    )
}

extern "C" fn kmain(_hart_id: usize, dtb: usize) -> ! {
    trap::init();
    // SAFETY: QEMU's reset code passes the address of the device tree it built for this machine,
    // the other harts are parked in `_start`, and `_start` left `paging::BOOT_ROOT` in `satp`.
    let platform =
        unsafe { probe(dtb) }.unwrap_or_else(|error| panic!("device tree at {dtb:#x}: {error}"));
    println!("mret: kernel running in S-mode on hart {}", hart::id());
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
    let ram_end = paging::physical_to_virtual(ram.end);
    assert!(
        paging::physical_to_virtual(ram.start) <= (&raw const _text_start).addr()
            && (&raw const _free_ram_start).addr() <= ram_end,
        "the kernel image is outside RAM"
    );
    hart::assert_stacks_reserved();
    let reserved = paging::physical_to_virtual(platform.device_tree.start)
        ..paging::physical_to_virtual(platform.device_tree.end);
    let mut pages = page::ALLOCATOR.lock();
    // SAFETY: called once, the device tree says RAM ends at `ram.end`, and nothing but the device
    // tree blob uses it above the kernel image. `paging::BOOT_ROOT`, the kernel's address space
    // activated below and every process's space that shares its tables map free RAM at these
    // addresses, so it stays reachable for as long as `ALLOCATOR` is used.
    *pages =
        unsafe { page::Allocator::new((&raw const _free_ram_start).addr()..ram_end, reserved) };
    demonstrate_pages(&mut pages);
    let kernel_space = kernel_space(&mut pages, &platform).expect("free RAM holds the page tables");
    // SAFETY: `kernel_space` maps the kernel image, all of RAM except the guard page under each
    // hart's kernel stack, and the UART, PLIC, MSWI, SSWI and test device blocks and the block
    // device's slot, which is everything the kernel touches, where `paging::BOOT_ROOT` has them.
    unsafe { kernel_space.activate() };
    // The heap and `virtio_block::init` lock `page::ALLOCATOR` themselves.
    drop(pages);
    println!(
        "kernel address space on (Sv39, physical memory at {:#x})",
        paging::PHYSICAL_MEMORY_OFFSET
    );
    if cfg!(feature = "fault-kernel-stack-overflow") {
        overflow_kernel_stack();
    }
    timer::init(platform.timebase_frequency);
    // SAFETY: the device tree describes this machine, and `kernel_space` maps `platform.plic`.
    unsafe { plic::init(paging::physical_to_virtual(platform.plic.start)) };
    plic::init_hart();
    match &platform.sswi {
        // SAFETY: the device tree describes this machine, which numbers its harts from 0, as QEMU
        // virt does, and whose SSWI has a register for each of them, and `kernel_space` maps
        // `platform.sswi`.
        Some(sswi) => unsafe { sswi::init(paging::physical_to_virtual(sswi.start)) },
        None if platform.hart_count > 1 => {
            println!("no riscv,aclint-sswi: an idle hart waits for its tick")
        }
        None => {}
    }
    // After the stores above: a hart that reads this value has them too.
    // SAFETY: `kernel_space` is active, and it lives as long as `kmain`, which never returns: its
    // tables are never freed.
    unsafe { hart::publish_kernel_satp(kernel_space.satp()) };
    if platform.hart_count > hart::MAX_HARTS {
        println!(
            "{} harts, of which only {} have stacks",
            platform.hart_count,
            hart::MAX_HARTS
        );
    }
    match &platform.mswi {
        // SAFETY: the device tree describes this machine and numbers its harts `0..hart_count`,
        // as QEMU virt does, `kernel_space` maps the `msip` registers, and the kernel's address
        // space, the timer's frequency and the PLIC's address were recorded above.
        Some(mswi) => unsafe {
            hart::start_others(platform.hart_count, paging::physical_to_virtual(mswi.start))
        },
        None if platform.hart_count > 1 => {
            println!("no riscv,aclint-mswi or sifive,clint0: the other harts stay parked")
        }
        None => {}
    }
    demonstrate_heap();
    let filesystem = mount_disk(platform.block_device.as_ref());
    *filesystem::FILESYSTEM.lock() = filesystem;
    if cfg!(feature = "benchmark") {
        let filesystem = filesystem.expect("the benchmarks need the disk and its filesystem");
        benchmark::run(&kernel_space, &filesystem);
    }
    let created = match filesystem {
        Some(filesystem) => create_processes(&kernel_space, &filesystem)
            .inspect_err(|error| println!("{FIRST_PROGRAM}: {error}"))
            .is_ok(),
        None => false,
    };
    if !created {
        println!("no program to run");
        test_device::power_off(test_device::ExitCode::Success);
    }
    timer::init_hart();
    sswi::init_hart();
    // SAFETY: `trap::init` ran, `sstatus.SIE` was never set, no guard is alive, `satp` holds the
    // kernel's address space, and nothing in this frame is used again: `kernel_space` has no
    // destructor, and its tables stay.
    unsafe { scheduler::run() }
}

/// Each call keeps a frame far smaller than the guard page, so the first store past the stack
/// lands in it.
fn overflow_kernel_stack() {
    let local = 0u8;
    assert!(
        (&raw const local).addr() >= hart::stack_guard(hart::id()).start,
        "the kernel stack overflowed without a fault"
    );
    // An opaque pointer, and not in tail position: the call could otherwise become a loop.
    let recurse: fn() = hint::black_box(overflow_kernel_stack);
    recurse();
    hint::black_box(&local);
}

fn demonstrate_pages(pages: &mut page::Allocator) {
    let first = pages.alloc().expect("free RAM is not empty");
    let second = pages.alloc().expect("free RAM is not empty");
    println!("allocated pages at {first:p} and {second:p}");
    // SAFETY: `first` comes from `alloc` and is not used again.
    unsafe { pages.free(first) };
    let reused = pages.alloc().expect("free RAM is not empty");
    assert_eq!(reused, first, "freed page was not reused");
    // SAFETY: `reused` comes from `alloc`, and `free` left the list's link in its first word, through `push`.
    let first_word = unsafe { reused.cast::<usize>().read() };
    assert_eq!(first_word, 0, "reused page was not zeroed");
    println!("freed {first:p}, next allocation reuses {reused:p}");
    // SAFETY: both pages come from `alloc` and are not used again.
    unsafe {
        pages.free(second);
        pages.free(reused);
    }
}

/// Creates one process per entry of `PROCESS_TEXTS` from the file `FIRST_PROGRAM` and hands them
/// to the scheduler.
fn create_processes(
    kernel_space: &KernelSpace,
    filesystem: &Filesystem,
) -> Result<(), user::Error> {
    let program = filesystem.find(FIRST_PROGRAM.as_bytes())?;
    for (index, text) in PROCESS_TEXTS.iter().enumerate() {
        let process = Process::new(
            kernel_space,
            &mut page::ALLOCATOR.lock(),
            &program,
            text.as_bytes(),
        )?;
        println!(
            "created process {index} from the file {FIRST_PROGRAM}: satp {:#x}",
            process.satp()
        );
        // SAFETY: `process` was built from `kernel_space`, which is active.
        unsafe { scheduler::SCHEDULER.lock().add(process) };
    }
    Ok(())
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

/// Sets up the block device and mounts the filesystem it holds, demonstrating both. Returns the
/// filesystem, when there is a device and it holds one.
fn mount_disk(device: Option<&MmioDevice>) -> Option<Filesystem> {
    let Some(device) = device else {
        println!("no virtio block device");
        return None;
    };
    let base = device.reg.start;
    // SAFETY: `probe` found a VirtIO block device in this slot, the kernel's address space maps
    // it, `plic::init` ran, and nothing else drives the device.
    let sector_count = match unsafe { virtio_block::init(device) } {
        Ok(sector_count) => sector_count,
        Err(error) => {
            println!("virtio block device at {base:#x}: {error}");
            return None;
        }
    };
    println!(
        "virtio block device at {base:#x}: interrupt source {}, {sector_count} sectors",
        device.interrupt
    );
    let filesystem = match Filesystem::mount(filesystem::BlockDevice, sector_count) {
        Ok(filesystem) => {
            if let Err(error) = demonstrate_filesystem(&filesystem) {
                println!("filesystem: {error}");
            }
            Some(filesystem)
        }
        Err(error) => {
            println!("no filesystem: {error}");
            None
        }
    };
    let mut sector = [0; virtio_block::SECTOR_SIZE];
    let Err(error) = virtio_block::read_sector(sector_count, &mut sector) else {
        panic!("a sector past the end of the disk was read");
    };
    println!("refused sector {sector_count}: {error}");
    filesystem
}

fn demonstrate_filesystem(filesystem: &Filesystem) -> Result<(), filesystem::Error> {
    println!("filesystem: {} files", filesystem.file_count());
    let mut files = filesystem.files();
    while let Some((name, _)) = files.next_file()? {
        println!("file {name}");
    }

    let hello = filesystem.find(b"hello.txt")?;
    let mut text = [0; 64];
    let length = hello.size().min(text.len() as u64) as usize;
    let text = &mut text[..length];
    hello.read_exact_at(text, 0)?;
    println!(
        "hello.txt: {} bytes: {}",
        hello.size(),
        text.trim_ascii_end().escape_ascii()
    );

    match filesystem.find(b"missing") {
        Ok(_) => println!("missing: found"),
        Err(error @ filesystem::Error::NotFound) => println!("missing: {error}"),
        Err(error) => return Err(error),
    }
    Ok(())
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    trap::disable_interrupts();
    lock::enter_panic();
    uart::print_from_panic(format_args!("{info}\n"));
    if cfg!(feature = "boot-test") {
        test_device::power_off(test_device::ExitCode::Failure);
    }
    hart::halt()
}
