use core::arch::asm;
use core::fmt;
use core::mem::offset_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{self, Ordering};

use crate::device_tree::MmioDevice;
use crate::lock::SpinLock;
use crate::page::{self, PAGE_SIZE};
use crate::paging;
use crate::plic;
use crate::trap;

pub const SECTOR_SIZE: usize = 512;

const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DEVICE_FEATURES: usize = 0x010;
const DEVICE_FEATURES_SELECT: usize = 0x014;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SELECT: usize = 0x024;
const QUEUE_SELECT: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const INTERRUPT_STATUS: usize = 0x060;
const INTERRUPT_ACKNOWLEDGE: usize = 0x064;
const STATUS: usize = 0x070;
const QUEUE_DESCRIPTORS: usize = 0x080;
const QUEUE_AVAILABLE: usize = 0x090;
const QUEUE_USED: usize = 0x0a0;
const CONFIG_GENERATION: usize = 0x0fc;
const CONFIG_CAPACITY: usize = 0x100;

// "virt", little-endian.
const MAGIC_VALUE: u32 = 0x7472_6976;
const MODERN_VERSION: u32 = 2;
const BLOCK_DEVICE_ID: u32 = 2;
// VIRTIO_F_VERSION_1 is feature bit 32: bit 0 of the second feature word.
const FEATURES_HIGH_VERSION_1: u32 = 1 << 0;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_DEVICE_NEEDS_RESET: u32 = 64;
const STATUS_FAILED: u32 = 128;

const REQUEST_QUEUE: u32 = 0;
const QUEUE_SIZE: usize = 8;
const DESCRIPTOR_NEXT: u16 = 1;
const DESCRIPTOR_DEVICE_WRITES: u16 = 2;
const REQUEST_KIND_READ: u32 = 0;
const HEAD_DESCRIPTOR: u16 = 0;
const REQUEST_STATUS_OK: u8 = 0;

const _: () = assert!(size_of::<Queue>() <= PAGE_SIZE && size_of::<Request>() <= PAGE_SIZE);

#[derive(Debug)]
pub enum Error {
    NoDevice,
    InvalidInterrupt(u32),
    UnsupportedVersion(u32),
    FeaturesRefused,
    QueueUnavailable,
    OutOfMemory,
    SectorOutOfRange(u64),
    RequestFailed(u8),
    NeedsReset,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDevice => f.write_str("no block device"),
            Self::InvalidInterrupt(number) => write!(f, "invalid interrupt source {number}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported transport version {version}")
            }
            Self::FeaturesRefused => f.write_str("feature negotiation failed"),
            Self::QueueUnavailable => f.write_str("the request queue is not available"),
            Self::OutOfMemory => f.write_str("out of memory"),
            Self::SectorOutOfRange(sector) => write!(f, "sector {sector} is outside the disk"),
            Self::RequestFailed(status) => write!(f, "the request failed with status {status}"),
            Self::NeedsReset => f.write_str("the device needs a reset"),
        }
    }
}

/// The registers of one VirtIO MMIO slot. One only exists for a slot whose address the caller
/// of `is_block_device` or `init` vouched for.
struct Registers {
    base: usize,
}

impl Registers {
    fn register(&self, offset: usize) -> *mut u32 {
        ptr::with_exposed_provenance_mut(self.base + offset)
    }

    fn read(&self, offset: usize) -> u32 {
        // SAFETY: `base` is the address of a VirtIO MMIO slot, accessible at that address.
        unsafe { self.register(offset).read_volatile() }
    }

    fn write(&self, offset: usize, value: u32) {
        // SAFETY: same slot as `read`.
        unsafe { self.register(offset).write_volatile(value) }
    }

    fn write_address(&self, offset: usize, address: usize) {
        self.write(offset, address as u32);
        self.write(offset + 4, (address >> 32) as u32);
    }
}

