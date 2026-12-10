# Device tree

QEMU describes the machine in a flattened device tree, a binary blob it places in RAM. Its reset code passes the blob’s address in `a1`, and `_start` leaves that register alone so it arrives as `kmain`’s second argument.

The kernel reads everything that depends on the machine from the blob: the RAM range, the timer frequency, the device addresses, the disk’s interrupt source, and the number of harts. Booting with `-m 256M` or `-smp 4` needs no rebuild.

## Blob layout

The blob starts with a 40-byte header of big-endian 32-bit words. It holds a magic number (`0xd00dfeed`), the total size, the version, and the offset and size of two blocks.

| Block | Contents |
|---|---|
| Structure | A stream of tokens describing nodes and their properties |
| Strings | The property names, NUL-terminated, referenced by offset |

| Token | Followed by |
|---|---|
| `BEGIN_NODE` | The node’s name |
| `PROP` | The value’s length, the offset of the property’s name in the strings block, and the value |
| `END_NODE` | Nothing |
| `NOP` | Nothing |
| `END` | Nothing; it closes the block |

Names and values are padded to 4 bytes. All of a node’s properties come before its first child.

Decompiled, the part of QEMU’s tree that describes RAM and the UART looks like this (abridged):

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

A `reg` value is a list of 32-bit cells. The parent’s `#address-cells` and `#size-cells` say how many cells make up the address and the size. Here both are 2, so RAM starts at `0x8000_0000` and is `0x800_0000` bytes long, or 128 MiB.

## Parsing in place

The `device_tree` crate walks the blob where QEMU put it and allocates nothing. It runs before the page allocator exists, since the allocator needs the RAM range from the tree.

`DeviceTree::from_addr` is the only unsafe code in the parser. It reads the header to get the size, then builds one byte slice. Everything after that goes through checked slice accesses, so a malformed blob returns an `Error`.

From `device_tree/src/lib.rs`:

```rust
pub unsafe fn from_addr(addr: usize) -> Result<Self, Error> {
    let blob = ptr::with_exposed_provenance::<u8>(addr);
    let size = total_size(unsafe { slice::from_raw_parts(blob, HEADER_SIZE) })?;
    Self::from_bytes(unsafe { slice::from_raw_parts(blob, size) })
}
```

`Nodes::next_node` returns the nodes one at a time, parents first. A `Node` is a name, a depth, and a position in the structure block. `Node::property` scans the node’s properties each time it’s called.

To decode `reg`, the walk has to remember the cell counts of every open node. It keeps them in an array of 16 levels. QEMU’s tree nests 5 deep.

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

The walk is a loop over that array. A recursive version would use stack in proportion to the depth of a tree the kernel doesn’t control, and at this point the guard pages aren’t in place yet.

The crate reads a slice and touches no hardware, so it also builds for the host. Its unit tests run there against hand-built blobs.

## What the kernel reads

`probe` in `src/main.rs` runs the lookups and returns a `Platform` struct that `kmain` keeps on its stack.

| Field | Node on QEMU `virt` | Matched by |
|---|---|---|
| `uart` | `/soc/serial@10000000` | `compatible` contains `ns16550a` |
| `test_device` | `/soc/test@100000` | `compatible` contains `sifive,test0` |
| `ram` | `/memory@80000000` | `device_type` is `memory` |
| `timebase_frequency` | `/cpus` | Name and depth |
| `hart_count` | `/cpus/cpu@0` and its siblings | `device_type` is `cpu` |
| `plic` | `/soc/interrupt-controller@c000000` | `compatible` contains `riscv,plic0` |
| `mswi` | `/soc/mswi@2000000`, or `/soc/clint@2000000` | `compatible` contains `riscv,aclint-mswi`, or else `sifive,clint0` |
| `sswi` | `/soc/sswi@2f00000`, if present | `compatible` contains `riscv,aclint-sswi` |
| `block_device` | One of `/soc/virtio_mmio@10001000` to `@10008000`, if any | `compatible` contains `virtio,mmio` and the slot’s registers identify a block device |

The tree lists all eight VirtIO slots whether or not a device sits behind them. For those, `probe` passes a closure that reads two registers of each slot and keeps the first one that holds a disk.

```rust
let uart = tree.mmio("ns16550a")?;
unsafe { uart::init(paging::physical_to_virtual(uart.start)) };
let test_device = tree.mmio("sifive,test0")?;
unsafe { test_device::init(paging::physical_to_virtual(test_device.start)) };
let block_device = tree.mmio_device("virtio,mmio", |slot| {
    unsafe { virtio_block::is_block_device(paging::physical_to_virtual(slot.start)) }
})?;
```

The order matters. Until `uart::init` runs, there is no console and `print` drops its output. So `probe` looks up the UART first and sets it up immediately, then the test device that powers QEMU off, then the rest. An error before the UART is found panics silently.

## Trade-offs

- **Passes.** Each lookup walks the tree from the start, so `probe` makes about ten passes over a blob of a few kilobytes. Linux unflattens the blob into a tree of structs once and queries that. mret has no allocator at this point and runs the lookups once.
- **Coverage.** The parser handles what QEMU `virt` produces. It ignores `ranges`, so a child’s `reg` is taken as a physical address, which is right under `/soc`. It uses the first entry of the first memory node. It counts the `cpu` nodes and assumes their IDs are `0..count`. It doesn’t follow `interrupt-parent`.
- **Hardcoded values.** The load and link addresses of the image stay in `linker.ld`. The UART’s interrupt source and the numbering of the PLIC contexts are constants in `src/plic.rs`, though the tree has both.
- **Trust.** The parser can check that a blob is well formed. It can’t check that the tree describes the machine it’s running on. A wrong `reg` makes a driver write to that address, which is why every driver’s `init` is `unsafe`.

## References

- The Devicetree Specification defines the blob format in chapter 5 and the standard properties (`reg`, `compatible`, `#address-cells`) in chapter 2. [Devicetree Specification](https://www.devicetree.org/specifications/)
- QEMU can write the tree it generates with `-machine virt,dumpdtb=virt.dtb`, and `dtc -I dtb -O dts virt.dtb` decompiles it. [QEMU `virt` documentation](https://www.qemu.org/docs/master/system/riscv/virt.html)
- Linux’s early parser scans the flat blob before memory allocation works, then unflattens it. [Linux `drivers/of/fdt.c`](https://github.com/torvalds/linux/blob/master/drivers/of/fdt.c)
