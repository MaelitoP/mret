use mretfs::SECTOR_SIZE;
use mretfs::filesystem::Disk;

use crate::lock::SpinLock;
use crate::virtio_block;

/// The VirtIO block device. Every read waits as `virtio_block::read_sector` does, and has the
/// same constraints on its caller.
#[derive(Clone, Copy)]
pub struct BlockDevice;

impl Disk for BlockDevice {
    type Error = virtio_block::Error;

    fn read_sector(&self, sector: u64, buffer: &mut [u8; SECTOR_SIZE]) -> Result<(), Self::Error> {
        virtio_block::read_sector(sector, buffer)
    }
}

pub type Filesystem = mretfs::filesystem::Filesystem<BlockDevice>;
pub type File = mretfs::filesystem::File<BlockDevice>;
pub type Error = mretfs::filesystem::Error<virtio_block::Error>;

/// `None` until `kmain` mounts one. Locked to copy the value out, never across a read.
pub static FILESYSTEM: SpinLock<Option<Filesystem>> = SpinLock::new(None);
