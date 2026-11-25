use core::arch::asm;
use core::fmt;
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
/// How many regions an address space records.
pub const MAX_REGIONS: usize = 9;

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

    fn allows(self, access: Access) -> bool {
        self.bits() & access.bits() == access.bits()
    }
}

/// What a process does to a byte of its memory.
#[derive(Clone, Copy)]
pub enum Access {
    Read,
    Write,
    Execute,
}

impl Access {
    // An entry cannot say write-only.
    fn bits(self) -> usize {
        match self {
            Self::Read => PTE_READ,
            Self::Write => PTE_READ | PTE_WRITE,
            Self::Execute => PTE_EXECUTE,
        }
    }
}

/// A range of user addresses a process may touch, whether or not its pages are allocated yet.
struct Region {
    range: Range<usize>,
    permissions: Permissions,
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

/// Why the kernel could not make an access to user memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    /// The address is in no region of the process, or its region does not allow the access.
    BadAddress,
    /// The page is the process's, and no page is left to allocate it.
    OutOfMemory,
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadAddress => "bad address",
            Self::OutOfMemory => "out of memory",
        })
    }
}

impl From<OutOfMemory> for AccessError {
    fn from(_: OutOfMemory) -> Self {
        Self::OutOfMemory
    }
}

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

    fn child(self) -> NonNull<Entry> {
        self.page().cast()
    }

    fn page(self) -> NonNull<u8> {
        NonNull::new(ptr::with_exposed_provenance_mut(self.paddr()))
            .expect("no entry points at address 0")
    }
}

fn index(vaddr: usize, level: usize) -> usize {
    (vaddr >> (PAGE_SHIFT + INDEX_BITS * level)) & (ENTRIES_PER_TABLE - 1)
}

/// The kernel's address space: the identity mapping whose tables every process shares. Its
/// tables are never freed.
pub struct KernelSpace(AddressSpace);

impl KernelSpace {
    /// Identity-maps the kernel image (text read/execute, rodata read-only, the rest read/write),
    /// the rest of RAM, and the UART, PLIC and test device blocks of `platform`. The guard page
    /// under the kernel stack stays unmapped.
    pub fn new(pages: &mut page::Allocator, platform: &Platform) -> Result<Self, OutOfMemory> {
        let root = pages.alloc().ok_or(OutOfMemory)?.cast();
        let mut space = AddressSpace::with_root(root);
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
        Ok(Self(space))
    }

    /// Points `satp` at this address space, which turns paging on if it was off.
    ///
    /// # Safety
    ///
    /// As for `AddressSpace::activate`.
    ///
    /// # Panics
    ///
    /// As for `AddressSpace::activate`.
    pub unsafe fn activate(&self) {
        // SAFETY: the caller guarantees it.
        unsafe { self.0.activate() };
    }
}

/// A tree of Sv39 page tables that owns its root: a process's address space, or, inside
/// `KernelSpace`, the kernel's. `add_region`, `resolve_fault`, `map_user`, `read_user`,
/// `write_user`, `prepare_write_user` and `free` are for a process's space: `KernelSpace` hides them. It has no `Drop`: a space dropped without `free` leaks its pages.
pub struct AddressSpace {
    root: NonNull<Entry>,
    regions: [Option<Region>; MAX_REGIONS],
    // The pages this space took from the allocator: its root, its tables and its user pages.
    page_count: usize,
}

// SAFETY: once `KernelSpace::new` has returned, a space only writes its own root and the
// tables under `USER_ROOT_INDEX`: `map` asserts that for user mappings, and `empty_sibling`
// starts every new root with that entry empty, so those tables belong to one space. The shared
// kernel tables are never written again, and their leaves have A and D set, so the hart does
// not write them either. `free` only checks the `satp` of the hart it runs on: a
// second hart needs a record of where a space is active, or a shootdown, first.
unsafe impl Send for AddressSpace {}

impl AddressSpace {
    fn with_root(root: NonNull<Entry>) -> Self {
        Self {
            root,
            regions: [const { None }; MAX_REGIONS],
            page_count: 1,
        }
    }

    /// Builds the address space of a process from `kernel`, the kernel's address space: the root
    /// is new, the tables below it are shared, and no user page is mapped yet.
    ///
    /// # Panics
    ///
    /// If `kernel` maps anything in the user range.
    pub fn process(kernel: &KernelSpace, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let kernel_root = kernel.0.root;
        // SAFETY: the kernel's root is a whole page of initialized entries.
        let user_entry = unsafe { kernel_root.add(USER_ROOT_INDEX).read() };
        assert!(
            !user_entry.is_valid(),
            "the kernel's address space maps user pages"
        );
        kernel.0.empty_sibling(pages)
    }

