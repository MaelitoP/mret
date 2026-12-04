//! The on-disk layout of the mret filesystem, shared by the kernel, which reads it, and the build
//! script, which writes it. Every integer is little-endian.

#![cfg_attr(not(test), no_std)]

pub mod filesystem;

use core::fmt;

pub const SECTOR_SIZE: usize = 512;
pub const ENTRY_SIZE: usize = 64;
pub const NAME_SIZE: usize = 48;
pub const ENTRIES_PER_SECTOR: usize = SECTOR_SIZE / ENTRY_SIZE;
pub const SUPERBLOCK_SECTOR: u64 = 0;
pub const TABLE_START_SECTOR: u64 = 1;

const MAGIC: [u8; 8] = *b"mretfs\0\0";
const VERSION: u32 = 1;

const SUPERBLOCK_MAGIC: usize = 0;
const SUPERBLOCK_VERSION: usize = SUPERBLOCK_MAGIC + MAGIC.len();
const SUPERBLOCK_ENTRY_COUNT: usize = SUPERBLOCK_VERSION + size_of::<u32>();

const ENTRY_NAME: usize = 0;
const ENTRY_FIRST_SECTOR: usize = ENTRY_NAME + NAME_SIZE;
const ENTRY_FILE_SIZE: usize = ENTRY_FIRST_SECTOR + size_of::<u64>();

const _: () = assert!(
    SUPERBLOCK_ENTRY_COUNT + size_of::<u32>() <= SECTOR_SIZE
        && ENTRY_FILE_SIZE + size_of::<u64>() == ENTRY_SIZE
        && SECTOR_SIZE.is_multiple_of(ENTRY_SIZE)
);

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    BadMagic,
    UnsupportedVersion(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("bad magic"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported version {version}"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Superblock {
    pub entry_count: u32,
}

impl Superblock {
    pub fn parse(sector: &[u8; SECTOR_SIZE]) -> Result<Self, Error> {
        if !sector.starts_with(&MAGIC) {
            return Err(Error::BadMagic);
        }
        let version = u32::from_le_bytes(read_at(sector, SUPERBLOCK_VERSION));
        if version != VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        Ok(Self {
            entry_count: u32::from_le_bytes(read_at(sector, SUPERBLOCK_ENTRY_COUNT)),
        })
    }

    pub fn encode(&self) -> [u8; SECTOR_SIZE] {
        let mut sector = [0; SECTOR_SIZE];
        write_at(&mut sector, SUPERBLOCK_MAGIC, MAGIC);
        write_at(&mut sector, SUPERBLOCK_VERSION, VERSION.to_le_bytes());
        write_at(
            &mut sector,
            SUPERBLOCK_ENTRY_COUNT,
            self.entry_count.to_le_bytes(),
        );
        sector
    }

    /// The first sector after the file table.
    pub fn data_start_sector(&self) -> u64 {
        TABLE_START_SECTOR + u64::from(self.entry_count).div_ceil(ENTRIES_PER_SECTOR as u64)
    }
}

/// Nothing here says that the file is inside the disk: the reader checks `end_sector`.
#[derive(Debug, Clone, Copy)]
pub struct Entry {
    pub name: Name,
    pub first_sector: u64,
    pub file_size: u64,
}

impl Entry {
    pub fn parse(entry: &[u8; ENTRY_SIZE]) -> Self {
        Self {
            name: Name(read_at(entry, ENTRY_NAME)),
            first_sector: u64::from_le_bytes(read_at(entry, ENTRY_FIRST_SECTOR)),
            file_size: u64::from_le_bytes(read_at(entry, ENTRY_FILE_SIZE)),
        }
    }

    pub fn encode(&self) -> [u8; ENTRY_SIZE] {
        let mut entry = [0; ENTRY_SIZE];
        write_at(&mut entry, ENTRY_NAME, self.name.0);
        write_at(
            &mut entry,
            ENTRY_FIRST_SECTOR,
            self.first_sector.to_le_bytes(),
        );
        write_at(&mut entry, ENTRY_FILE_SIZE, self.file_size.to_le_bytes());
        entry
    }

    /// The sector after the file's last one, or `None` if it is past what a `u64` holds.
    pub fn end_sector(&self) -> Option<u64> {
        self.first_sector
            .checked_add(self.file_size.div_ceil(SECTOR_SIZE as u64))
    }
}

/// A file's name as the table stores it: the bytes before the first NUL of a 48-byte field. They
/// need not be UTF-8, and a name read from a disk may be empty.
#[derive(Debug, Clone, Copy)]
pub struct Name([u8; NAME_SIZE]);

impl Name {
    /// `None` for a name that is empty, longer than `NAME_SIZE` or that holds a NUL.
    pub fn new(name: &[u8]) -> Option<Self> {
        if name.is_empty() || name.contains(&0) {
            return None;
        }
        let mut field = [0; NAME_SIZE];
        field.get_mut(..name.len())?.copy_from_slice(name);
        Some(Self(field))
    }

    pub fn as_bytes(&self) -> &[u8] {
        let length = self
            .0
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(NAME_SIZE);
        &self.0[..length]
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_bytes().escape_ascii())
    }
}

// Only called with the constant offsets above on fixed-size arrays: indexing cannot fail whatever
// the disk holds.

fn read_at<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    let mut field = [0; N];
    field.copy_from_slice(&bytes[offset..offset + N]);
    field
}

fn write_at<const N: usize>(bytes: &mut [u8], offset: usize, field: [u8; N]) {
    bytes[offset..offset + N].copy_from_slice(&field);
}
