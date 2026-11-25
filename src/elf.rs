use core::fmt;
use core::ops::Range;

use crate::page::PAGE_SIZE;
use crate::paging::Permissions;

const MAGIC: &[u8] = b"\x7fELF";
const CLASS_64: u8 = 2;
const DATA_LITTLE_ENDIAN: u8 = 1;
const TYPE_EXECUTABLE: u16 = 2;
const MACHINE_RISCV: u16 = 243;
const HEADER_SIZE: usize = 64;
const PROGRAM_HEADER_SIZE: usize = 56;
pub const MAX_SEGMENTS: usize = 8;
/// How many of a file's first bytes `Elf::parse` is given: the ELF header and the program headers
/// must end inside them.
pub const PREFIX_SIZE: usize = 1024;

const HEADER_CLASS: usize = 4;
const HEADER_DATA: usize = 5;
const HEADER_TYPE: usize = 16;
const HEADER_MACHINE: usize = 18;
const HEADER_ENTRY: usize = 24;
const HEADER_PROGRAM_HEADERS_OFFSET: usize = 32;
const HEADER_PROGRAM_HEADER_SIZE: usize = 54;
const HEADER_PROGRAM_HEADER_COUNT: usize = 56;

const PROGRAM_HEADER_TYPE: usize = 0;
const PROGRAM_HEADER_FLAGS: usize = 4;
const PROGRAM_HEADER_OFFSET: usize = 8;
const PROGRAM_HEADER_ADDRESS: usize = 16;
const PROGRAM_HEADER_FILE_SIZE: usize = 32;
const PROGRAM_HEADER_MEMORY_SIZE: usize = 40;

const SEGMENT_LOAD: u32 = 1;
const SEGMENT_DYNAMIC: u32 = 2;
const SEGMENT_INTERPRETER: u32 = 3;
const SEGMENT_THREAD_LOCAL: u32 = 7;

const FLAG_EXECUTE: u32 = 1;
const FLAG_WRITE: u32 = 2;
const FLAG_READ: u32 = 4;
const FLAGS_READ_WRITE: u32 = FLAG_READ | FLAG_WRITE;
const FLAGS_READ_EXECUTE: u32 = FLAG_READ | FLAG_EXECUTE;
const FLAGS_ACCESS: u32 = FLAG_READ | FLAG_WRITE | FLAG_EXECUTE;

#[derive(Debug)]
pub enum Error {
    Truncated,
    ProgramHeadersPastPrefix,
    BadMagic,
    UnsupportedFormat,
    UnsupportedType(u16),
    UnsupportedMachine(u16),
    UnsupportedSegment(u32),
    BadPermissions(u32),
    MalformedSegment,
    SegmentOutOfRange,
    Overlap,
    TooManySegments,
    BadEntry(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("a header or a segment is outside the file"),
            Self::ProgramHeadersPastPrefix => write!(
                f,
                "the program headers end past the first {PREFIX_SIZE} bytes"
            ),
            Self::BadMagic => f.write_str("not an ELF file"),
            Self::UnsupportedFormat => {
                f.write_str("not a 64-bit little-endian ELF with 56-byte program headers")
            }
            Self::UnsupportedType(kind) => write!(f, "not an executable (type {kind})"),
            Self::UnsupportedMachine(machine) => write!(f, "not for RISC-V (machine {machine})"),
            Self::UnsupportedSegment(kind) => write!(f, "unsupported program header type {kind}"),
            Self::BadPermissions(flags) => write!(
                f,
                "segment flags {flags:#x} are not read, read-write or read-execute"
            ),
            Self::MalformedSegment => f.write_str("malformed segment"),
            Self::SegmentOutOfRange => f.write_str("segment outside the allowed addresses"),
            Self::Overlap => f.write_str("segments out of order or sharing a page"),
            Self::TooManySegments => write!(f, "more than {MAX_SEGMENTS} segments"),
            Self::BadEntry(entry) => write!(f, "entry {entry:#x} is not in an executable segment"),
        }
    }
}

/// A part of the program to map: the `data_size` bytes at `offset` in the file go to `address`,
/// then zeroes up to `end`.
#[derive(Clone, Copy)]
pub struct Segment {
    address: usize,
    end: usize,
    offset: usize,
    data_size: usize,
    permissions: Permissions,
}

impl Segment {
    /// `None` for a segment that takes no memory. `file_size` is the size of the whole file.
    fn parse(header: &[u8], file_size: u64) -> Result<Option<Self>, Error> {
        let memory_size = usize_at(header, PROGRAM_HEADER_MEMORY_SIZE)?;
        if memory_size == 0 {
            return Ok(None);
        }
        let flags = u32_at(header, PROGRAM_HEADER_FLAGS)?;
        // A RISC-V page table entry cannot say write-only, and nothing may be written then run.
        let permissions = match flags & FLAGS_ACCESS {
            FLAG_READ => Permissions::Read,
            FLAGS_READ_WRITE => Permissions::ReadWrite,
            FLAGS_READ_EXECUTE => Permissions::ReadExecute,
            _ => return Err(Error::BadPermissions(flags)),
        };
        let offset = usize_at(header, PROGRAM_HEADER_OFFSET)?;
        let data_size = usize_at(header, PROGRAM_HEADER_FILE_SIZE)?;
        if offset
            .checked_add(data_size)
            .is_none_or(|end| end as u64 > file_size)
        {
            return Err(Error::Truncated);
        }
        let address = usize_at(header, PROGRAM_HEADER_ADDRESS)?;
        let end = address
            .checked_add(memory_size)
            .ok_or(Error::MalformedSegment)?;
        if end.checked_next_multiple_of(PAGE_SIZE).is_none()
            || data_size > memory_size
            || address % PAGE_SIZE != offset % PAGE_SIZE
        {
            return Err(Error::MalformedSegment);
        }
        Ok(Some(Self {
            address,
            end,
            offset,
            data_size,
            permissions,
        }))
    }

