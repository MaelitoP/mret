//! The parser of the flattened device tree that describes the machine.

#![cfg_attr(not(test), no_std)]

use core::ffi::CStr;
use core::ops::Range;
use core::{fmt, ptr, slice};

const MAGIC: u32 = 0xd00d_feed;
const SUPPORTED_VERSION: u32 = 17;
const HEADER_SIZE: usize = 40;
const MAX_DEPTH: usize = 16;
const CELL_SIZE: usize = 4;

const HEADER_MAGIC: usize = 0;
const HEADER_TOTAL_SIZE: usize = 4;
const HEADER_STRUCTURE_OFFSET: usize = 8;
const HEADER_STRINGS_OFFSET: usize = 12;
const HEADER_VERSION: usize = 20;
const HEADER_LAST_COMPATIBLE_VERSION: usize = 24;
const HEADER_STRINGS_SIZE: usize = 32;
const HEADER_STRUCTURE_SIZE: usize = 36;

const TOKEN_BEGIN_NODE: u32 = 1;
const TOKEN_END_NODE: u32 = 2;
const TOKEN_PROPERTY: u32 = 3;
const TOKEN_NOP: u32 = 4;
const TOKEN_END: u32 = 9;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    BadMagic(u32),
    UnsupportedVersion(u32),
    Malformed,
    TooDeep,
    UnsupportedCells(u32),
    Missing(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(magic) => write!(f, "bad magic {magic:#x}"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported version {version}"),
            Self::Malformed => f.write_str("malformed blob"),
            Self::TooDeep => write!(f, "nodes nested more than {MAX_DEPTH} deep"),
            Self::UnsupportedCells(count) => write!(f, "unsupported cell count {count}"),
            Self::Missing(name) => write!(f, "no {name}"),
        }
    }
}

pub struct MmioDevice {
    pub reg: Range<usize>,
    /// The node's `interrupts`, a number that only means something to its interrupt controller.
    pub interrupt: u32,
}

/// A flattened device tree, read in place.
pub struct DeviceTree<'a> {
    structure: &'a [u8],
    strings: &'a [u8],
    size: usize,
}

impl<'a> DeviceTree<'a> {
    /// # Safety
    ///
    /// `addr` must be the address of a device tree blob: its 40-byte header and the `totalsize`
    /// bytes the header announces must be readable and must not be written for `'a`. A wrong
    /// `addr` is not reliably detected.
    pub unsafe fn from_addr(addr: usize) -> Result<Self, Error> {
        let blob = ptr::with_exposed_provenance::<u8>(addr);
        // SAFETY: the caller guarantees a readable header at `addr`.
        let size = total_size(unsafe { slice::from_raw_parts(blob, HEADER_SIZE) })?;
        // SAFETY: the caller guarantees that the blob's `totalsize` bytes are readable.
        Self::from_bytes(unsafe { slice::from_raw_parts(blob, size) })
    }

    fn from_bytes(blob: &'a [u8]) -> Result<Self, Error> {
        let size = total_size(blob)?;
        let blob = blob.get(..size).ok_or(Error::Malformed)?;
        let version = word(blob, HEADER_VERSION)?;
        // The structure block's size is in the header since version 17.
        if version < SUPPORTED_VERSION
            || word(blob, HEADER_LAST_COMPATIBLE_VERSION)? > SUPPORTED_VERSION
        {
            return Err(Error::UnsupportedVersion(version));
        }
        Ok(Self {
            structure: block(blob, HEADER_STRUCTURE_OFFSET, HEADER_STRUCTURE_SIZE)?,
            strings: block(blob, HEADER_STRINGS_OFFSET, HEADER_STRINGS_SIZE)?,
            size,
        })
    }

    /// The size of the whole blob in bytes, header included.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The first `reg` entry of the first node whose `compatible` list holds `compatible`.
    pub fn mmio(&self, compatible: &'static str) -> Result<Range<usize>, Error> {
        self.find_mmio(compatible)?
            .ok_or(Error::Missing(compatible))
    }

