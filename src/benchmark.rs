use alloc::boxed::Box;
use alloc::vec::Vec;
use core::arch::asm;
use core::hint;

use memory::paging::{self, AddressSpace, KernelSpace, Permissions};

use crate::filesystem::Filesystem;
use crate::hart;
use crate::page::{self, PAGE_SIZE};
use crate::test_device;
use crate::uart::println;
use crate::virtio_block;

/// N and 2N: `tests/benchmark.py` compares the two costs of each operation. A vector of 2N
/// pointers must fit in one page, the most the heap serves.
const SIZES: [usize; 2] = [256, 512];
const _: () = assert!(SIZES[1] == 2 * SIZES[0] && SIZES[1] * size_of::<usize>() <= PAGE_SIZE);
/// The program that counts a system call's round trip, which only this kernel's disk holds.
pub const PROGRAM: &str = "round_trip";
/// The last entry of the table `build.rs` writes: `find` reads every entry before it.
const LAST_FILE: &[u8] = PROGRAM.as_bytes();

/// It must run under QEMU's `-icount`, with `sstatus.SIE` clear: the counter is then the
/// instructions of the operation and of nothing else.
///
/// # Panics
///
/// If another hart runs the kernel: the counter holds every hart's instructions.
pub fn run(kernel_space: &KernelSpace, filesystem: &Filesystem) {
    assert_one_hart();
    for size in SIZES {
        // The two sizes must run the same code, not one loop specialised for each.
        let size = hint::black_box(size);
        measure_pages(size);
        measure_heap(size);
        measure_address_space(kernel_space, size);
    }
    measure_disk(filesystem);
}

/// Prints the instructions run since the machine's reset, and powers off. It must run under
/// QEMU's `-icount`, before the shell reads any input.
///
/// # Panics
///
/// If another hart runs the kernel: the counter holds every hart's instructions.
pub fn report_boot_instructions() -> ! {
    assert_one_hart();
    println!("boot instructions {}", instret());
    test_device::power_off(test_device::ExitCode::Success)
}

fn assert_one_hart() {
    assert_eq!(
        hart::online_count(),
        1,
        "the counter holds every hart's instructions"
    );
}

fn instret() -> usize {
    let count: usize;
    // Without `nomem`: the stores of the measured operation must stay on their side of the read.
    // SAFETY: reads a counter, which `_start` opens to S-mode under the features `benchmark` and
    // `boot-instructions`.
    unsafe { asm!("rdinstret {}", out(reg) count, options(nostack, preserves_flags)) };
    count
}

fn count_instructions<T>(operation: impl FnOnce() -> T) -> (usize, T) {
    let before = instret();
    let result = operation();
    (instret() - before, result)
}

fn report(name: &str, size: usize, instructions: usize) {
    println!("benchmark {name} {size} {instructions}");
}

fn measure_pages(size: usize) {
    // Before the lock: nothing may allocate from the heap while holding it.
    let mut taken = Vec::with_capacity(size);
    let mut pages = page::ALLOCATOR.lock();
    let (alloc, ()) = count_instructions(|| {
        for _ in 0..size {
            taken.push(pages.alloc().expect("free RAM holds the benchmark's pages"));
        }
    });
    let (free, ()) = count_instructions(|| {
        for page in taken.drain(..) {
            // SAFETY: `page` comes from `alloc` above and is not used again.
            unsafe { pages.free(page) };
        }
    });
    drop(pages);
    report("page_alloc", size, alloc);
    report("page_free", size, free);
}

fn measure_heap(size: usize) {
    let mut boxes = Vec::with_capacity(size);
    let fill = |boxes: &mut Vec<Box<u64>>| {
        for value in 0..size as u64 {
            boxes.push(Box::new(value));
        }
    };
    // The first pass takes the pages the blocks are carved from, so the second measures no refill.
    fill(&mut boxes);
    boxes.clear();
    let (alloc, ()) = count_instructions(|| fill(&mut boxes));
    let (free, ()) = count_instructions(|| boxes.clear());
    report("heap_alloc", size, alloc);
    report("heap_free", size, free);
}

fn measure_address_space(kernel_space: &KernelSpace, size: usize) {
    let mut pages = page::ALLOCATOR.lock();
    let free_before = pages.free_count();
    let mut space = AddressSpace::process(kernel_space, &mut pages)
        .expect("free RAM holds the benchmark's address space");
    let (map_user, ()) = count_instructions(|| {
        for index in 0..size {
            space
                .map_user(
                    &mut pages,
                    paging::USER_START + index * PAGE_SIZE,
                    Permissions::ReadWrite,
                )
                .expect("free RAM holds the benchmark's address space");
        }
    });
    let (fork, child) = count_instructions(|| space.fork(&mut pages));
    child
        .expect("free RAM holds the child's page tables")
        .free(&mut pages);
    let (free, _) = count_instructions(|| space.free(&mut pages));
    assert_eq!(
        pages.free_count(),
        free_before,
        "the benchmark's address spaces kept pages"
    );
    drop(pages);
    report("address_space_map_user", size, map_user);
    report("address_space_fork", size, fork);
    report("address_space_free", size, free);
}

fn measure_disk(filesystem: &Filesystem) {
    let (find, found) = count_instructions(|| filesystem.find(LAST_FILE));
    found.expect("the disk holds the last file of the build");
    let mut sector = [0; virtio_block::SECTOR_SIZE];
    let (read, result) = count_instructions(|| virtio_block::read_sector(0, &mut sector));
    result.expect("the disk's first sector is read");
    report("filesystem_find", 1, find);
    report("block_read_sector", 1, read);
}