// The layouts below are the VirtIO specification's, in the device's byte order, little-endian,
// which is also the hart's. The device reads and writes this memory on its own: it is only
// reached through raw pointers and volatile accesses, never through a reference.

#[repr(C)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct AvailableRing {
    flags: u16,
    index: u16,
    ring: [u16; QUEUE_SIZE],
}

#[repr(C)]
struct UsedElement {
    id: u32,
    length: u32,
}

#[repr(C)]
struct UsedRing {
    flags: u16,
    index: u16,
    ring: [UsedElement; QUEUE_SIZE],
}

#[repr(C)]
struct Queue {
    descriptors: [Descriptor; QUEUE_SIZE],
    available: AvailableRing,
    used: UsedRing,
}

#[repr(C)]
struct Request {
    kind: u32,
    reserved: u32,
    sector: u64,
    data: [u8; SECTOR_SIZE],
    status: u8,
}

struct Device {
    registers: Registers,
    interrupt: plic::Source,
    queue: NonNull<Queue>,
    request: NonNull<Request>,
    sector_count: u64,
    available_index: u16,
    used_index: u16,
    completion: Option<Result<(), Error>>,
}

impl Device {
    fn submit_read(&mut self, sector: u64) -> Result<(), Error> {
        if self.registers.read(STATUS) & STATUS_DEVICE_NEEDS_RESET != 0 {
            return Err(Error::NeedsReset);
        }
        if sector >= self.sector_count {
            return Err(Error::SectorOutOfRange(sector));
        }
        let request = self.request.as_ptr();
        let queue = self.queue.as_ptr();
        let slot = usize::from(self.available_index) % QUEUE_SIZE;
        self.available_index = self.available_index.wrapping_add(1);
        self.completion = None;
        // SAFETY: the two pages belong to the device for as long as it exists, and no request is
        // in flight: `read_sector` waits for the one it submits.
        unsafe {
            (&raw mut (*request).kind).write_volatile(REQUEST_KIND_READ);
            (&raw mut (*request).sector).write_volatile(sector);
            (&raw mut (*queue).available.ring[slot]).write_volatile(HEAD_DESCRIPTOR);
            // The device must see the ring entry before the index that publishes it.
            atomic::fence(Ordering::SeqCst);
            (&raw mut (*queue).available.index).write_volatile(self.available_index);
            // And the index before the notification, a store to memory against one to a device.
            asm!("fence w, o", options(nostack, preserves_flags));
        }
        self.registers.write(QUEUE_NOTIFY, REQUEST_QUEUE);
        Ok(())
    }
}

// SAFETY: the device exclusively owns its two pages and its slot, and nothing ties them to a
// hart.
unsafe impl Send for Device {}

static DEVICE: SpinLock<Option<Device>> = SpinLock::new(None);

/// Held for a whole `read_sector`: the device has one request, and its interrupt goes to the
/// hart that holds this. Taken before `DEVICE`, and never by an interrupt handler.
static REQUEST: SpinLock<()> = SpinLock::new(());

/// # Safety
///
/// `base` must be the address of a VirtIO MMIO slot, accessible at that address.
pub unsafe fn is_block_device(base: usize) -> bool {
    let registers = Registers { base };
    registers.read(MAGIC) == MAGIC_VALUE && registers.read(DEVICE_ID) == BLOCK_DEVICE_ID
}

