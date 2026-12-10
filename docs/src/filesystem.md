# Filesystem

A block device gives the kernel numbered sectors. To run a program called `shell`, the kernel needs a way to turn that name into the sectors that hold it.

mret has its own format for that, mretfs. It’s a flat table of named files, written once by the build and read-only afterwards.

## On disk

Every integer is little-endian. The superblock, the table, and each file’s data start on a sector boundary.

| Sectors | Contents |
|---|---|
| 0 | Superblock: the magic `mretfs\0\0`, a version, the number of files |
| 1 and up | File table: 8 entries of 64 bytes per sector |
| After the table | Each file’s data, padded with zeroes to the next sector |

An entry is 64 bytes.

| Bytes | Field |
|---|---|
| 0–47 | Name, padded with NUL bytes |
| 48–55 | First sector (`u64`) |
| 56–63 | Size in bytes (`u64`) |

That’s the whole format. A file is a contiguous run of sectors. There are no directories, permissions, or timestamps, and nothing tracks free space, since nothing is ever added.

The build puts eight files in the image: the six user programs, `hello.txt`, and `truncated`, which is the first 4096 bytes of a program and must be refused by `exec`.

## One definition, two users

The layout lives in the `mretfs` crate. The kernel depends on it to read, and `build.rs` depends on it to write, so the two can’t disagree.

```rust
pub struct Entry {
    pub name: Name,
    pub first_sector: u64,
    pub file_size: u64,
}
```

The parsing functions take arrays of the exact size, `&[u8; 512]` for a superblock and `&[u8; 64]` for an entry. A short input can’t be expressed, and every field is read at a constant offset. Nothing on the disk can make the parser panic.

## The reader

The reader doesn’t know about VirtIO. It reads from anything that implements one trait (`mretfs/src/filesystem.rs`):

```rust
pub trait Disk {
    type Error;

    fn read_sector(&self, sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Self::Error>;
}
```

In the kernel, the disk is a type with no fields whose `read_sector` calls the block driver (`src/filesystem.rs`):

```rust
#[derive(Clone, Copy)]
pub struct BlockDevice;

impl Disk for BlockDevice {
    type Error = virtio_block::Error;

    fn read_sector(&self, sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Self::Error> {
        virtio_block::read_sector(sector, buffer)
    }
}
```

In the tests, the disk is an array in memory. The reader’s tests run on the host and feed it images no build would write.

| Operation | What it does |
|---|---|
| `mount` | Reads sector 0, checks the magic and version, checks that the table fits in the disk |
| `files` | Walks the table in order, reading a table sector each time it reaches one |
| `find` | Returns the first file with a given name |
| `read_exact_at` | Fills a buffer from any offset of a file |

```rust
pub fn find(&self, name: &[u8]) -> Result<File<D>, Error<D::Error>> {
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
```

## Untrusted contents

The reader treats the disk as hostile. A bad image produces an error, never a panic and never a read outside the disk.

| Error | Cause |
|---|---|
| `BadMagic` | Sector 0 doesn’t start with the magic |
| `UnsupportedVersion` | The version isn’t 1 |
| `TableOutsideDisk` | The file table doesn’t fit in the disk |
| `FileOutsideDisk` | An entry’s sectors don’t fit in the disk |
| `NotFound` | No entry has the name |
| `ReadPastEnd` | A read doesn’t end inside the file |
| `Io` | The disk returned an error |

A `File` value only exists once its first sector plus its length has been checked, without overflow, to be inside the disk. Every sector it reads later is one the driver will accept.

The checks stop there. A file may overlap the table or another file, and two entries may share a name. Those make for a strange disk, but not an unsafe kernel.

## Reading at an offset

`read_exact_at` reads into the caller’s buffer from any offset. That shape follows from the kernel’s memory limits. The heap serves at most one page, and a program is larger than that, so no buffer can hold a whole file.

The loader doesn’t need one. It reads the ELF headers from the start of the file, then reads each page of each segment straight into the page it just mapped.

Loading the `second` program takes five sector reads: one for the file table, two for the ELF headers, and one per segment.

## Trade-offs

- **A custom format.** I considered tar. Its headers store numbers as octal text with a checksum each, and finding a file means walking every header across the disk. mretfs has a table at a known place and binary integers. The cost is that no host tool can list or extract the image.
- **Linear lookup.** `find` compares names one by one and reads the table from the device every time. With 8 files that’s one sector. Real filesystems index directories with hashes or trees.
- **Contiguous files.** A file can’t grow or be stored in pieces. That only works because the image is written once. Filesystems that allow writes track blocks through extents or block pointers.
- **No file descriptors.** A process can’t open or read a file. The only thing a process can do with a file is `exec` it.

## References

- *Operating Systems: Three Easy Pieces* builds a simple filesystem from a superblock, inodes, and data blocks. [File System Implementation](https://pages.cs.wisc.edu/~remzi/OSTEP/file-implementation.pdf)
- The xv6 book’s filesystem chapter covers the layers a writable filesystem adds: a buffer cache, a log, inodes, and directories. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf), chapter 8
- Stephen Marz reads the Minix 3 filesystem in his course. [The Adventures of OS, chapter 10](https://osblog.stephenmarz.com/ch10.html)
- The tar format I decided against is documented by GNU. [Basic Tar Format](https://www.gnu.org/software/tar/manual/html_node/Standard.html)
