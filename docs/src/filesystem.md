# Filesystem

A block device reads numbered sectors. To run `shell`, the kernel needs to know which sectors hold that file.

mretfs is a table that maps filenames to sectors. The build writes the image, and the kernel mounts it read-only.

## On disk

All integers are little-endian. The superblock, file table, and each file start on a sector boundary.

| Sectors | Contents |
|---|---|
| 0 | Superblock with the magic `mretfs\0\0`, the format version, and the file count |
| 1 and up | File table with eight 64-byte entries per sector |
| After the table | File data, padded with zeroes to the next sector boundary |

Each file occupies a contiguous run of sectors. Its table entry has three fields.

| Bytes | Field |
|---|---|
| 0–47 | Filename, padded with NUL bytes |
| 48–55 | First sector (`u64`) |
| 56–63 | Size in bytes (`u64`) |

The shipped image contains six user programs, `hello.txt`, and `truncated`. The last file contains only the first 4096 bytes of a program and tests that `exec` rejects an incomplete ELF file.

## Shared format

The `mretfs` crate defines the layout. `build.rs` uses it to write the image, and the kernel uses it to read the image.

```rust
pub struct Entry {
    pub name: Name,
    pub first_sector: u64,
    pub file_size: u64,
}
```

The parsers take fixed-size arrays by reference. A superblock takes `&[u8; 512]` and a table entry takes `&[u8; 64]`. Each field is read at a fixed offset, so the parser always has enough bytes for it.

## The reader

The filesystem reads sectors through the `Disk` trait in `mretfs/src/filesystem.rs`.

```rust
pub trait Disk {
    type Error;

    fn read_sector(&self, sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Self::Error>;
}
```

The kernel’s implementation forwards reads to the VirtIO block driver (`src/filesystem.rs`).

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

The host tests use an in-memory disk, which makes it easy to test malformed images.

| Operation | What it does |
|---|---|
| `mount` | Reads sector 0, checks the magic and version, and verifies that the table fits on disk |
| `files` | Walks the table in order, reading sectors as it needs them |
| `find` | Returns the first file with the requested name |
| `read_exact_at` | Fills the caller’s buffer starting at a byte offset within the file |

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

## Validating the image

Before constructing a `File`, the reader checks that its sector range fits on disk and that the calculation doesn’t overflow. Reads also have to fit within the file’s byte length, even when its last sector contains padding.

| Error | Cause |
|---|---|
| `BadMagic` | Sector 0 has the wrong magic |
| `UnsupportedVersion` | The format version isn’t 1 |
| `TableOutsideDisk` | The file table extends past the end of the disk |
| `FileOutsideDisk` | An entry’s sector range falls outside the disk |
| `NotFound` | The lookup name is invalid or has no matching entry |
| `ReadPastEnd` | The requested byte range extends past the end of the file |
| `Io` | The disk returned an error |

The reader allows overlapping ranges, including files that overlap the table. It also allows duplicate names. In that case, `find` returns the first match.

## Loading a program

A kernel heap allocation can be at most one page, and a program can be larger than that. `read_exact_at` lets the ELF loader read just the bytes it needs. It reads the headers first, then reads each segment into the pages it maps for the process.

Loading `second` takes five sector reads. One reads the file table, two read the ELF headers, and each of the two segments takes one more.

## Trade-offs

- **Custom format.** I considered tar. A lookup would walk headers spread across the image, and the reader would need to parse octal fields and handle header checksums. mretfs puts binary entries together at a fixed location. Listing or extracting files on the host takes a tool that understands the format.
- **Linear lookup.** Every call to `find` starts at the beginning of the table and reads it from disk. With eight files, the whole table fits in one sector.
- **Fixed layout.** The build can lay out each file in one contiguous run because the image is read-only. There’s no need to track free space, and the format has no directories, permissions, or timestamps.
- **`exec` only.** User processes can run programs from the image. There are no file descriptors or `open` and `read` system calls.

## References

- *Operating Systems: Three Easy Pieces* builds a simple filesystem from a superblock, inodes, and data blocks. [File System Implementation](https://pages.cs.wisc.edu/~remzi/OSTEP/file-implementation.pdf)
- Chapter 8 of the xv6 book covers the buffer cache, log, inodes, and directories in a writable filesystem. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf)
- Stephen Marz’s course reads a Minix 3 filesystem. [The Adventures of OS, chapter 10](https://osblog.stephenmarz.com/ch10.html)
- GNU documents tar’s on-disk layout. [Basic Tar Format](https://www.gnu.org/software/tar/manual/html_node/Standard.html)
