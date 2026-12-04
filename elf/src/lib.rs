//! The parser of the ELF executables the kernel loads.

#![cfg_attr(not(test), no_std)]

use core::fmt;
use core::ops::Range;

use memory::page::PAGE_SIZE;
use memory::paging::Permissions;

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

#[derive(Debug, PartialEq, Eq)]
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
            segment.permissions == Permissions::ReadExecute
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

#[cfg(test)]
mod tests {
    use super::*;

    const LOAD: u32 = 1;
    const R: u32 = 4;
    const W: u32 = 2;
    const X: u32 = 1;

    const ALLOWED: Range<usize> = 0x4000_0000..0x4000_5000;
    const FILE_SIZE: u64 = 0x4000;
    const ENTRY: u64 = 0x4000_0004;

    #[derive(Clone, Copy)]
    struct Header {
        kind: u32,
        flags: u32,
        offset: u64,
        address: u64,
        file_size: u64,
        memory_size: u64,
    }

    const TEXT: Header = Header {
        kind: LOAD,
        flags: R | X,
        offset: 0x1000,
        address: 0x4000_0000,
        file_size: 0x800,
        memory_size: 0x800,
    };
    const RODATA: Header = Header {
        kind: LOAD,
        flags: R,
        offset: 0x2000,
        address: 0x4000_1000,
        file_size: 0x100,
        memory_size: 0x100,
    };
    // Its data runs to the end of the file, and its zeroes to the end of `ALLOWED`.
    const DATA: Header = Header {
        kind: LOAD,
        flags: R | W,
        offset: 0x3010,
        address: 0x4000_2010,
        file_size: 0xff0,
        memory_size: 0x2ff0,
    };

    /// The ELF header then the program headers, field by field in the order of the
    /// specification.
    fn image(entry: u64, headers: &[Header]) -> Vec<u8> {
        let mut image = b"\x7fELF\x02\x01\x01".to_vec();
        image.resize(16, 0);
        image.extend(2u16.to_le_bytes());
        image.extend(243u16.to_le_bytes());
        image.extend(1u32.to_le_bytes());
        image.extend(entry.to_le_bytes());
        image.extend(64u64.to_le_bytes());
        image.extend(0u64.to_le_bytes());
        image.extend(0u32.to_le_bytes());
        image.extend(64u16.to_le_bytes());
        image.extend(56u16.to_le_bytes());
        image.extend((headers.len() as u16).to_le_bytes());
        image.extend([0; 6]);
        for header in headers {
            image.extend(header.kind.to_le_bytes());
            image.extend(header.flags.to_le_bytes());
            for field in [
                header.offset,
                header.address,
                header.address,
                header.file_size,
                header.memory_size,
                0x1000,
            ] {
                image.extend(field.to_le_bytes());
            }
        }
        image
    }

    fn patched(offset: usize, bytes: &[u8]) -> Vec<u8> {
        let mut image = image(ENTRY, &[TEXT, RODATA, DATA]);
        image[offset..offset + bytes.len()].copy_from_slice(bytes);
        image
    }

    fn parse(image: &[u8]) -> Result<Elf, Error> {
        Elf::parse(image, FILE_SIZE, ALLOWED)
    }

    #[test]
    fn parse_keeps_the_loadable_segments_that_take_memory() {
        let ignored = Header {
            kind: 0x6474_e551,
            flags: R | W,
            offset: 0,
            address: 0,
            file_size: 0,
            memory_size: 0,
        };
        let empty = Header {
            flags: W | X,
            memory_size: 0,
            file_size: 0,
            ..TEXT
        };
        let elf = parse(&image(ENTRY, &[ignored, TEXT, empty, RODATA, DATA])).unwrap();
        assert_eq!(elf.entry(), ENTRY as usize);
        let segments: Vec<&Segment> = elf.segments().collect();
        let [text, rodata, data] = segments[..] else {
            panic!("{} segments", segments.len());
        };
        assert_eq!(text.permissions(), Permissions::ReadExecute);
        assert_eq!(text.data_range(), 0x4000_0000..0x4000_0800);
        assert_eq!(text.offset(), 0x1000);
        assert_eq!(text.page_range(), 0x4000_0000..0x4000_1000);
        assert_eq!(rodata.permissions(), Permissions::Read);
        assert_eq!(rodata.page_range(), 0x4000_1000..0x4000_2000);
        assert_eq!(data.permissions(), Permissions::ReadWrite);
        assert_eq!(data.data_range(), 0x4000_2010..0x4000_3000);
        assert_eq!(data.offset(), 0x3010);
        assert_eq!(data.page_range(), 0x4000_2000..0x4000_5000);
    }

