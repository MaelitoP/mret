//! The reader of the filesystem. What the disk holds is not trusted.

use core::fmt;

use crate::{
    ENTRIES_PER_SECTOR, ENTRY_SIZE, Entry, Name, SECTOR_SIZE, SUPERBLOCK_SECTOR, Superblock,
    TABLE_START_SECTOR,
};

pub trait Disk {
    type Error;

    /// Fills `buffer` with sector `sector`.
    ///
    /// # Errors
    ///
    /// If the disk has no such sector, or cannot read it.
    fn read_sector(&self, sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Format(crate::Error),
    TableOutsideDisk,
    FileOutsideDisk,
    NotFound,
    ReadPastEnd,
    Io(E),
}

impl<E: fmt::Display> fmt::Display for Error<E> {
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

impl<E> From<crate::Error> for Error<E> {
    fn from(error: crate::Error) -> Self {
        Self::Format(error)
    }
}

/// Nothing is cached: every lookup reads the file table again.
///
/// Every method that reads the disk waits as `Disk::read_sector` does, and has the same
/// constraints on its caller.
#[derive(Clone, Copy)]
pub struct Filesystem<D> {
    disk: D,
    sector_count: u64,
    file_count: u32,
}

impl<D: Disk + Copy> Filesystem<D> {
    /// `sector_count` is the size of `disk`.
    ///
    /// # Errors
    ///
    /// If the first sector cannot be read or is not the superblock of a version this crate
    /// reads, or if the file table it announces does not fit in the disk.
    pub fn mount(disk: D, sector_count: u64) -> Result<Self, Error<D::Error>> {
        let mut sector = [0; SECTOR_SIZE];
        disk.read_sector(SUPERBLOCK_SECTOR, &mut sector)
            .map_err(Error::Io)?;
        let superblock = Superblock::parse(&sector)?;
        if superblock.data_start_sector() > sector_count {
            return Err(Error::TableOutsideDisk);
        }
        Ok(Self {
            disk,
            sector_count,
            file_count: superblock.entry_count,
        })
    }

    pub fn file_count(&self) -> u32 {
        self.file_count
    }