/// Sets the device up and returns its size in sectors. On success it keeps two pages from
/// `page::ALLOCATOR`, which are never freed.
///
/// # Safety
///
/// `device` must be a slot as the device tree gives it, with the physical address of its
/// registers, for which `is_block_device` holds, which the kernel's address space maps and nothing
/// else drives. `plic::init` must have run, and this must be called at most once.
pub unsafe fn init(device: &MmioDevice) -> Result<u64, Error> {
    let interrupt =
        plic::Source::new(device.interrupt).ok_or(Error::InvalidInterrupt(device.interrupt))?;
    let registers = Registers {
        base: paging::physical_to_virtual(device.reg.start),
    };
    let version = registers.read(VERSION);
    if version != MODERN_VERSION {
        return Err(Error::UnsupportedVersion(version));
    }
    let (queue, request) = set_up(&registers).inspect_err(|_| {
        registers.write(STATUS, registers.read(STATUS) | STATUS_FAILED);
    })?;
    let sector_count = capacity(&registers);
    *DEVICE.lock() = Some(Device {
        registers,
        interrupt,
        queue,
        request,
        sector_count,
        available_index: 0,
        used_index: 0,
        completion: None,
    });
    Ok(sector_count)
}

fn set_up(registers: &Registers) -> Result<(NonNull<Queue>, NonNull<Request>), Error> {
    registers.write(STATUS, 0);
    while registers.read(STATUS) != 0 {}
    let mut status = STATUS_ACKNOWLEDGE;
    registers.write(STATUS, status);
    status |= STATUS_DRIVER;
    registers.write(STATUS, status);

    registers.write(DEVICE_FEATURES_SELECT, 1);
    if registers.read(DEVICE_FEATURES) & FEATURES_HIGH_VERSION_1 == 0 {
        return Err(Error::FeaturesRefused);
    }
    registers.write(DRIVER_FEATURES_SELECT, 0);
    registers.write(DRIVER_FEATURES, 0);
    registers.write(DRIVER_FEATURES_SELECT, 1);
    registers.write(DRIVER_FEATURES, FEATURES_HIGH_VERSION_1);
    status |= STATUS_FEATURES_OK;
    registers.write(STATUS, status);
    if registers.read(STATUS) & STATUS_FEATURES_OK == 0 {
        return Err(Error::FeaturesRefused);
    }

    registers.write(QUEUE_SELECT, REQUEST_QUEUE);
    if registers.read(QUEUE_READY) != 0 || (registers.read(QUEUE_NUM_MAX) as usize) < QUEUE_SIZE {
        return Err(Error::QueueUnavailable);
    }
    let queue = allocate_page()?;
    let Ok(request) = allocate_page() else {
        // SAFETY: `queue` comes from `alloc` and is not used again.
        unsafe { page::ALLOCATOR.lock().free(queue) };
        return Err(Error::OutOfMemory);
    };
    let (queue, request) = (queue.cast::<Queue>(), request.cast::<Request>());
    // SAFETY: both pages are new, zeroed, and large and aligned enough for their type.
    let (available, used) = unsafe {
        write_descriptors(queue, request);
        (
            &raw const (*queue.as_ptr()).available,
            &raw const (*queue.as_ptr()).used,
        )
    };
    registers.write(QUEUE_NUM, QUEUE_SIZE as u32);
    registers.write_address(QUEUE_DESCRIPTORS, physical_address(queue.as_ptr()));
    registers.write_address(QUEUE_AVAILABLE, physical_address(available));
    registers.write_address(QUEUE_USED, physical_address(used));
    registers.write(QUEUE_READY, 1);
    status |= STATUS_DRIVER_OK;
    registers.write(STATUS, status);
    Ok((queue, request))
}

/// The device reads and writes memory at physical addresses: it knows nothing of `satp`.
fn physical_address<T>(pointer: *const T) -> usize {
    paging::virtual_to_physical(pointer.expose_provenance())
}

fn allocate_page() -> Result<NonNull<u8>, Error> {
    page::ALLOCATOR.lock().alloc().ok_or(Error::OutOfMemory)
}