    #[test]
    fn parse_refuses_each_bad_header() {
        let whole = image(ENTRY, &[TEXT, RODATA, DATA]);
        let mut past_prefix = patched(32, &1000u64.to_le_bytes());
        past_prefix.resize(PREFIX_SIZE, 0);
        let cases = [
            ("magic", patched(0, b"\x7fELG"), FILE_SIZE, Error::BadMagic),
            ("text", b"hello\n".to_vec(), 6, Error::BadMagic),
            (
                "header cut short",
                whole[..63].to_vec(),
                63,
                Error::Truncated,
            ),
            (
                "32-bit",
                patched(4, &[1]),
                FILE_SIZE,
                Error::UnsupportedFormat,
            ),
            (
                "big-endian",
                patched(5, &[2]),
                FILE_SIZE,
                Error::UnsupportedFormat,
            ),
            (
                "program header size",
                patched(54, &32u16.to_le_bytes()),
                FILE_SIZE,
                Error::UnsupportedFormat,
            ),
            (
                "shared object",
                patched(16, &3u16.to_le_bytes()),
                FILE_SIZE,
                Error::UnsupportedType(3),
            ),
            (
                "x86-64",
                patched(18, &62u16.to_le_bytes()),
                FILE_SIZE,
                Error::UnsupportedMachine(62),
            ),
            (
                "program headers cut short",
                whole[..whole.len() - 1].to_vec(),
                whole.len() as u64 - 1,
                Error::Truncated,
            ),
            (
                "program headers offset overflows",
                patched(32, &u64::MAX.to_le_bytes()),
                FILE_SIZE,
                Error::Truncated,
            ),
            (
                "program headers past the prefix",
                past_prefix,
                FILE_SIZE,
                Error::ProgramHeadersPastPrefix,
            ),
        ];
        for (name, prefix, file_size, error) in cases {
            assert_eq!(
                Elf::parse(&prefix, file_size, ALLOWED).err(),
                Some(error),
                "{name}"
            );
        }
    }

    #[test]
    fn parse_refuses_each_bad_segment() {
        let unsupported = |kind| [TEXT, Header { kind, ..RODATA }, DATA];
        let flags = |flags| [TEXT, RODATA, Header { flags, ..DATA }];
        let rodata = |rodata| [TEXT, rodata, DATA];
        let cases = [
            ("PT_DYNAMIC", unsupported(2), Error::UnsupportedSegment(2)),
            ("PT_INTERP", unsupported(3), Error::UnsupportedSegment(3)),
            ("PT_TLS", unsupported(7), Error::UnsupportedSegment(7)),
            ("no access", flags(0), Error::BadPermissions(0)),
            ("write-only", flags(W), Error::BadPermissions(W)),
            ("execute-only", flags(X), Error::BadPermissions(X)),
            (
                "writable and executable",
                flags(R | W | X),
                Error::BadPermissions(R | W | X),
            ),
            (
                "data past the file",
                rodata(Header {
                    offset: FILE_SIZE - 0xff,
                    ..RODATA
                }),
                Error::Truncated,
            ),
            (
                "data offset overflows",
                rodata(Header {
                    offset: u64::MAX,
                    ..RODATA
                }),
                Error::Truncated,
            ),
            (
                "more data than memory",
                rodata(Header {
                    memory_size: 0xff,
                    ..RODATA
                }),
                Error::MalformedSegment,
            ),
            (
                "end overflows",
                rodata(Header {
                    address: !0xfff,
                    memory_size: 0x1000,
                    ..RODATA
                }),
                Error::MalformedSegment,
            ),
            (
                "end of the last page overflows",
                rodata(Header {
                    address: !0xfff,
                    ..RODATA
                }),
                Error::MalformedSegment,
            ),
            (
                "not where its offset puts it in the page",
                rodata(Header {
                    offset: 0x2004,
                    ..RODATA
                }),
                Error::MalformedSegment,
            ),
            (
                "below the allowed range",
                [
                    Header {
                        address: 0x3fff_f000,
                        ..TEXT
                    },
                    RODATA,
                    DATA,
                ],
                Error::SegmentOutOfRange,
            ),
            (
                "past the allowed range",
                [
                    TEXT,
                    RODATA,
                    Header {
                        memory_size: 0x2ff1,
                        ..DATA
                    },
                ],
                Error::SegmentOutOfRange,
            ),
            (
                "from the last page of the previous one",
                [
                    Header {
                        memory_size: 0x1001,
                        ..TEXT
                    },
                    Header {
                        address: 0x4000_1800,
                        offset: 0x2800,
                        memory_size: 0x900,
                        ..RODATA
                    },
                    DATA,
                ],
                Error::Overlap,
            ),
            ("descending", [RODATA, TEXT, DATA], Error::Overlap),
        ];
        for (name, headers, error) in cases {
            assert_eq!(parse(&image(ENTRY, &headers)).err(), Some(error), "{name}");
        }
    }

    #[test]
    fn parse_accepts_eight_segments_and_refuses_nine() {
        let segments = |count: u64| {
            let headers: Vec<Header> = (0..count)
                .map(|index| Header {
                    address: TEXT.address + index * 0x1000,
                    ..TEXT
                })
                .collect();
            Elf::parse(&image(ENTRY, &headers), FILE_SIZE, 0x4000_0000..0x4001_0000)
        };
        assert_eq!(segments(8).unwrap().segments().count(), MAX_SEGMENTS);
        assert_eq!(segments(9).err(), Some(Error::TooManySegments));
    }

    #[test]
    fn entry_must_be_in_an_executable_segment() {
        for entry in [
            TEXT.address + TEXT.memory_size,
            RODATA.address,
            DATA.address,
            0,
        ] {
            assert_eq!(
                parse(&image(entry, &[TEXT, RODATA, DATA])).err(),
                Some(Error::BadEntry(entry as usize))
            );
        }
        let last = TEXT.address + TEXT.memory_size - 1;
        let elf = parse(&image(last, &[TEXT, RODATA, DATA])).unwrap();
        assert_eq!(elf.entry(), last as usize);
    }
}
