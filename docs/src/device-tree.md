# Device tree

QEMU puts a flattened device tree (DTB) in RAM and passes its address in `a1`. `_start` leaves `a1` alone, so the address arrives as the second argument to `kmain`.

mret reads the RAM range, timer frequency, hart count, device addresses, and disk interrupt source from the tree. You can boot with `-m 256M` or `-smp 4` without rebuilding the kernel.

## Blob layout

The DTB starts with a 40-byte header made up of big-endian 32-bit words. The header includes the magic number (`0xd00dfeed`), the total size, the format version, and the offsets and sizes of the structure and strings blocks.

| Block | Contents |
|---|---|
| Structure | Tokens that describe nodes and their properties |
| Strings | NUL-terminated property names, referenced by offset |

| Token | What follows |
|---|---|
| `BEGIN_NODE` | The node name |
| `PROP` | The value length, the property name’s offset in the strings block, and the value |
| `END_NODE` | No payload |
| `NOP` | No payload |
| `END` | No payload. Marks the end of the structure block. |

Node names and property values are padded to a multiple of four bytes. A node’s properties come before its children.

Here’s the part of QEMU’s tree that describes RAM and the UART, with unrelated properties removed.

```dts
/ {
    #address-cells = <2>;
    #size-cells = <2>;

    memory@80000000 {
        device_type = "memory";
        reg = <0x0 0x80000000 0x0 0x8000000>;
    };

    soc {
        #address-cells = <2>;
        #size-cells = <2>;

        serial@10000000 {
            compatible = "ns16550a";
            reg = <0x0 0x10000000 0x0 0x100>;
            interrupts = <10>;
        };
    };
};
```

A `reg` property stores address and size pairs as 32-bit values called cells. The parent’s `#address-cells` and `#size-cells` tell the parser how many cells to read for each. Both are `2` here, so the first two cells in the memory node give the base address, `0x8000_0000`, and the next two give the size, `0x0800_0000` bytes (128 MiB).

## Parsing in place

The page allocator needs the RAM range before it can start. The `device_tree` crate therefore reads the blob in place and allocates nothing.

`DeviceTree::from_addr` is the parser’s only unsafe entry point. The caller must provide an address that is valid for both the header read and the full size declared in the header. Once the parser has a slice, it uses checked reads and returns an `Error` if it encounters malformed data.

From `device_tree/src/lib.rs`

```rust
pub unsafe fn from_addr(addr: usize) -> Result<Self, Error> {
    let blob = ptr::with_exposed_provenance::<u8>(addr);
    let size = total_size(unsafe { slice::from_raw_parts(blob, HEADER_SIZE) })?;
    Self::from_bytes(unsafe { slice::from_raw_parts(blob, size) })
}
```

`Nodes::next_node` visits parents before their children. A `Node` holds its name, depth, and position in the structure block. `Node::property` scans that node’s properties on each call.

To decode a node’s `reg`, the parser needs its parent’s cell counts. It keeps those counts in a fixed array, one entry per open node. QEMU’s tree is five levels deep. The parser supports up to 16 and returns `Error::TooDeep` if it runs out of room.

```rust
Token::BeginNode(name) => {
    let cells = match self.depth.checked_sub(1) {
        Some(parent) => self.cells[parent],
        None => Cells::DEFAULT,
    };
    // ...
    *self.cells.get_mut(self.depth).ok_or(Error::TooDeep)? = Cells {
        address: node.cell_count("#address-cells", Cells::DEFAULT.address)?,
        size: node.cell_count("#size-cells", Cells::DEFAULT.size)?,
    };
    self.depth += 1;
    return Ok(Some(node));
}
```

The fixed array bounds stack use before stack guard pages are in place. The parser only needs a byte slice, so its unit tests run on the host with hand-built blobs.

## What the kernel reads

`probe` in `src/main.rs` looks up the devices and returns a `Platform` struct that `kmain` keeps on its stack.

| Field | Node on QEMU `virt` | How `probe` finds it |
|---|---|---|
| `uart` | `/soc/serial@10000000` | `compatible` contains `ns16550a` |
| `test_device` | `/soc/test@100000` | `compatible` contains `sifive,test0` |
| `ram` | `/memory@80000000` | `device_type` is `memory` |
| `timebase_frequency` | `/cpus` | Node name and depth |
| `hart_count` | `/cpus/cpu@0` and its siblings | Counts nodes whose `device_type` is `cpu` |
| `plic` | `/soc/interrupt-controller@c000000` | `compatible` contains `riscv,plic0` |
| `mswi` | `/soc/mswi@2000000` or `/soc/clint@2000000` | Looks for `riscv,aclint-mswi`, then falls back to `sifive,clint0` |
| `sswi` | `/soc/sswi@2f00000`, if present | `compatible` contains `riscv,aclint-sswi` |
| `block_device` | `/soc/virtio_mmio@10001000` through `/soc/virtio_mmio@10008000` | Finds `virtio,mmio` nodes and reads their registers to identify a block device |

QEMU lists all eight VirtIO MMIO slots, including empty ones. `probe` reads two registers per slot and takes the first block device it finds.

```rust
let uart = tree.mmio("ns16550a")?;
unsafe { uart::init(paging::physical_to_virtual(uart.start)) };
let test_device = tree.mmio("sifive,test0")?;
unsafe { test_device::init(paging::physical_to_virtual(test_device.start)) };
let block_device = tree.mmio_device("virtio,mmio", |slot| {
    unsafe { virtio_block::is_block_device(paging::physical_to_virtual(slot.start)) }
})?;
```

`probe` sets up the UART first so it can print errors from later lookups. A panic before `uart::init` is silent. The test device comes next and lets the kernel shut down QEMU.

## Trade-offs

- **Repeated scans.** Each lookup starts at the beginning of the blob. Boot takes about ten passes over a few kilobytes, with no allocation. Linux builds an in-memory tree that it can query later.
- **QEMU’s layout.** The parser ignores `ranges` and treats device `reg` addresses as physical addresses, which works for these nodes under QEMU’s `/soc`. It uses the first range in the first memory node, assumes hart IDs are contiguous from zero, and skips `interrupt-parent`.
- **Fixed values.** The kernel’s load and link addresses live in `linker.ld`. The UART interrupt source and PLIC context numbering are constants in `src/plic.rs`, even though the tree describes both.
- **Trust.** The parser checks the blob’s structure. It relies on QEMU for the hardware addresses. A bad `reg` can send a driver’s MMIO write to the wrong address, so driver initialization is `unsafe`.

## References

- Chapter 5 covers the binary format. Chapter 2 covers properties such as `reg`, `compatible`, and `#address-cells`. [Devicetree Specification](https://www.devicetree.org/specifications/)
- To inspect QEMU’s tree, boot with `-machine virt,dumpdtb=virt.dtb` and run `dtc -I dtb -O dts virt.dtb`. [QEMU `virt` documentation](https://www.qemu.org/docs/master/system/riscv/virt.html)
- Linux scans the flat blob during early boot and later builds an in-memory tree. [Linux `drivers/of/fdt.c`](https://github.com/torvalds/linux/blob/master/drivers/of/fdt.c)