    /// The addresses that hold the file's bytes. The rest of the segment is zeroes.
    pub fn data_range(&self) -> Range<usize> {
        self.address..self.address + self.data_size
    }

    /// Where the byte that goes to the start of `data_range` is in the file. The bytes of the
    /// whole range are inside the file.
    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn permissions(&self) -> Permissions {
        self.permissions
    }

    /// The addresses of the pages the segment touches, from a page boundary to a page boundary.
    pub fn page_range(&self) -> Range<usize> {
        self.address - self.address % PAGE_SIZE..self.end.next_multiple_of(PAGE_SIZE)
    }
}

/// An ELF64 RISC-V executable that passed every check of `parse`.
pub struct Elf {
    entry: usize,
    segments: [Option<Segment>; MAX_SEGMENTS],
}

impl Elf {
    /// Reads `prefix`, the first `PREFIX_SIZE` bytes of a file of `file_size` bytes, or all of it
    /// when it is shorter, as a program whose segments must be mapped inside `allowed`, a range of
    /// whole pages. The file is not trusted.
    ///
    /// # Errors
    ///
    /// If the file is not a little-endian ELF64 executable for RISC-V, if its program headers do
    /// not end inside `prefix`, if it has a `PT_DYNAMIC`, `PT_INTERP` or `PT_TLS` program header,
    /// or if a loadable segment:
    ///
    /// - has data outside the file, or more data than memory;
    /// - ends past the address space;
    /// - is not at the same offset in its page in the file and in memory;
    /// - is not readable, read-write or read-execute;
    /// - touches a page outside `allowed`, or one of the previous segment or below it.
    ///
    /// Also if more than 8 loadable segments take memory, or if the entry point is not in an
    /// executable one.
    pub fn parse(prefix: &[u8], file_size: u64, allowed: Range<usize>) -> Result<Self, Error> {
        if !prefix.starts_with(MAGIC) {
            return Err(Error::BadMagic);
        }
        let header = prefix.get(..HEADER_SIZE).ok_or(Error::Truncated)?;
        if header[HEADER_CLASS] != CLASS_64
            || header[HEADER_DATA] != DATA_LITTLE_ENDIAN
            || usize::from(u16_at(header, HEADER_PROGRAM_HEADER_SIZE)?) != PROGRAM_HEADER_SIZE
        {
            return Err(Error::UnsupportedFormat);
        }
        let kind = u16_at(header, HEADER_TYPE)?;
        if kind != TYPE_EXECUTABLE {
            return Err(Error::UnsupportedType(kind));
        }
        let machine = u16_at(header, HEADER_MACHINE)?;
        if machine != MACHINE_RISCV {
            return Err(Error::UnsupportedMachine(machine));
        }
        let offset = usize_at(header, HEADER_PROGRAM_HEADERS_OFFSET)?;
        let count = usize::from(u16_at(header, HEADER_PROGRAM_HEADER_COUNT)?);
        let end = offset
            .checked_add(count * PROGRAM_HEADER_SIZE)
            .ok_or(Error::Truncated)?;
        let Some(program_headers) = prefix.get(offset..end) else {
            return Err(if end as u64 > file_size {
                Error::Truncated
            } else {
                Error::ProgramHeadersPastPrefix
            });
        };

        let mut segments = [None; MAX_SEGMENTS];
        let mut free = segments.iter_mut();
        let mut previous_end = allowed.start;
        for program_header in program_headers.chunks_exact(PROGRAM_HEADER_SIZE) {
            match u32_at(program_header, PROGRAM_HEADER_TYPE)? {
                SEGMENT_LOAD => {}
                kind @ (SEGMENT_DYNAMIC | SEGMENT_INTERPRETER | SEGMENT_THREAD_LOCAL) => {
                    return Err(Error::UnsupportedSegment(kind));
                }
                _ => continue,
            }
            let Some(segment) = Segment::parse(program_header, file_size)? else {
                continue;
            };
            let page_range = segment.page_range();
            if page_range.start < allowed.start || page_range.end > allowed.end {
                return Err(Error::SegmentOutOfRange);
            }
            if page_range.start < previous_end {
                return Err(Error::Overlap);
            }
            previous_end = page_range.end;
            *free.next().ok_or(Error::TooManySegments)? = Some(segment);
        }

        let entry = usize_at(header, HEADER_ENTRY)?;
        let holds_entry = |segment: &Segment| {
            matches!(segment.permissions, Permissions::ReadExecute)
                && (segment.address..segment.end).contains(&entry)
        };
        if !segments.iter().flatten().any(holds_entry) {
            return Err(Error::BadEntry(entry));
        }
        Ok(Self { entry, segments })
    }

    pub fn entry(&self) -> usize {
        self.entry
    }

    /// The loadable segments, by ascending address. No two share a page.
    pub fn segments(&self) -> impl Iterator<Item = &Segment> {
        self.segments.iter().flatten()
    }
}

fn bytes_at<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], Error> {
    bytes
        .get(offset..)
        .and_then(|rest| rest.first_chunk())
        .copied()
        .ok_or(Error::Truncated)
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, Error> {
    bytes_at(bytes, offset).map(u16::from_le_bytes)
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, Error> {
    bytes_at(bytes, offset).map(u32::from_le_bytes)
}

fn usize_at(bytes: &[u8], offset: usize) -> Result<usize, Error> {
    bytes_at(bytes, offset).map(usize::from_le_bytes)
}
