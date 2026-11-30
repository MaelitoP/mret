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

#[derive(Debug)]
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
