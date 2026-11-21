use core::arch::asm;
use core::mem;
use core::ops::Range;
use core::ptr::{self, NonNull};

use crate::Platform;
use crate::page::{self, PAGE_SIZE};

const LEVELS: usize = 3;
const INDEX_BITS: usize = 9;
const ENTRIES_PER_TABLE: usize = 1 << INDEX_BITS;
const PAGE_SHIFT: usize = PAGE_SIZE.trailing_zeros() as usize;
const PTE_PPN_SHIFT: usize = 10;
// Sv39 virtual addresses are 39 bits, sign-extended: the lower half stops at bit 38.
const LOWER_HALF_END: usize = 1 << 38;
const SATP_MODE_SV39: usize = 8 << 60;
// User pages live under this root entry and kernel mappings never do, so a process shares the
// kernel's tables without ever writing them.
const USER_ROOT_INDEX: usize = 1;
const ROOT_ENTRY_SHIFT: usize = PAGE_SHIFT + INDEX_BITS * (LEVELS - 1);
/// The first user virtual address: the user range is the gigabyte that starts here.
pub const USER_START: usize = USER_ROOT_INDEX << ROOT_ENTRY_SHIFT;
pub const USER_END: usize = (USER_ROOT_INDEX + 1) << ROOT_ENTRY_SHIFT;

const PTE_VALID: usize = 1 << 0;
const PTE_READ: usize = 1 << 1;
const PTE_WRITE: usize = 1 << 2;
const PTE_EXECUTE: usize = 1 << 3;
const PTE_USER: usize = 1 << 4;
const PTE_ACCESSED: usize = 1 << 6;
const PTE_DIRTY: usize = 1 << 7;

unsafe extern "C" {
    static _text_start: [u8; 0];
    static _rodata_start: [u8; 0];
    static _data_start: [u8; 0];
    static _stack_guard_start: [u8; 0];
    static _stack_guard_end: [u8; 0];
}

#[derive(Clone, Copy)]
pub enum Permissions {
    Read,
    ReadWrite,
    ReadExecute,
}