/// Only the header's content changes from one request to the next.
///
/// # Safety
///
/// `queue` and `request` must each point to a page that the caller owns.
unsafe fn write_descriptors(queue: NonNull<Queue>, request: NonNull<Request>) {
    let request = request.as_ptr();
    // SAFETY: the caller owns both pages, and the projections stay inside them.
    unsafe {
        let parts = [
            (
                physical_address(request),
                offset_of!(Request, data) as u32,
                DESCRIPTOR_NEXT,
            ),
            (
                physical_address(&raw const (*request).data),
                SECTOR_SIZE as u32,
                DESCRIPTOR_NEXT | DESCRIPTOR_DEVICE_WRITES,
            ),
            (
                physical_address(&raw const (*request).status),
                1,
                DESCRIPTOR_DEVICE_WRITES,
            ),
        ];
        for (index, (address, length, flags)) in parts.into_iter().enumerate() {
            (&raw mut (*queue.as_ptr()).descriptors[index]).write_volatile(Descriptor {
                address: address as u64,
                length,
                flags,
                next: if flags & DESCRIPTOR_NEXT != 0 {
                    index as u16 + 1
                } else {
                    0
                },
            });
        }
    }
}

/// In 512-byte sectors.
fn capacity(registers: &Registers) -> u64 {
    // The two halves are two reads: the generation tells whether the device changed the
    // configuration between them.
    loop {
        let generation = registers.read(CONFIG_GENERATION);
        let low = registers.read(CONFIG_CAPACITY);
        let high = registers.read(CONFIG_CAPACITY + 4);
        if registers.read(CONFIG_GENERATION) == generation {
            return u64::from(high) << 32 | u64::from(low);
        }
    }
}

pub fn interrupt_source() -> Option<plic::Source> {
    DEVICE.lock().as_ref().map(|device| device.interrupt)
}

/// Reads one sector into `buffer`, and returns once the device has answered: there is no timeout.
/// A hart waits here while another hart's read is in flight.
///
/// It waits with `trap::wait_for_interrupt`, so it must be called without holding a `SpinLock`
/// that an interrupt handler takes, and not from `handle_interrupt`.
pub fn read_sector(sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Error> {
    let _request = REQUEST.lock();
    let interrupt = interrupt_source().ok_or(Error::NoDevice)?;
    // Only this hart may claim the interrupt: if another did, nothing would end this hart's
    // `wfi`.
    plic::enable(interrupt);
    let result = submit_and_wait(sector, buffer);
    plic::disable(interrupt);
    result
}

fn submit_and_wait(sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Error> {
    DEVICE
        .lock()
        .as_mut()
        .ok_or(Error::NoDevice)?
        .submit_read(sector)?;
    loop {
        if let Some(device) = DEVICE.lock().as_mut()
            && let Some(result) = device.completion.take()
        {
            result?;
            // SAFETY: the request page belongs to the device for as long as it exists, and the
            // device is done writing it.
            *buffer = unsafe { (&raw const (*device.request.as_ptr()).data).read_volatile() };
            return Ok(());
        }
        trap::wait_for_interrupt();
    }
}

/// Completes the request in flight. The used ring is only read here.
pub fn handle_interrupt() {
    let mut device = DEVICE.lock();
    let Some(device) = device.as_mut() else {
        return;
    };
    let pending = device.registers.read(INTERRUPT_STATUS);
    device.registers.write(INTERRUPT_ACKNOWLEDGE, pending);
    // The device sets this when it finds a request it cannot make sense of, and answers nothing.
    if device.registers.read(STATUS) & STATUS_DEVICE_NEEDS_RESET != 0 {
        device.completion = Some(Err(Error::NeedsReset));
        return;
    }
    // SAFETY: the two pages belong to the device for as long as it exists.
    let (used_index, status) = unsafe {
        (
            (&raw const (*device.queue.as_ptr()).used.index).read_volatile(),
            (&raw const (*device.request.as_ptr()).status).read_volatile(),
        )
    };
    if used_index == device.used_index {
        return;
    }
    device.used_index = used_index;
    device.completion = Some(match status {
        REQUEST_STATUS_OK => Ok(()),
        status => Err(Error::RequestFailed(status)),
    });
}