    /// As `mmio`, or `None` when no node's `compatible` list holds `compatible`.
    pub fn find_mmio(&self, compatible: &str) -> Result<Option<Range<usize>>, Error> {
        self.find(|node| node.is_compatible(compatible))?
            .map(|node| node.reg())
            .transpose()
    }

    /// The first node whose `compatible` list holds `compatible` and whose `reg` `matches`
    /// accepts. `interrupts` is only read on that node.
    pub fn mmio_device(
        &self,
        compatible: &str,
        mut matches: impl FnMut(&Range<usize>) -> bool,
    ) -> Result<Option<MmioDevice>, Error> {
        self.find(|node| Ok(node.is_compatible(compatible)? && matches(&node.reg()?)))?
            .map(|node| {
                Ok(MmioDevice {
                    reg: node.reg()?,
                    interrupt: node.interrupt()?,
                })
            })
            .transpose()
    }

    /// The first `reg` entry of the first memory node.
    pub fn memory(&self) -> Result<Range<usize>, Error> {
        self.find(|node| Ok(node.property("device_type")? == Some(b"memory\0")))?
            .ok_or(Error::Missing("memory"))?
            .reg()
    }

    /// The frequency of the `time` counter in Hz, from `/cpus`.
    pub fn timebase_frequency(&self) -> Result<usize, Error> {
        let value = self
            .find(|node| Ok(node.depth == 1 && node.name == b"cpus"))?
            .ok_or(Error::Missing("cpus"))?
            .property("timebase-frequency")?
            .ok_or(Error::Missing("timebase-frequency"))?;
        match (value.len(), big_endian(value)) {
            (4 | 8, frequency) if frequency != 0 => Ok(frequency),
            _ => Err(Error::Malformed),
        }
    }

    /// How many nodes have `device_type = "cpu"`: the machine's harts.
    pub fn hart_count(&self) -> Result<usize, Error> {
        let mut count = 0;
        let mut nodes = self.nodes();
        while let Some(node) = nodes.next_node()? {
            if node.property("device_type")? == Some(b"cpu\0") {
                count += 1;
            }
        }
        if count == 0 {
            return Err(Error::Missing("cpu"));
        }
        Ok(count)
    }

    /// The first node `matches` accepts, parents before their children.
    fn find(
        &self,
        mut matches: impl FnMut(&Node<'a>) -> Result<bool, Error>,
    ) -> Result<Option<Node<'a>>, Error> {
        let mut nodes = self.nodes();
        while let Some(node) = nodes.next_node()? {
            if matches(&node)? {
                return Ok(Some(node));
            }
        }
        Ok(None)
    }

    /// Every node, parents before their children.
    fn nodes(&self) -> Nodes<'a> {
        Nodes {
            structure: self.structure,
            strings: self.strings,
            depth: 0,
            cells: [Cells::DEFAULT; MAX_DEPTH],
        }
    }
}

struct Node<'a> {
    name: &'a [u8],
    depth: usize,
    /// The structure block from this node's first property on.
    properties: &'a [u8],
    strings: &'a [u8],
    /// How the parent node says this node's `reg` is laid out.
    cells: Cells,
}