    /// Builds an address space with the kernel mappings of this one, no user page and no region:
    /// a new root that shares every table of this one outside the user range.
    pub fn empty_sibling(&self, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let root: NonNull<Entry> = pages.alloc().ok_or(OutOfMemory)?.cast();
        // SAFETY: both roots are whole pages, and `root` is a new page.
        unsafe {
            root.copy_from_nonoverlapping(self.root, ENTRIES_PER_TABLE);
            root.add(USER_ROOT_INDEX).write(Entry(0));
        }
        Ok(Self::with_root(root))
    }

    /// How many pages this space took from the allocator and `free` returns.
    pub fn page_count(&self) -> usize {
        self.page_count
    }

    /// Records that the process may touch `range` with `permissions`. A page of the range that
    /// is not mapped is allocated, zeroed, when the process first touches it (`resolve_fault`).
    ///
    /// `range` must be whole pages of the user range, overlapping no other region.
    ///
    /// # Panics
    ///
    /// If the space already has `MAX_REGIONS` regions.
    pub fn add_region(&mut self, range: Range<usize>, permissions: Permissions) {
        let slot = self
            .regions
            .iter_mut()
            .find(|region| region.is_none())
            .expect("no free region slot");
        *slot = Some(Region { range, permissions });
    }

    /// Makes the access a page fault refused possible, when the process may make it: maps a
    /// zeroed page at `vaddr` if a region that allows `access` holds it and its page is not
    /// mapped yet.
    ///
    /// # Errors
    ///
    /// `BadAddress` if no region holds `vaddr`, if its region does not allow `access` or is
    /// executable, or if the page is already mapped, so that the entry itself refused the
    /// access. `OutOfMemory` if no page is left.
    pub fn resolve_fault(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        access: Access,
    ) -> Result<(), AccessError> {
        let permissions = self
            .regions
            .iter()
            .flatten()
            .find(|region| region.range.contains(&vaddr))
            .map(|region| region.permissions)
            .ok_or(AccessError::BadAddress)?;
        // A zeroed page that U-mode could execute would need a `fence.i`.
        if !permissions.allows(access)
            || permissions.allows(Access::Execute)
            || self.level0_entry(vaddr).is_some_and(Entry::is_valid)
        {
            return Err(AccessError::BadAddress);
        }
        self.map_user(pages, vaddr - vaddr % PAGE_SIZE, permissions)?;
        // The hart may have cached that the page was not mapped. Not the form for one address:
        // `map` may have linked a new table, and that form only covers leaves.
        // SAFETY: `sfence.vma` only drops this hart's cached translations.
        unsafe { asm!("sfence.vma", options(nostack)) };
        Ok(())
    }

    /// Returns to `pages` every page this space owns: its user pages, the tables that map them
    /// and its root. The tables it shares with the kernel are not touched.
    ///
    /// # Panics
    ///
    /// If `satp` holds this space.
    pub fn free(self, pages: &mut page::Allocator) {
        let active: usize;
        // SAFETY: reading `satp` changes nothing.
        unsafe { asm!("csrr {}, satp", out(reg) active, options(nomem, nostack)) };
        // After boot, `satp` only moves through `activate`, whose second `sfence.vma` flushes the
        // translations of the space it leaves.
        assert_ne!(active, self.satp(), "free of the active address space");
        // SAFETY: the root is a whole page of initialized entries.
        let user_entry = unsafe { self.root.add(USER_ROOT_INDEX).read() };
        if user_entry.is_valid() {
            assert!(user_entry.is_table(), "leaf in a root table");
            // SAFETY: a root starts with this entry empty, so `map` allocated the table
            // for this space alone, and no translation through it is live on this hart, the only
            // one: see the assertion above.
            unsafe { free_table(pages, user_entry.child(), LEVELS - 2) };
        }
        // SAFETY: the root came from `pages`, `satp` does not hold it, and `self` is consumed.
        unsafe { pages.free(self.root.cast()) };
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
    /// kernel reaches the page through the returned pointer, until the space is given to `free`.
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
        if let Err(error) = self.map(pages, vaddr, paddr, permissions, Privilege::User) {
            // SAFETY: `page` comes from `alloc` above and was not mapped.
            unsafe { pages.free(page) };
            return Err(error);
        }
        self.page_count += 1;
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
                self.page_count += 1;
            }
            // `map` never writes a leaf above level 0, so a valid entry here points to a table.
            table = next.child().as_ptr();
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
    /// mapping of each page: the kernel never reads a user page through its user address. A page
    /// the process may read and has not touched yet is allocated, as its own access would. A
    /// `destination` of length 0 reads nothing and checks nothing.
    ///
    /// # Errors
    ///
    /// `BadAddress` if a byte of the range is not one the process may read: in no region, mapped
    /// for the kernel only, or not in the lower half. `OutOfMemory` if a page it has not touched
    /// yet cannot be allocated. `destination` may then hold part of the range.
    pub fn read_user(
        &mut self,
        pages: &mut page::Allocator,
        source: usize,
        destination: &mut [u8],
    ) -> Result<(), AccessError> {
        let mut vaddr = source;
        let mut rest = destination;
        while !rest.is_empty() {
            let (paddr, len) = self.user_chunk(pages, vaddr, rest.len(), Access::Read)?;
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
            // Cannot wrap: `level0_entry` refuses every address from `LOWER_HALF_END` up.
            vaddr += len;
            rest = tail;
        }
        Ok(())
    }

