use core::fmt;

use mretfs::{
    ENTRIES_PER_SECTOR, ENTRY_SIZE, Entry, Name, SUPERBLOCK_SECTOR, Superblock, TABLE_START_SECTOR,
};

use crate::lock::InterruptLock;
use crate::virtio_block::{self, SECTOR_SIZE};

/// `None` until `kmain` mounts one. Locked to copy the value out, never across a read.
pub static FILESYSTEM: InterruptLock<Option<Filesystem>> = InterruptLock::new(None);

#[derive(Debug)]
pub enum Error {
    Format(mretfs::Error),
    TableOutsideDisk,
    FileOutsideDisk,
    NotFound,
    ReadPastEnd,
    Io(virtio_block::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format(error) => write!(f, "{error}"),
            Self::TableOutsideDisk => f.write_str("the file table is outside the disk"),
            Self::FileOutsideDisk => f.write_str("a file is outside the disk"),
            Self::NotFound => f.write_str("file not found"),
            Self::ReadPastEnd => f.write_str("read past the end of the file"),
            Self::Io(error) => write!(f, "disk error: {error}"),
        }
    }
}

impl From<mretfs::Error> for Error {
    fn from(error: mretfs::Error) -> Self {
        Self::Format(error)
    }
}

impl From<virtio_block::Error> for Error {
    fn from(error: virtio_block::Error) -> Self {
        Self::Io(error)
    }
}

/// Nothing is cached: every lookup reads the file table again.
///
/// Every method that reads the disk waits as `virtio_block::read_sector` does, and has the same
/// constraints on its caller.
#[derive(Clone, Copy)]
pub struct Filesystem {
    sector_count: u64,
    file_count: u32,
}

impl Filesystem {
    /// `sector_count` is the size of the block device, which `virtio_block::init` returns.
    ///
    /// # Errors
    ///
    /// If the first sector cannot be read or is not the superblock of a version this kernel
    /// reads, or if the file table it announces does not fit in the disk.
    pub fn mount(sector_count: u64) -> Result<Self, Error> {
        let mut sector = [0; SECTOR_SIZE];
        virtio_block::read_sector(SUPERBLOCK_SECTOR, &mut sector)?;
        let superblock = Superblock::parse(&sector)?;
        if superblock.data_start_sector() > sector_count {
            return Err(Error::TableOutsideDisk);
        }
        Ok(Self {
            sector_count,
            file_count: superblock.entry_count,
        })
    }

    pub fn file_count(&self) -> u32 {
        self.file_count
    }

    /// The files in the table's order.
    pub fn files(&self) -> Files {
        Files {
            filesystem: *self,
            next_index: 0,
            sector: [0; SECTOR_SIZE],
        }
    }

    /// The first file of the table named `name`.
    ///
    /// # Errors
    ///
    /// `NotFound` if the table holds no such name, or if `name` is one the table cannot hold, and
    /// any error met while reading the table up to that file.
    pub fn find(&self, name: &[u8]) -> Result<File, Error> {
        // A blank entry reads as an empty name.
        if Name::new(name).is_none() {
            return Err(Error::NotFound);
        }
        let mut files = self.files();
        while let Some((entry_name, file)) = files.next_file()? {
            if entry_name.as_bytes() == name {
                return Ok(file);
            }
        }
        Err(Error::NotFound)
    }
}

pub struct Files {
    filesystem: Filesystem,
    next_index: u32,
    sector: [u8; SECTOR_SIZE],
}

impl Files {
    pub fn next_file(&mut self) -> Result<Option<(Name, File)>, Error> {
        if self.next_index >= self.filesystem.file_count {
            return Ok(None);
        }
        let index = self.next_index as usize;
        let slot = index % ENTRIES_PER_SECTOR;
        if slot == 0 {
            let table_sector = (index / ENTRIES_PER_SECTOR) as u64;
            virtio_block::read_sector(TABLE_START_SECTOR + table_sector, &mut self.sector)?;
        }
        self.next_index += 1;
        let (entries, _) = self.sector.as_chunks::<ENTRY_SIZE>();
        let entry = Entry::parse(&entries[slot]);
        let file = File::new(&entry, self.filesystem.sector_count)?;
        Ok(Some((entry.name, file)))
    }
}

/// A file whose sectors are all inside the disk.
#[derive(Clone, Copy)]
pub struct File {
    first_sector: u64,
    size: u64,
}

impl File {
    fn new(entry: &Entry, sector_count: u64) -> Result<Self, Error> {
        if entry.end_sector().is_none_or(|end| end > sector_count) {
            return Err(Error::FileOutsideDisk);
        }
        Ok(Self {
            first_sector: entry.first_sector,
            size: entry.file_size,
        })
    }

    /// In bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Fills `buffer` with the file's bytes from `offset`, which need not be on a sector
    /// boundary.
    ///
    /// # Errors
    ///
    /// `ReadPastEnd`, with `buffer` untouched, if the range does not end inside the file. On a
    /// disk error, the start of `buffer` may already hold bytes of the file.
    pub fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> Result<(), Error> {
        let end = offset.checked_add(buffer.len() as u64);
        if end.is_none_or(|end| end > self.size) {
            return Err(Error::ReadPastEnd);
        }
        let mut sector = [0; SECTOR_SIZE];
        let mut position = offset;
        let mut remaining = buffer;
        while !remaining.is_empty() {
            virtio_block::read_sector(
                self.first_sector + position / SECTOR_SIZE as u64,
                &mut sector,
            )?;
            let start = (position % SECTOR_SIZE as u64) as usize;
            let (chunk, rest) = remaining.split_at_mut(remaining.len().min(SECTOR_SIZE - start));
            chunk.copy_from_slice(&sector[start..start + chunk.len()]);
            position += chunk.len() as u64;
            remaining = rest;
        }
        Ok(())
    }
}