impl<'a> Node<'a> {
    fn property(&self, name: &str) -> Result<Option<&'a [u8]>, Error> {
        let mut structure = self.properties;
        // A node's properties all come before its first child.
        while let Token::Property { name_offset, value } = next_token(&mut structure)? {
            let property = self.strings.get(name_offset..).ok_or(Error::Malformed)?;
            if string(property)? == name.as_bytes() {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    fn is_compatible(&self, compatible: &str) -> Result<bool, Error> {
        Ok(self.property("compatible")?.is_some_and(|list| {
            list.split(|&byte| byte == 0)
                .any(|entry| entry == compatible.as_bytes())
        }))
    }

    /// The first entry of `reg`, as an address range. Addresses are not translated through the
    /// parents' `ranges`.
    fn reg(&self) -> Result<Range<usize>, Error> {
        let mut reg = self.property("reg")?.ok_or(Error::Missing("reg"))?;
        let start = take_cells(&mut reg, self.cells.address)?;
        let size = take_cells(&mut reg, self.cells.size)?;
        let end = start.checked_add(size).ok_or(Error::Malformed)?;
        Ok(start..end)
    }

    /// `interrupts`, which must be one cell: the `#interrupt-cells` of the interrupt parent is
    /// not looked up.
    fn interrupt(&self) -> Result<u32, Error> {
        let interrupts = self
            .property("interrupts")?
            .ok_or(Error::Missing("interrupts"))?;
        match interrupts.len() {
            CELL_SIZE => word(interrupts, 0),
            len if len % CELL_SIZE != 0 => Err(Error::Malformed),
            len => Err(Error::UnsupportedCells((len / CELL_SIZE) as u32)),
        }
    }

    fn cell_count(&self, name: &str, default: u32) -> Result<u32, Error> {
        match self.property(name)? {
            Some(value) => word(value, 0),
            None => Ok(default),
        }
    }
}

/// The `#address-cells` and `#size-cells` of a node: the layout of its children's `reg`.
#[derive(Clone, Copy)]
struct Cells {
    address: u32,
    size: u32,
}

impl Cells {
    const DEFAULT: Self = Self {
        address: 2,
        size: 1,
    };
}

struct Nodes<'a> {
    structure: &'a [u8],
    strings: &'a [u8],
    depth: usize,
    /// `cells[depth]` is what the open node at `depth` declares for its children.
    cells: [Cells; MAX_DEPTH],
}

impl<'a> Nodes<'a> {
    fn next_node(&mut self) -> Result<Option<Node<'a>>, Error> {
        loop {
            match next_token(&mut self.structure)? {
                Token::BeginNode(name) => {
                    let cells = match self.depth.checked_sub(1) {
                        Some(parent) => self.cells[parent],
                        None => Cells::DEFAULT,
                    };
                    let node = Node {
                        name,
                        depth: self.depth,
                        properties: self.structure,
                        strings: self.strings,
                        cells,
                    };
                    *self.cells.get_mut(self.depth).ok_or(Error::TooDeep)? = Cells {
                        address: node.cell_count("#address-cells", Cells::DEFAULT.address)?,
                        size: node.cell_count("#size-cells", Cells::DEFAULT.size)?,
                    };
                    self.depth += 1;
                    return Ok(Some(node));
                }
                Token::EndNode => {
                    self.depth = self.depth.checked_sub(1).ok_or(Error::Malformed)?;
                }
                Token::Property { .. } => {}
                Token::End => return Ok(None),
            }
        }
    }
}

enum Token<'a> {
    BeginNode(&'a [u8]),
    EndNode,
    Property { name_offset: usize, value: &'a [u8] },
    End,
}

fn next_token<'a>(structure: &mut &'a [u8]) -> Result<Token<'a>, Error> {
    loop {
        match take_word(structure)? {
            TOKEN_BEGIN_NODE => {
                let name = string(structure)?;
                take_padded(structure, name.len() + 1)?;
                return Ok(Token::BeginNode(name));
            }
            TOKEN_END_NODE => return Ok(Token::EndNode),
            TOKEN_PROPERTY => {
                let len = take_word(structure)? as usize;
                let name_offset = take_word(structure)? as usize;
                let value = take_padded(structure, len)?;
                return Ok(Token::Property { name_offset, value });
            }
            TOKEN_NOP => {}
            TOKEN_END => return Ok(Token::End),
            _ => return Err(Error::Malformed),
        }
    }
}

fn take_word(bytes: &mut &[u8]) -> Result<u32, Error> {
    let (word, rest) = bytes.split_first_chunk().ok_or(Error::Malformed)?;
    *bytes = rest;
    Ok(u32::from_be_bytes(*word))
}

/// Takes `len` bytes and the padding that aligns what follows on a cell.
fn take_padded<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
    let value = bytes.get(..len).ok_or(Error::Malformed)?;
    *bytes = bytes
        .get(len.next_multiple_of(CELL_SIZE)..)
        .ok_or(Error::Malformed)?;
    Ok(value)
}