    /// The files in the table's order.
    pub fn files(&self) -> Files<D> {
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
    pub fn find(&self, name: &[u8]) -> Result<File<D>, Error<D::Error>> {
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

pub type NamedFile<D> = (Name, File<D>);

pub struct Files<D> {
    filesystem: Filesystem<D>,
    next_index: u32,
    sector: [u8; SECTOR_SIZE],
}

impl<D: Disk + Copy> Files<D> {
    pub fn next_file(&mut self) -> Result<Option<NamedFile<D>>, Error<D::Error>> {
        if self.next_index >= self.filesystem.file_count {
            return Ok(None);
        }
        let index = self.next_index as usize;
        let slot = index % ENTRIES_PER_SECTOR;
        if slot == 0 {
            let table_sector = (index / ENTRIES_PER_SECTOR) as u64;
            self.filesystem
                .disk
                .read_sector(TABLE_START_SECTOR + table_sector, &mut self.sector)
                .map_err(Error::Io)?;
        }
        self.next_index += 1;
        let (entries, _) = self.sector.as_chunks::<ENTRY_SIZE>();
        let entry = Entry::parse(&entries[slot]);
        let file = File::new(self.filesystem.disk, &entry, self.filesystem.sector_count)?;
        Ok(Some((entry.name, file)))
    }
}

/// A file whose sectors are all inside the disk.
#[derive(Clone, Copy)]
pub struct File<D> {
    disk: D,
    first_sector: u64,
    size: u64,
}

impl<D: Disk> File<D> {
    fn new(disk: D, entry: &Entry, sector_count: u64) -> Result<Self, Error<D::Error>> {
        if entry.end_sector().is_none_or(|end| end > sector_count) {
            return Err(Error::FileOutsideDisk);
        }
        Ok(Self {
            disk,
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
    pub fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> Result<(), Error<D::Error>> {
        let end = offset.checked_add(buffer.len() as u64);
        if end.is_none_or(|end| end > self.size) {
            return Err(Error::ReadPastEnd);
        }
        let mut sector = [0; SECTOR_SIZE];
        let mut position = offset;
        let mut remaining = buffer;
        while !remaining.is_empty() {
            self.disk
                .read_sector(
                    self.first_sector + position / SECTOR_SIZE as u64,
                    &mut sector,
                )
                .map_err(Error::Io)?;
            let start = (position % SECTOR_SIZE as u64) as usize;
            let (chunk, rest) = remaining.split_at_mut(remaining.len().min(SECTOR_SIZE - start));
            chunk.copy_from_slice(&sector[start..start + chunk.len()]);
            position += chunk.len() as u64;
            remaining = rest;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NAME_SIZE;

    const SECTOR_COUNT: u64 = 16;

    #[derive(Debug, PartialEq, Eq)]
    struct Unreadable(u64);

    struct Image {
        sectors: Vec<[u8; SECTOR_SIZE]>,
        unreadable: Option<u64>,
    }

    impl Disk for &Image {
        type Error = Unreadable;

        fn read_sector(
            &self,
            sector: u64,
            buffer: &mut [u8; SECTOR_SIZE],
        ) -> Result<(), Unreadable> {
            match self.sectors.get(sector as usize) {
                Some(content) if self.unreadable != Some(sector) => {
                    *buffer = *content;
                    Ok(())
                }
                _ => Err(Unreadable(sector)),
            }
        }
    }

    /// The byte at `position` of the disk, in the sectors after the file table.
    fn data_byte(position: u64) -> u8 {
        (position % 251) as u8
    }

    /// A disk of `SECTOR_COUNT` sectors whose table holds `entries`, as they are.
    fn image(entries: &[Entry]) -> Image {
        let superblock = Superblock {
            entry_count: entries.len() as u32,
        };
        let mut sectors = vec![superblock.encode()];
        for table_sector in entries.chunks(ENTRIES_PER_SECTOR) {
            let mut sector = [0; SECTOR_SIZE];
            for (slot, entry) in sector.chunks_exact_mut(ENTRY_SIZE).zip(table_sector) {
                slot.copy_from_slice(&entry.encode());
            }
            sectors.push(sector);
        }
        for sector in sectors.len() as u64..SECTOR_COUNT {
            let start = sector * SECTOR_SIZE as u64;
            sectors.push(core::array::from_fn(|index| {
                data_byte(start + index as u64)
            }));
        }
        Image {
            sectors,
            unreadable: None,
        }
    }

    fn entry(name: &str, first_sector: u64, file_size: u64) -> Entry {
        Entry {
            name: Name::new(name.as_bytes()).expect("a name the table holds"),
            first_sector,
            file_size,
        }
    }

    fn numbered(count: usize) -> Vec<Entry> {
        (0..count)
            .map(|index| entry(&format!("file{index}"), 4, index as u64))
            .collect()
    }

    fn mount(image: &Image) -> Filesystem<&Image> {
        Filesystem::mount(image, SECTOR_COUNT).expect("a filesystem")
    }

    fn size_of_file(image: &Image, name: &[u8]) -> Result<u64, Error<Unreadable>> {
        mount(image).find(name).map(|file| file.size())
    }

    #[test]
    fn mount_refuses_a_bad_superblock_and_a_table_outside_the_disk() {
        let mut other_version = image(&[]);
        other_version.sectors[0][8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            Filesystem::mount(&other_version, SECTOR_COUNT).err(),
            Some(Error::Format(crate::Error::UnsupportedVersion(2)))
        );

        let mut no_filesystem = image(&[]);
        no_filesystem.sectors[0][0] = b'M';
        assert_eq!(
            Filesystem::mount(&no_filesystem, SECTOR_COUNT).err(),
            Some(Error::Format(crate::Error::BadMagic))
        );

        let two_table_sectors = image(&numbered(ENTRIES_PER_SECTOR + 1));
        assert_eq!(
            Filesystem::mount(&two_table_sectors, 2).err(),
            Some(Error::TableOutsideDisk)
        );
        assert_eq!(
            Filesystem::mount(&two_table_sectors, 3)
                .map(|filesystem| filesystem.file_count())
                .ok(),
            Some(9)
        );

        let mut unreadable = image(&[]);
        unreadable.unreadable = Some(SUPERBLOCK_SECTOR);
        assert_eq!(
            Filesystem::mount(&unreadable, SECTOR_COUNT).err(),
            Some(Error::Io(Unreadable(SUPERBLOCK_SECTOR)))
        );
    }

    #[test]
    fn files_walks_a_table_longer_than_a_sector() {
        let count = ENTRIES_PER_SECTOR + 1;
        let mut image = image(&numbered(count));
        let filesystem = mount(&image);
        assert_eq!(filesystem.file_count() as usize, count);
        let mut files = filesystem.files();
        let mut sizes = Vec::new();
        while let Some((name, file)) = files.next_file().unwrap() {
            assert_eq!(name.as_bytes(), format!("file{}", sizes.len()).as_bytes());
            sizes.push(file.size());
        }
        assert_eq!(sizes, (0..count as u64).collect::<Vec<_>>());
        assert_eq!(size_of_file(&image, b"file8"), Ok(8));
        assert_eq!(size_of_file(&image, b"file9"), Err(Error::NotFound));

        image.unreadable = Some(TABLE_START_SECTOR + 1);
        assert_eq!(size_of_file(&image, b"file7"), Ok(7));
        assert_eq!(
            size_of_file(&image, b"file8"),
            Err(Error::Io(Unreadable(TABLE_START_SECTOR + 1)))
        );
    }

    #[test]
    fn a_file_outside_the_disk_is_refused_and_hides_the_files_after_it() {
        let sector = SECTOR_SIZE as u64;
        let cases = [
            (SECTOR_COUNT - 1, sector, None),
            (SECTOR_COUNT - 1, sector + 1, Some(Error::FileOutsideDisk)),
            (SECTOR_COUNT, 0, None),
            (SECTOR_COUNT + 1, 0, Some(Error::FileOutsideDisk)),
            (u64::MAX, sector, Some(Error::FileOutsideDisk)),
        ];
        for (first_sector, size, error) in cases {
            let image = image(&[
                entry("before", 2, 1),
                entry("file", first_sector, size),
                entry("after", 2, 1),
            ]);
            assert_eq!(size_of_file(&image, b"before"), Ok(1));
            assert_eq!(size_of_file(&image, b"file").err(), error);
            assert_eq!(size_of_file(&image, b"after").err(), error);
        }
    }

    #[test]
    fn find_does_not_read_the_table_for_a_name_it_cannot_hold() {
        let mut image = image(&[entry("file", 2, 1)]);
        image.unreadable = Some(TABLE_START_SECTOR);
        for name in [&b""[..], &[b'a'; NAME_SIZE + 1], b"a\0b"] {
            assert_eq!(size_of_file(&image, name), Err(Error::NotFound));
        }
        assert_eq!(
            size_of_file(&image, &[b'a'; NAME_SIZE]),
            Err(Error::Io(Unreadable(TABLE_START_SECTOR)))
        );
    }

    #[test]
    fn read_exact_at_reads_any_range_of_the_file_and_nothing_past_its_end() {
        const FIRST_SECTOR: u64 = 3;
        const SIZE: u64 = 1300;
        let mut image = image(&[entry("file", FIRST_SECTOR, SIZE)]);
        let read = |image: &Image, offset: u64, length: usize| {
            let mut buffer = vec![0xff; length];
            mount(image)
                .find(b"file")
                .unwrap()
                .read_exact_at(&mut buffer, offset)
                .map(|()| buffer)
        };
        let content = |offset: u64, length: u64| -> Vec<u8> {
            let start = FIRST_SECTOR * SECTOR_SIZE as u64 + offset;
            (start..start + length).map(data_byte).collect()
        };
        for (offset, length) in [(0, SIZE), (500, 600), (511, 2), (SIZE - 1, 1), (SIZE, 0)] {
            assert_eq!(
                read(&image, offset, length as usize),
                Ok(content(offset, length)),
                "{length} bytes at {offset}"
            );
        }
        for (offset, length) in [(SIZE, 1), (SIZE - 1, 2), (0, SIZE + 1), (u64::MAX, 1)] {
            assert_eq!(
                read(&image, offset, length as usize),
                Err(Error::ReadPastEnd),
                "{length} bytes at {offset}"
            );
        }

        image.unreadable = Some(FIRST_SECTOR + 1);
        assert_eq!(read(&image, 0, 512), Ok(content(0, 512)));
        assert_eq!(
            read(&image, 500, 600),
            Err(Error::Io(Unreadable(FIRST_SECTOR + 1)))
        );
    }
}
