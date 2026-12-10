# VirtIO block device

The user programs live on a disk. To read them, the kernel needs a driver for the disk QEMU provides, a `virtio-blk-device`.

VirtIO is a family of devices designed for virtual machines. A VirtIO device has no hardware quirks to model. The driver and the device share a few pages of memory and follow a published protocol. `src/virtio_block.rs` implements enough of it to read one 512-byte sector at a time.

## Finding the disk

QEMU’s `virt` machine has eight VirtIO slots, each 4 KiB of registers. The device tree lists all eight, plugged or not. The driver tells them apart by reading two registers.

| Register | Value for a block device |
|---|---|
| Magic | `0x7472_6976`, the bytes `virt` |
| Device ID | 2; an empty slot reads 0 |

The MMIO transport comes in two versions. The legacy one wants the parts of a queue contiguous across several pages, which the page allocator can’t provide. The driver speaks only the modern one, and the runner passes `-global virtio-mmio.force-legacy=false` to get it.

## Initialization

The specification gives the sequence. The driver and the device negotiate through a status register, one bit at a time.

| Step | Driver action |
|---:|---|
| 1 | Check that the version register reads 2 |
| 2 | Reset: write 0 to status and wait until it reads 0 |
| 3 | Set `ACKNOWLEDGE`, then `DRIVER` |
| 4 | Read the offered features and accept only `VIRTIO_F_VERSION_1` |
| 5 | Set `FEATURES_OK` and read it back; the device clears it to refuse |
| 6 | Allocate the queue, write its size and three addresses, set it ready |
| 7 | Set `DRIVER_OK` |

Accepting no optional feature keeps the driver small: no indirect descriptors, no event indexes, no packed ring. The driver then reads the disk’s capacity from the device’s configuration space.

## The virtqueue

A request travels through a virtqueue, which has three parts in shared memory.

| Part | Written by | Contents |
|---|---|---|
| Descriptor table | Driver | Buffers: address, length, flags, and the index of the next one in a chain |
| Available ring | Driver | Indexes of descriptor chains the device may process |
| Used ring | Device | Indexes of chains the device has finished |

A block read is a chain of three buffers.

| Descriptor | Buffer | Direction |
|---:|---|---|
| 0 | Header: request type and sector number, 16 bytes | Device reads |
| 1 | Data: 512 bytes | Device writes |
| 2 | Status: 1 byte | Device writes |

```mermaid
flowchart LR
    driver["Driver"] -->|"1. Fill the header"| request["Request page"]
    driver -->|"2. Add chain to available ring"| queue["Queue page"]
    driver -->|"3. Write QueueNotify"| device["Device"]
    device -->|"4. Read header, write data and status"| request
    device -->|"5. Add chain to used ring"| queue
    device -->|"6. Raise interrupt"| driver
```

The driver uses two pages for all of this, one for the queue and one for the request. It has one request in flight at most, so it writes the three descriptors once at setup and never changes them.

The device knows nothing about `satp`. Every address the driver gives it is physical: a kernel pointer minus the direct-map offset.

## Reading a sector

```rust
pub fn read_sector(sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Error> {
    let _request = REQUEST.lock();
    let interrupt = interrupt_source().ok_or(Error::NoDevice)?;
    plic::enable(interrupt);
    let result = submit_and_wait(sector, buffer);
    plic::disable(interrupt);
    result
}

fn submit_and_wait(sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Error> {
    DEVICE.lock().as_mut().ok_or(Error::NoDevice)?.submit_read(sector)?;
    loop {
        if let Some(device) = DEVICE.lock().as_mut()
            && let Some(result) = device.completion.take()
        {
            result?;
            *buffer = unsafe { (&raw const (*device.request.as_ptr()).data).read_volatile() };
            return Ok(());
        }
        trap::wait_for_interrupt();
    }
}
```

`submit_read` writes the header, puts the chain in the available ring, bumps the ring’s index, and writes to the notify register. Two memory barriers keep those in the order the specification requires: one between the ring entry and the index, and one between the index and the notification.

Then the hart waits. `wait_for_interrupt` sleeps in `wfi` and runs the interrupt handler when the PLIC has something. The handler acknowledges the interrupt, checks whether the used ring’s index moved, and records the result. The loop sees it and copies the sector out.

The `REQUEST` lock is held for the whole read, since the device has one request slot. A second hart that wants a sector waits there.

The driver enables the disk’s interrupt for the reading hart only, and disables it after. If another hart could claim the interrupt, it might complete the request just before the reader went to sleep, and nothing would wake the reader.

## Memory the device writes

The device changes the two shared pages behind the compiler’s back. If the driver held a `&` reference into them, the compiler would be entitled to assume the contents don’t change.

So the driver never makes a reference or a slice into shared memory. `Queue` and `Request` are `#[repr(C)]` structs used only for their layout. Every access goes through a raw pointer with a volatile read or write.

```rust
(&raw const (*device.queue.as_ptr()).used.index).read_volatile()
```

`read_sector` copies the data into the caller’s buffer once the device is done. No caller ever holds memory the device might write.

## The disk image

`build.rs` writes `disk.img`: 256 sectors holding a filesystem with the user programs. The debug and release builds each get their own image, since the programs differ.

A build script can’t pass a file to the runner directly. It prints `cargo::rustc-env=DISK_IMAGE=<path>`, and cargo sets that variable when `cargo run` starts the runner script. The runner attaches the image read-only.

## Trade-offs

- **Synchronous reads.** The hart that asks for a sector does nothing else until it arrives. With one kernel stack per hart, there’s no way to run another process on that hart meanwhile. Linux queues the request, puts the thread to sleep, and wakes it from the interrupt.
- **One request at a time.** An 8-entry queue could hold several chains. Loading a program is one request per sector, each with its own interrupt.
- **No cache.** Every `exec` reads the file table and the program from the device again. Linux keeps recently read blocks in the page cache.
- **No timeout.** A device that never answers hangs the kernel in `wfi`. The handler does detect a device that reports it needs a reset, which turns a driver bug into an error message.
- **Read-only.** The driver never sends a write request and the runner attaches the image read-only.

## References

- The VirtIO specification defines the MMIO transport in section 4.2, virtqueues in section 2, and the block device in section 5.2. [Virtual I/O Device (VIRTIO) Version 1.2](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html)
- Stephen Marz writes a block driver for the same device with the legacy transport. [The Adventures of OS, chapter 9](https://osblog.stephenmarz.com/ch9.html)
- xv6’s driver is a compact reference for the modern transport. [xv6 `kernel/virtio_disk.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/virtio_disk.c)
- The Rust reference explains why memory changed by something outside the program needs volatile access through raw pointers. [`read_volatile`](https://doc.rust-lang.org/core/ptr/fn.read_volatile.html)