fn take_cells(bytes: &mut &[u8], count: u32) -> Result<usize, Error> {
    if !(1..=2).contains(&count) {
        return Err(Error::UnsupportedCells(count));
    }
    let (value, rest) = bytes
        .split_at_checked(count as usize * CELL_SIZE)
        .ok_or(Error::Malformed)?;
    *bytes = rest;
    Ok(big_endian(value))
}

fn total_size(blob: &[u8]) -> Result<usize, Error> {
    let magic = word(blob, HEADER_MAGIC)?;
    if magic != MAGIC {
        return Err(Error::BadMagic(magic));
    }
    Ok(word(blob, HEADER_TOTAL_SIZE)? as usize)
}

fn block(blob: &[u8], offset_field: usize, size_field: usize) -> Result<&[u8], Error> {
    let offset = word(blob, offset_field)? as usize;
    let size = word(blob, size_field)? as usize;
    blob.get(offset..)
        .and_then(|block| block.get(..size))
        .ok_or(Error::Malformed)
}

fn word(bytes: &[u8], offset: usize) -> Result<u32, Error> {
    bytes
        .get(offset..)
        .and_then(|bytes| bytes.first_chunk())
        .map(|word| u32::from_be_bytes(*word))
        .ok_or(Error::Malformed)
}

/// The NUL-terminated string at the start of `bytes`, without the NUL.
fn string(bytes: &[u8]) -> Result<&[u8], Error> {
    CStr::from_bytes_until_nul(bytes)
        .map(CStr::to_bytes)
        .map_err(|_| Error::Malformed)
}