    /// Copies `source` to user virtual address `destination`, as `read_user` copies from one. A
    /// `source` of length 0 writes nothing and checks nothing.
    ///
    /// # Errors
    ///
    /// `BadAddress` if a byte of the range is not one the process may write, `OutOfMemory` if a
    /// page it has not touched yet cannot be allocated. Part of `source` may then be written.
    pub fn write_user(
        &mut self,
        pages: &mut page::Allocator,
        destination: usize,
        source: &[u8],
    ) -> Result<(), AccessError> {
        let mut vaddr = destination;
        let mut rest = source;
        while !rest.is_empty() {
            let (paddr, len) = self.user_chunk(pages, vaddr, rest.len(), Access::Write)?;
            let (chunk, tail) = rest.split_at(len);
            // SAFETY: as in `read_user`, with the user page as the destination. `Elf::parse`
            // refuses a segment that is writable and executable, so no `fence.i` is needed.
            unsafe {
                ptr::copy_nonoverlapping(
                    chunk.as_ptr(),
                    ptr::with_exposed_provenance_mut(paddr),
                    len,
                )
            };
            vaddr += len;
            rest = tail;
        }
        Ok(())
    }

    /// Does what `write_user` does for `length` bytes at `start` short of writing them: a
    /// `write_user` inside the range then cannot fail.
    ///
    /// # Errors
    ///
    /// As for `write_user`.
    pub fn prepare_write_user(
        &mut self,
        pages: &mut page::Allocator,
        start: usize,
        length: usize,
    ) -> Result<(), AccessError> {
        let mut vaddr = start;
        let mut rest = length;
        while rest > 0 {
            let (_, len) = self.user_chunk(pages, vaddr, rest, Access::Write)?;
            vaddr += len;
            rest -= len;
        }
        Ok(())
    }

    /// The physical address of user address `vaddr`, and how many of the `length` bytes from
    /// there are on its page. Resolves what would be a page fault for the process.
    fn user_chunk(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        length: usize,
        access: Access,
    ) -> Result<(usize, usize), AccessError> {
        let paddr = match self.translate_user(vaddr, access) {
            Some(paddr) => paddr,
            None => {
                self.resolve_fault(pages, vaddr, access)?;
                self.translate_user(vaddr, access)
                    .expect("resolve_fault mapped the page with its region's permissions")
            }
        };
        Ok((paddr, length.min(PAGE_SIZE - vaddr % PAGE_SIZE)))
    }

    /// The physical address `vaddr` maps to, if its page is a user page that allows `access`.
    fn translate_user(&self, vaddr: usize, access: Access) -> Option<usize> {
        let leaf = self.level0_entry(vaddr)?;
        let needed = PTE_VALID | PTE_USER | access.bits();
        (leaf.0 & needed == needed).then(|| leaf.paddr() + vaddr % PAGE_SIZE)
    }

    /// The level 0 entry for `vaddr`, valid or not, if the tables above it exist.
    fn level0_entry(&self, vaddr: usize) -> Option<Entry> {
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
            table = entry.child().as_ptr();
        }
        // SAFETY: `table` is a level 0 table reached through table entries.
        Some(unsafe { table.add(index(vaddr, 0)).read() })
    }

    /// Points `satp` at this address space, which turns paging on if it was off.
    ///
    /// # Safety
    ///
    /// Everything the kernel touches (code, data, stack, MMIO, the trap vector) must be mapped
    /// at the address it is used at, with the permissions that use needs. The tables must not be
    /// freed while `satp` refers to them, and may only gain user mappings there, each followed by
    /// an `sfence.vma` that covers it.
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

/// Frees the pages `table` maps, the tables under it, then `table` itself.
///
/// # Safety
///
/// `table` must be a table of level `level` that one address space owns, with everything it
/// reaches, and no hart may translate through it again.
unsafe fn free_table(pages: &mut page::Allocator, table: NonNull<Entry>, level: usize) {
    for slot in 0..ENTRIES_PER_TABLE {
        // SAFETY: `table` is a whole page of initialized entries.
        let entry = unsafe { table.add(slot).read() };
        if !entry.is_valid() {
            continue;
        }
        if level == 0 {
            assert!(entry.0 & PTE_USER != 0, "kernel page in a user table");
            // SAFETY: `map_user` allocated a page for each user leaf, which nothing else maps.
            unsafe { pages.free(entry.page()) };
        } else {
            assert!(entry.is_table(), "leaf above level 0");
            // SAFETY: `map` allocated the table for this entry alone.
            unsafe { free_table(pages, entry.child(), level - 1) };
        }
    }
    // After the loop: `free` overwrites the first entry with its list link.
    // SAFETY: the caller owns `table`, and nothing reads it again.
    unsafe { pages.free(table.cast()) };
}