impl Permissions {
    fn bits(self) -> usize {
        match self {
            Self::Read => PTE_READ,
            Self::ReadWrite => PTE_READ | PTE_WRITE,
            Self::ReadExecute => PTE_READ | PTE_EXECUTE,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Privilege {
    Supervisor,
    User,
}

impl Privilege {
    fn bits(self) -> usize {
        match self {
            Self::Supervisor => 0,
            Self::User => PTE_USER,
        }
    }
}

#[derive(Debug)]
pub struct OutOfMemory;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadAddress;

#[derive(Clone, Copy)]
#[repr(transparent)]
struct Entry(usize);

impl Entry {
    // Without Svadu the hart faults on a leaf whose A bit (or D bit, for a store) is clear.
    fn leaf(paddr: usize, permissions: Permissions, privilege: Privilege) -> Self {
        Self(
            paddr >> PAGE_SHIFT << PTE_PPN_SHIFT
                | permissions.bits()
                | privilege.bits()
                | PTE_ACCESSED
                | PTE_DIRTY
                | PTE_VALID,
        )
    }

    fn table(table: NonNull<u8>) -> Self {
        Self(table.expose_provenance().get() >> PAGE_SHIFT << PTE_PPN_SHIFT | PTE_VALID)
    }

    fn is_valid(self) -> bool {
        self.0 & PTE_VALID != 0
    }

    fn is_table(self) -> bool {
        self.0 & (PTE_VALID | PTE_READ | PTE_WRITE | PTE_EXECUTE) == PTE_VALID
    }

    fn paddr(self) -> usize {
        self.0 >> PTE_PPN_SHIFT << PAGE_SHIFT
    }

    fn child(self) -> *mut Entry {
        ptr::with_exposed_provenance_mut(self.paddr())
    }
}

fn index(vaddr: usize, level: usize) -> usize {
    (vaddr >> (PAGE_SHIFT + INDEX_BITS * level)) & (ENTRIES_PER_TABLE - 1)
}

/// A tree of Sv39 page tables. Its tables come from `page::Allocator` and are never freed.
pub struct AddressSpace {
    root: NonNull<Entry>,
}

// SAFETY: once `AddressSpace::kernel` has returned, a space only writes its own root and the
// tables under `USER_ROOT_INDEX`: `map` asserts that for user mappings, and `process` asserts
// that a new root starts with that entry empty, so those tables belong to one space. The
// shared kernel tables are never written again, and their leaves have A and D set, so the
// hart does not write them either.
unsafe impl Send for AddressSpace {}

impl AddressSpace {
    /// Identity-maps the kernel image (text read/execute, rodata read-only, the rest read/write),
    /// the rest of RAM, and the UART, PLIC and test device blocks of `platform`. The guard page
    /// under the kernel stack stays unmapped.
    pub fn kernel(pages: &mut page::Allocator, platform: &Platform) -> Result<Self, OutOfMemory> {
        let root = pages.alloc().ok_or(OutOfMemory)?.cast();
        let mut space = Self { root };
        let text_start = (&raw const _text_start).addr();
        let rodata_start = (&raw const _rodata_start).addr();
        let data_start = (&raw const _data_start).addr();
        let stack_guard_start = (&raw const _stack_guard_start).addr();
        let stack_guard_end = (&raw const _stack_guard_end).addr();
        space.identity_map(pages, text_start..rodata_start, Permissions::ReadExecute)?;
        space.identity_map(pages, rodata_start..data_start, Permissions::Read)?;
        space.identity_map(pages, data_start..stack_guard_start, Permissions::ReadWrite)?;
        space.identity_map(
            pages,
            stack_guard_end..platform.ram.end,
            Permissions::ReadWrite,
        )?;
        let block_device = platform.block_device.as_ref().map(|device| &device.reg);
        for mmio in [&platform.uart, &platform.plic, &platform.test_device]
            .into_iter()
            .chain(block_device)
        {
            space.identity_map(pages, mmio.clone(), Permissions::ReadWrite)?;
        }
        Ok(space)
    }

    /// Builds the address space of a process from `kernel`, the kernel's address space: the root
    /// is new, the tables below it are shared, and no user page is mapped yet.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range.
    pub fn process(kernel: &Self, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        // SAFETY: the kernel's root is a whole page of initialized entries.
        let user_entry = unsafe { kernel.root.add(USER_ROOT_INDEX).read() };
        assert!(
            !user_entry.is_valid(),
            "the kernel's address space maps user pages"
        );
        let root = pages.alloc().ok_or(OutOfMemory)?.cast();
        // SAFETY: both roots are whole pages, and `root` is a new page.
        unsafe { root.copy_from_nonoverlapping(kernel.root, ENTRIES_PER_TABLE) };
        Ok(Self { root })
    }

    fn identity_map(
        &mut self,
        pages: &mut page::Allocator,
        range: Range<usize>,
        permissions: Permissions,
    ) -> Result<(), OutOfMemory> {
        let start = range.start - range.start % PAGE_SIZE;
        for addr in (start..range.end).step_by(PAGE_SIZE) {
            self.map(pages, addr, addr, permissions, Privilege::Supervisor)?;
        }
        Ok(())
    }

    /// Maps a new zeroed page at `vaddr` for U-mode and returns it. S-mode faults on `vaddr`; the
    /// kernel reaches the page through the returned pointer.
    ///
    /// # Panics
    ///
    /// If `vaddr` is not a page boundary, if it is outside the user range (the gigabyte from
    /// `USER_START`), or if it is already mapped.
    pub fn map_user(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        permissions: Permissions,
    ) -> Result<NonNull<u8>, OutOfMemory> {
        let page = pages.alloc().ok_or(OutOfMemory)?;
        let paddr = page.expose_provenance().get();
        self.map(pages, vaddr, paddr, permissions, Privilege::User)?;
        Ok(page)
    }

    /// # Panics
    ///
    /// If either address is not a page boundary, if `vaddr` is outside the lower half of the
    /// Sv39 address space, if `vaddr` is in the user range for a kernel mapping or outside it for
    /// a user one, or if `vaddr` is already mapped.
    fn map(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        paddr: usize,
        permissions: Permissions,
        privilege: Privilege,
    ) -> Result<(), OutOfMemory> {
        assert!(
            vaddr.is_multiple_of(PAGE_SIZE)
                && paddr.is_multiple_of(PAGE_SIZE)
                && vaddr < LOWER_HALF_END,
            "invalid mapping {vaddr:#x} -> {paddr:#x}"
        );
        assert!(
            (index(vaddr, LEVELS - 1) == USER_ROOT_INDEX) == (privilege == Privilege::User),
            "{vaddr:#x} is on the wrong side of the user range"
        );
        let mut table = self.root.as_ptr();
        for level in (1..LEVELS).rev() {
            // SAFETY: `table` is a whole page owned by this address space, the index is below
            // 512, and no reference to the table exists.
            let entry = unsafe { table.add(index(vaddr, level)) };
            // SAFETY: same page, and `alloc` zeroed it, so every entry is initialized.
            let mut next = unsafe { entry.read() };
            if !next.is_valid() {
                next = Entry::table(pages.alloc().ok_or(OutOfMemory)?);
                // SAFETY: same entry as the read above.
                unsafe { entry.write(next) };
            }
            // `map` never writes a leaf above level 0, so a valid entry here points to a table.
            table = next.child();
        }
        // SAFETY: `table` is a level 0 table reached through valid entries.
        let entry = unsafe { table.add(index(vaddr, 0)) };
        // SAFETY: same page, and `alloc` zeroed it, so every entry is initialized.
        assert!(
            !unsafe { entry.read() }.is_valid(),
            "page {vaddr:#x} is already mapped"
        );
        // SAFETY: same entry as the read above.
        unsafe { entry.write(Entry::leaf(paddr, permissions, privilege)) };
        Ok(())
    }

    /// Copies the bytes at user virtual address `source` into `destination`, through the identity
    /// mapping of each page: the kernel never reads a user page through its user address. A
    /// `destination` of length 0 reads nothing and checks nothing.
    ///
    /// # Errors
    ///
    /// `BadAddress` if a byte of the range is not on a readable user page of this space: unmapped,
    /// mapped for the kernel only, or not in the lower half. `destination` may then hold part of
    /// the range.
    pub fn read_user(&self, source: usize, destination: &mut [u8]) -> Result<(), BadAddress> {
        let mut vaddr = source;
        let mut rest = destination;
        while !rest.is_empty() {
            let paddr = self
                .translate_user(vaddr, Permissions::Read)
                .ok_or(BadAddress)?;
            let len = rest.len().min(PAGE_SIZE - vaddr % PAGE_SIZE);
            let (chunk, tail) = mem::take(&mut rest).split_at_mut(len);
            // SAFETY: `paddr..paddr + len` is inside one user page, which `map_user` took from
            // `page::ALLOCATOR`: free RAM, identity-mapped in every address space. No reference to
            // a user page exists, and `chunk` is borrowed exclusively, so the two do not overlap.
            unsafe {
                ptr::copy_nonoverlapping(
                    ptr::with_exposed_provenance(paddr),
                    chunk.as_mut_ptr(),
                    len,
                )
            };
            // Cannot wrap: `translate_user` refuses every address from `LOWER_HALF_END` up.
            vaddr += len;
            rest = tail;
        }
        Ok(())
    }

    /// The physical address `vaddr` maps to, if its page is a user page that allows `permissions`.
    fn translate_user(&self, vaddr: usize, permissions: Permissions) -> Option<usize> {
        // `index` ignores the bits above the lower half, so a non-canonical address would alias
        // one in it.
        if vaddr >= LOWER_HALF_END {
            return None;
        }
        let mut table = self.root.as_ptr();
        for level in (1..LEVELS).rev() {
            // SAFETY: `table` is the root or a table reached through a table entry: a whole page of
            // initialized entries. The index is below 512.
            let entry = unsafe { table.add(index(vaddr, level)).read() };
            if !entry.is_table() {
                return None;
            }
            table = entry.child();
        }
        // SAFETY: `table` is a level 0 table reached through table entries.
        let leaf = unsafe { table.add(index(vaddr, 0)).read() };
        let needed = PTE_VALID | PTE_USER | permissions.bits();
        (leaf.0 & needed == needed).then(|| leaf.paddr() + vaddr % PAGE_SIZE)
    }

    /// Points `satp` at this address space, which turns paging on if it was off.
    ///
    /// # Safety
    ///
    /// Everything the kernel touches (code, data, stack, MMIO, the trap vector) must be mapped
    /// at the address it is used at, with the permissions that use needs. The tables must not be
    /// freed or changed while `satp` refers to them.
    ///
    /// # Panics
    ///
    /// If the hart does not support Sv39: `satp` then ignores the write.
    pub unsafe fn activate(&self) {
        let satp = self.satp();
        let active: usize;
        // SAFETY: the caller guarantees the next instruction and the stack stay mapped.
        unsafe {
            asm!(
                // A satp write does not order earlier page table stores before later translations.
                "sfence.vma",
                "csrw satp, {satp}",
                "sfence.vma",
                "csrr {active}, satp",
                satp = in(reg) satp,
                active = out(reg) active,
                options(nostack),
            );
        }
        assert_eq!(active, satp, "satp did not switch to Sv39");
    }

    /// The value `activate` writes to `satp`.
    pub fn satp(&self) -> usize {
        SATP_MODE_SV39 | self.root.addr().get() >> PAGE_SHIFT
    }
}