/// At most 8 bytes, or the high ones are lost.
fn big_endian(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .fold(0, |value, &byte| value << 8 | usize::from(byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blob in the making: the structure block without its final `END`, and the strings block.
    /// The tokens are the numbers of the specification, not the parser's constants.
    #[derive(Default)]
    struct Blob {
        structure: Vec<u8>,
        strings: Vec<u8>,
    }

    impl Blob {
        fn word(&mut self, word: u32) -> &mut Self {
            self.structure.extend(word.to_be_bytes());
            self
        }

        fn padded(&mut self, bytes: &[u8]) -> &mut Self {
            self.structure.extend(bytes);
            let len = self.structure.len().next_multiple_of(CELL_SIZE);
            self.structure.resize(len, 0);
            self
        }

        fn begin(&mut self, name: &str) -> &mut Self {
            self.word(1).padded(&[name.as_bytes(), &[0]].concat())
        }

        fn nop(&mut self) -> &mut Self {
            self.word(4)
        }

        fn end(&mut self) -> &mut Self {
            self.word(2)
        }

        fn property(&mut self, name: &str, value: &[u8]) -> &mut Self {
            let name_offset = self.strings.len() as u32;
            self.strings.extend(name.as_bytes());
            self.strings.push(0);
            self.word(3)
                .word(value.len() as u32)
                .word(name_offset)
                .padded(value)
        }

        fn cells(&mut self, name: &str, cells: &[u32]) -> &mut Self {
            let value: Vec<u8> = cells.iter().flat_map(|cell| cell.to_be_bytes()).collect();
            self.property(name, &value)
        }

        /// The header is written field by field, in the order of the specification.
        fn build(&self) -> Vec<u8> {
            let header_size = 40;
            let structure_size = self.structure.len() + 4;
            let strings_offset = header_size + structure_size;
            let header = [
                0xd00d_feed,
                strings_offset + self.strings.len(),
                header_size,
                strings_offset,
                header_size,
                17,
                16,
                0,
                self.strings.len(),
                structure_size,
            ];
            let mut blob: Vec<u8> = header
                .iter()
                .flat_map(|&word| (word as u32).to_be_bytes())
                .collect();
            blob.extend(&self.structure);
            blob.extend(9u32.to_be_bytes());
            blob.extend(&self.strings);
            blob
        }
    }

    fn with_word(mut blob: Vec<u8>, offset: usize, word: u32) -> Vec<u8> {
        blob[offset..offset + 4].copy_from_slice(&word.to_be_bytes());
        blob
    }

    // Where the specification puts the fields of the header that the tests change.
    const STRUCTURE_OFFSET: usize = 8;
    const VERSION: usize = 20;
    const LAST_COMPATIBLE_VERSION: usize = 24;
    const STRINGS_SIZE: usize = 32;
    const STRUCTURE_SIZE: usize = 36;

    /// The nodes the kernel looks for, laid out as QEMU virt lays them out.
    fn machine() -> Blob {
        let mut blob = Blob::default();
        blob.begin("")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .begin("memory@80000000")
            .property("device_type", b"memory\0")
            .cells("reg", &[0, 0x8000_0000, 0, 0x800_0000])
            .end()
            .begin("cpus")
            .cells("#address-cells", &[1])
            .cells("#size-cells", &[0])
            .cells("timebase-frequency", &[10_000_000])
            .begin("cpu@0")
            .property("device_type", b"cpu\0")
            .cells("reg", &[0])
            .end()
            .begin("cpu@1")
            .property("device_type", b"cpu\0")
            .cells("reg", &[1])
            .end()
            .end()
            .begin("soc")
            .cells("#address-cells", &[2])
            .cells("#size-cells", &[2])
            .nop()
            .begin("serial@10000000")
            .property("compatible", b"ns16550a\0")
            .cells("reg", &[0, 0x1000_0000, 0, 0x100])
            .end()
            .begin("plic@c000000")
            .property("compatible", b"sifive,plic-1.0.0\0riscv,plic0\0")
            .cells("reg", &[0, 0xc00_0000, 0, 0x60_0000])
            .end()
            .begin("virtio_mmio@10001000")
            .property("compatible", b"virtio,mmio\0")
            .cells("reg", &[0, 0x1000_1000, 0, 0x1000])
            .cells("interrupts", &[1])
            .end()
            .begin("virtio_mmio@10002000")
            .property("compatible", b"virtio,mmio\0")
            .cells("reg", &[0, 0x1000_2000, 0, 0x1000])
            .cells("interrupts", &[2])
            .end()
            .end()
            .end();
        blob
    }

    /// A root with one `device` node that is `compatible` with "device".
    fn device(root: impl FnOnce(&mut Blob), node: impl FnOnce(&mut Blob)) -> Vec<u8> {
        let mut blob = Blob::default();
        blob.begin("");
        root(&mut blob);
        blob.begin("device").property("compatible", b"device\0");
        node(&mut blob);
        blob.end().end();
        blob.build()
    }

    #[test]
    fn lookups_find_the_nodes_of_a_machine() {
        let blob = machine().build();
        let tree = DeviceTree::from_bytes(&blob).unwrap();
        assert_eq!(tree.size(), blob.len());
        assert_eq!(tree.memory(), Ok(0x8000_0000..0x8800_0000));
        assert_eq!(tree.timebase_frequency(), Ok(10_000_000));
        assert_eq!(tree.hart_count(), Ok(2));
        assert_eq!(tree.mmio("ns16550a"), Ok(0x1000_0000..0x1000_0100));
        assert_eq!(tree.mmio("riscv,plic0"), Ok(0xc00_0000..0xc60_0000));
        assert_eq!(tree.find_mmio("riscv,aclint-sswi"), Ok(None));
        assert_eq!(
            tree.mmio("riscv,aclint-sswi"),
            Err(Error::Missing("riscv,aclint-sswi"))
        );

        let second = tree
            .mmio_device("virtio,mmio", |reg| reg.start == 0x1000_2000)
            .unwrap()
            .expect("the second slot");
        assert_eq!(second.reg, 0x1000_2000..0x1000_3000);
        assert_eq!(second.interrupt, 2);
        assert!(
            tree.mmio_device("virtio,mmio", |_| false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn from_addr_reads_the_size_from_the_header() {
        let blob = machine().build();
        // SAFETY: `blob` is a whole device tree blob that outlives `tree`.
        let tree = unsafe { DeviceTree::from_addr(blob.as_ptr().expose_provenance()) }.unwrap();
        assert_eq!(tree.size(), blob.len());
        assert_eq!(tree.hart_count(), Ok(2));
    }

    #[test]
    fn from_bytes_accepts_a_later_version_that_version_17_can_read() {
        for (version, last_compatible) in [(17, 17), (18, 16), (18, 17)] {
            let blob = with_word(machine().build(), VERSION, version);
            let blob = with_word(blob, LAST_COMPATIBLE_VERSION, last_compatible);
            let tree = DeviceTree::from_bytes(&blob).unwrap();
            assert_eq!(tree.hart_count(), Ok(2), "version {version}");
        }
    }

    #[test]
    fn from_bytes_refuses_each_bad_header() {
        let blob = machine().build();
        let size = blob.len() as u32;
        let cases = [
            (
                with_word(blob.clone(), 0, 0xfeed_d00d),
                Error::BadMagic(0xfeed_d00d),
            ),
            (
                with_word(blob.clone(), VERSION, 16),
                Error::UnsupportedVersion(16),
            ),
            (
                with_word(blob.clone(), LAST_COMPATIBLE_VERSION, 18),
                Error::UnsupportedVersion(17),
            ),
            (blob[..7].to_vec(), Error::Malformed),
            (blob[..blob.len() - 1].to_vec(), Error::Malformed),
            (
                with_word(blob.clone(), STRUCTURE_OFFSET, size + 1),
                Error::Malformed,
            ),
            (
                with_word(blob.clone(), STRINGS_SIZE, size),
                Error::Malformed,
            ),
        ];
        for (index, (blob, error)) in cases.into_iter().enumerate() {
            assert_eq!(
                DeviceTree::from_bytes(&blob).err(),
                Some(error),
                "case {index}"
            );
        }
    }

    #[test]
    fn lookups_refuse_each_malformed_structure() {
        let truncated = |blob: &Blob| {
            let size = blob.structure.len() as u32;
            with_word(blob.build(), STRUCTURE_SIZE, size)
        };
        let mut unknown_token = Blob::default();
        unknown_token.begin("").word(5).end();
        let mut no_end = Blob::default();
        no_end.begin("").end();
        let mut unterminated_name = Blob::default();
        unterminated_name.word(1).padded(b"root");
        let mut unopened_end = Blob::default();
        unopened_end.begin("").end().end();
        let mut value_past_the_block = Blob::default();
        value_past_the_block.begin("").word(3).word(8).word(0);
        let mut name_past_the_strings = Blob::default();
        name_past_the_strings
            .begin("")
            .word(3)
            .word(0)
            .word(1)
            .end();
        let cases = [
            ("unknown token", unknown_token.build()),
            ("no END", truncated(&no_end)),
            ("unterminated name", truncated(&unterminated_name)),
            ("END_NODE without a node", unopened_end.build()),
            ("value past the block", truncated(&value_past_the_block)),
            ("name past the strings", name_past_the_strings.build()),
        ];
        for (name, blob) in cases {
            let tree = DeviceTree::from_bytes(&blob).unwrap();
            assert_eq!(tree.hart_count(), Err(Error::Malformed), "{name}");
        }
    }

    #[test]
    fn nodes_nest_sixteen_deep_and_no_deeper() {
        let nested = |depth: usize| {
            let mut blob = Blob::default();
            for _ in 0..depth {
                blob.begin("node");
            }
            blob.property("device_type", b"cpu\0");
            for _ in 0..depth {
                blob.end();
            }
            blob.build()
        };
        let deepest = nested(16);
        let tree = DeviceTree::from_bytes(&deepest).unwrap();
        assert_eq!(tree.hart_count(), Ok(1));
        let too_deep = nested(17);
        let tree = DeviceTree::from_bytes(&too_deep).unwrap();
        assert_eq!(tree.hart_count(), Err(Error::TooDeep));
    }

    #[test]
    fn reg_is_laid_out_by_the_cells_of_the_parent() {
        /// The parent's cell counts, the node's `reg`, and what the lookup returns.
        type Case = (
            &'static [(&'static str, u32)],
            &'static [u32],
            Result<Range<usize>, Error>,
        );
        let cases: [Case; 8] = [
            (&[], &[0, 0x1000, 0x10], Ok(0x1000..0x1010)),
            (
                &[("#address-cells", 1), ("#size-cells", 1)],
                &[0x1000, 0x10],
                Ok(0x1000..0x1010),
            ),
            (
                &[("#address-cells", 2), ("#size-cells", 2)],
                &[1, 0x1000, 0, 0x10],
                Ok(0x1_0000_1000..0x1_0000_1010),
            ),
            (
                &[("#address-cells", 3)],
                &[0, 0, 0x1000, 0x10],
                Err(Error::UnsupportedCells(3)),
            ),
            (
                &[("#size-cells", 0)],
                &[0, 0x1000],
                Err(Error::UnsupportedCells(0)),
            ),
            (&[], &[0, 0x1000], Err(Error::Malformed)),
            (
                &[("#size-cells", 2)],
                &[u32::MAX, u32::MAX, 0, 1],
                Err(Error::Malformed),
            ),
            (&[], &[], Err(Error::Malformed)),
        ];
        for (index, (cells, reg, expected)) in cases.into_iter().enumerate() {
            let blob = device(
                |root| {
                    for (name, count) in cells {
                        root.cells(name, &[*count]);
                    }
                },
                |node| {
                    node.cells("reg", reg);
                },
            );
            let tree = DeviceTree::from_bytes(&blob).unwrap();
            assert_eq!(tree.mmio("device"), expected, "case {index}");
        }
    }

    #[test]
    fn mmio_device_needs_a_reg_and_an_interrupt_of_one_cell() {
        let mmio_device_error = |node: fn(&mut Blob)| {
            let blob = device(|_| {}, node);
            let tree = DeviceTree::from_bytes(&blob).unwrap();
            tree.mmio_device("device", |_| true).err()
        };
        assert_eq!(
            mmio_device_error(|node| {
                node.cells("interrupts", &[1]);
            }),
            Some(Error::Missing("reg"))
        );
        assert_eq!(
            mmio_device_error(|node| {
                node.cells("reg", &[0, 0, 1]);
            }),
            Some(Error::Missing("interrupts"))
        );
        assert_eq!(
            mmio_device_error(|node| {
                node.cells("reg", &[0, 0, 1]).cells("interrupts", &[1, 2]);
            }),
            Some(Error::UnsupportedCells(2))
        );
        assert_eq!(
            mmio_device_error(|node| {
                node.cells("reg", &[0, 0, 1])
                    .property("interrupts", &[0, 0, 1]);
            }),
            Some(Error::Malformed)
        );
    }

    #[test]
    fn lookups_name_the_node_or_the_property_that_is_missing() {
        let empty = device(|_| {}, |_| {});
        let tree = DeviceTree::from_bytes(&empty).unwrap();
        assert_eq!(tree.memory(), Err(Error::Missing("memory")));
        assert_eq!(tree.hart_count(), Err(Error::Missing("cpu")));
        assert_eq!(tree.timebase_frequency(), Err(Error::Missing("cpus")));

        let frequency = |value: Option<&[u8]>| {
            let mut blob = Blob::default();
            blob.begin("").begin("cpus");
            if let Some(value) = value {
                blob.property("timebase-frequency", value);
            }
            blob.end().end();
            let blob = blob.build();
            DeviceTree::from_bytes(&blob).unwrap().timebase_frequency()
        };
        assert_eq!(frequency(None), Err(Error::Missing("timebase-frequency")));
        assert_eq!(frequency(Some(&[0, 0, 0, 0])), Err(Error::Malformed));
        assert_eq!(frequency(Some(&[1, 2, 3])), Err(Error::Malformed));
        assert_eq!(frequency(Some(&[0, 0, 0, 0, 0, 0, 1, 0])), Ok(256));
    }
}
