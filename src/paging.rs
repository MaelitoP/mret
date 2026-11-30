use core::arch::{asm, global_asm};
use core::fmt;
use core::mem;
use core::ops::Range;
use core::ptr::{self, NonNull};

use crate::Platform;
use crate::hart;
use crate::page::{self, PAGE_SIZE};

const LEVELS: usize = 3;
const INDEX_BITS: usize = 9;
const ENTRIES_PER_TABLE: usize = 1 << INDEX_BITS;
pub const PAGE_SHIFT: usize = PAGE_SIZE.trailing_zeros() as usize;
const PTE_PPN_SHIFT: usize = 10;
// Sv39 virtual addresses are 39 bits, sign-extended: the lower half stops at bit 38.
const LOWER_HALF_END: usize = 1 << 38;
pub const SATP_MODE_SV39: usize = 8 << 60;
/// Where the kernel sees physical memory: a kernel address is a physical address plus this, the
/// start of the upper half of Sv39.
pub const PHYSICAL_MEMORY_OFFSET: usize = LOWER_HALF_END.wrapping_neg();
// User pages live under this root entry and kernel mappings never do, so a process shares the
// kernel's tables without ever writing them.
const USER_ROOT_INDEX: usize = 1;
const UPPER_HALF_ROOT_INDEX: usize = ENTRIES_PER_TABLE / 2;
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
// One of the two bits the hart leaves to software: a page that was writable until `fork` shared
// it, and that a store must copy first.
const PTE_COPY_ON_WRITE: usize = 1 << 8;
const PTE_FLAGS: usize = (1 << PTE_PPN_SHIFT) - 1;

// `share_user_pages` walks the two levels under the root with two loops.
const _: () = assert!(LEVELS == 3);

// `linker.ld` asserts that it links the image this far from where it is loaded.
global_asm!(
    ".global _physical_memory_offset",
    ".set _physical_memory_offset, {offset}",
    offset = const PHYSICAL_MEMORY_OFFSET,
);

/// The address the kernel reaches physical address `paddr` at.
///
/// # Panics
///
/// If `paddr` is past what the upper half holds.
pub fn physical_to_virtual(paddr: usize) -> usize {
    paddr
        .checked_add(PHYSICAL_MEMORY_OFFSET)
        .expect("physical address past the upper half")
}

/// The physical address behind the kernel address `vaddr`.
///
/// # Panics
///
/// If `vaddr` is below `PHYSICAL_MEMORY_OFFSET`.
pub fn virtual_to_physical(vaddr: usize) -> usize {
    vaddr
        .checked_sub(PHYSICAL_MEMORY_OFFSET)
        .expect("not a kernel address")
}

#[repr(C, align(4096))]
pub struct BootRoot([Entry; ENTRIES_PER_TABLE]);

const _: () = assert!(align_of::<BootRoot>() == PAGE_SIZE);

/// The root table `_start` puts in `satp`, which a hart holds until it activates the kernel's
/// address space: all of physical memory at `PHYSICAL_MEMORY_OFFSET`, in 1 GiB leaves that allow
/// S-mode everything. A and D are set, so the hart never writes it.
pub static BOOT_ROOT: BootRoot = {
    let mut entries = [Entry(0); ENTRIES_PER_TABLE];
    let mut index = UPPER_HALF_ROOT_INDEX;
    while index < ENTRIES_PER_TABLE {
        let paddr = (index - UPPER_HALF_ROOT_INDEX) << ROOT_ENTRY_SHIFT;
        entries[index] = Entry(
            paddr >> PAGE_SHIFT << PTE_PPN_SHIFT
                | PTE_READ
                | PTE_WRITE
                | PTE_EXECUTE
                | PTE_ACCESSED
                | PTE_DIRTY
                | PTE_VALID,
        );
        index += 1;
    }
    BootRoot(entries)
};

unsafe extern "C" {
    static _text_start: [u8; 0];
    static _rodata_start: [u8; 0];
    static _data_start: [u8; 0];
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
#[derive(Clone, Copy, PartialEq, Eq)]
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
#[derive(Clone)]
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
        let paddr = virtual_to_physical(table.expose_provenance().get());
        Self(paddr >> PAGE_SHIFT << PTE_PPN_SHIFT | PTE_VALID)
    }

    fn is_valid(self) -> bool {
        self.0 & PTE_VALID != 0
    }

    fn is_copy_on_write(self) -> bool {
        self.0 & PTE_COPY_ON_WRITE != 0
    }

    /// This leaf as two address spaces hold it after `fork`: one that was writable is read-only
    /// and marked, any other is unchanged.
    fn copy_on_write(self) -> Self {
        if self.0 & (PTE_WRITE | PTE_COPY_ON_WRITE) == 0 {
            return self;
        }
        Self(self.0 & !PTE_WRITE | PTE_COPY_ON_WRITE)
    }

    /// This leaf, marked by `copy_on_write`, writable again and pointing at `page`.
    fn writable_at(self, page: NonNull<u8>) -> Self {
        let paddr = virtual_to_physical(page.expose_provenance().get());
        Self(
            paddr >> PAGE_SHIFT << PTE_PPN_SHIFT
                | self.0 & PTE_FLAGS & !PTE_COPY_ON_WRITE
                | PTE_WRITE,
        )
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
        let vaddr = physical_to_virtual(self.paddr());
        NonNull::new(ptr::with_exposed_provenance_mut(vaddr)).expect("a kernel address is not 0")
    }
}

fn index(vaddr: usize, level: usize) -> usize {
    (vaddr >> (PAGE_SHIFT + INDEX_BITS * level)) & (ENTRIES_PER_TABLE - 1)
}

/// The kernel's address space: the mapping of physical memory at `PHYSICAL_MEMORY_OFFSET`, whose
/// tables every process shares. Its tables are never freed.
pub struct KernelSpace(AddressSpace);

impl KernelSpace {
    /// Maps the kernel image (text read/execute, rodata read-only, the rest read/write), the rest
    /// of RAM, and the UART, PLIC, MSWI, SSWI and test device blocks of `platform`, each at its
    /// physical address plus `PHYSICAL_MEMORY_OFFSET`. The guard page under each hart's kernel
    /// stack stays unmapped.
    pub fn new(pages: &mut page::Allocator, platform: &Platform) -> Result<Self, OutOfMemory> {
        let root = pages.alloc().ok_or(OutOfMemory)?.cast();
        let mut space = AddressSpace::with_root(root);
        let text_start = virtual_to_physical((&raw const _text_start).addr());
        let rodata_start = virtual_to_physical((&raw const _rodata_start).addr());
        let data_start = virtual_to_physical((&raw const _data_start).addr());
        space.direct_map(pages, text_start..rodata_start, Permissions::ReadExecute)?;
        space.direct_map(pages, rodata_start..data_start, Permissions::Read)?;
        let mut mapped_end = data_start;
        for hart in 0..hart::MAX_HARTS {
            let guard = hart::stack_guard(hart);
            let guard = virtual_to_physical(guard.start)..virtual_to_physical(guard.end);
            space.direct_map(pages, mapped_end..guard.start, Permissions::ReadWrite)?;
            mapped_end = guard.end;
        }
        space.direct_map(pages, mapped_end..platform.ram.end, Permissions::ReadWrite)?;
        let block_device = platform.block_device.as_ref().map(|device| &device.reg);
        for mmio in [&platform.uart, &platform.plic, &platform.test_device]
            .into_iter()
            .chain(&platform.mswi)
            .chain(&platform.sswi)
            .chain(block_device)
        {
            space.direct_map(pages, mmio.clone(), Permissions::ReadWrite)?;
        }
        Ok(Self(space))
    }

    /// Points `satp` at this address space.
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

    /// The value `satp` holds while this space is active, which another hart gives to `activate`.
    pub fn satp(&self) -> usize {
        self.0.satp()
    }
}

/// Points `satp` at the address space whose `satp` value this is.
///
/// # Safety
///
/// `satp` must come from `KernelSpace::satp` or `AddressSpace::satp`, and the space must meet the
/// requirements of `AddressSpace::activate`.
///
/// # Panics
///
/// If `satp` does not take the value.
pub unsafe fn activate(satp: usize) {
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

/// A tree of Sv39 page tables that owns its root: a process's address space, or, inside
/// `KernelSpace`, the kernel's. `add_region`, `resolve_fault`, `map_user`, `read_user`,
/// `write_user`, `prepare_write_user`, `fork` and `free` are for a process's space: `KernelSpace`
/// hides them. It has no `Drop`: a space dropped without `free` leaks its pages.
pub struct AddressSpace {
    root: NonNull<Entry>,
    regions: [Option<Region>; MAX_REGIONS],
    // The pages this space owns: its root, its tables and its user pages, shared or not.
    page_count: usize,
}

// SAFETY: once `KernelSpace::new` has returned, a space only writes its own root and the
// tables under `USER_ROOT_INDEX`: `map` asserts that for user mappings, and `empty_sibling`
// starts every new root with that entry empty, so those tables belong to one space. The shared
// kernel tables are never written again, and their leaves have A and D set, so the hart does
// not write them either. `free`, `fork` and `resolve_fault` only check or flush the hart they
// run on: the scheduler lets one hart at a time hold a process's space in `satp`, the hart that
// runs the process, and nothing else changes or frees the space (see `Scheduler`).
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
    /// If `kernel` maps anything in the lower half.
    pub fn process(kernel: &KernelSpace, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let kernel_root = kernel.0.root;
        // SAFETY: the kernel's root is a whole page of initialized entries.
        let maps_lower_half = (0..UPPER_HALF_ROOT_INDEX)
            .any(|index| unsafe { kernel_root.add(index).read() }.is_valid());
        assert!(
            !maps_lower_half,
            "the kernel's address space maps the lower half"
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

    /// How many pages this space owns, alone or with others, and `free` gives up.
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

    /// Builds a copy of this address space that shares its user pages: the child of `fork`. The
    /// pages that were writable are read-only in both from now on, and marked: the first store
    /// to one, from either space, gives that space a page of its own (`resolve_fault`).
    ///
    /// # Errors
    ///
    /// `OutOfMemory` if no page is left for the copy's tables. This space then maps the pages it
    /// mapped, and every page the copy took is back in `pages`; the pages already marked stay
    /// so, with one owner, and become writable again at their first store.
    pub fn fork(&mut self, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let mut child = self.empty_sibling(pages)?;
        child.regions = self.regions.clone();
        let shared = self.share_user_pages(pages, &mut child);
        // This space may be the one `satp` holds, and its entries lost `W`.
        // SAFETY: `sfence.vma` only drops this hart's cached translations.
        unsafe { asm!("sfence.vma", options(nostack)) };
        if let Err(error) = shared {
            let page_count = child.page_count;
            assert_eq!(
                child.free(pages),
                page_count,
                "a failed fork miscounted its child"
            );
            return Err(error);
        }
        Ok(child)
    }

    /// Maps every user page of this space in `child` too, at the same address, as
    /// `Entry::copy_on_write` makes its leaf in both.
    fn share_user_pages(
        &mut self,
        pages: &mut page::Allocator,
        child: &mut Self,
    ) -> Result<(), OutOfMemory> {
        // SAFETY: the root is a whole page of initialized entries.
        let user_entry = unsafe { self.root.add(USER_ROOT_INDEX).read() };
        if !user_entry.is_valid() {
            return Ok(());
        }
        assert!(user_entry.is_table(), "leaf in a root table");
        let level1 = user_entry.child();
        for index1 in 0..ENTRIES_PER_TABLE {
            // SAFETY: a table under the user root entry is a whole page of initialized entries.
            let entry = unsafe { level1.add(index1).read() };
            if !entry.is_valid() {
                continue;
            }
            assert!(entry.is_table(), "leaf above level 0");
            let level0 = entry.child();
            for index0 in 0..ENTRIES_PER_TABLE {
                // SAFETY: as above, and nothing holds a reference to the table.
                let slot = unsafe { level0.add(index0) };
                // SAFETY: same entry.
                let leaf = unsafe { slot.read() };
                if !leaf.is_valid() {
                    continue;
                }
                let vaddr = USER_START | index1 << (PAGE_SHIFT + INDEX_BITS) | index0 << PAGE_SHIFT;
                let shared = leaf.copy_on_write();
                let child_slot = child.level0_slot_or_alloc(pages, vaddr)?;
                // Nothing fails from here: a child freed on the `?` above holds exactly the
                // leaves counted.
                pages.add_owner(leaf.page());
                // SAFETY: `child_slot` is an entry of a table `child` owns, and `slot` is the
                // entry read above.
                unsafe {
                    child_slot.write(shared);
                    slot.write(shared);
                }
                child.page_count += 1;
            }
        }
        Ok(())
    }

    /// Makes the access a page fault refused possible, when the process may make it:
    ///
    /// - maps a zeroed page at `vaddr` if a region that allows `access` holds it and its page is
    ///   not mapped yet;
    /// - for a store to a page `fork` shared, gives this space a copy of the page, or the page
    ///   itself when no other space holds it any more, writable.
    ///
    /// # Errors
    ///
    /// `BadAddress` if no region holds `vaddr`, if its region does not allow `access`, if the
    /// page is not mapped and the region is executable, or if the page is mapped and the access
    /// is not a store to a page `fork` marked, so that the entry itself refused it.
    /// `OutOfMemory` if no page is left.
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
        if !permissions.allows(access) {
            return Err(AccessError::BadAddress);
        }
        // SAFETY: `level0_slot` returns an initialized entry of a level 0 table of this space.
        match self
            .level0_slot(vaddr)
            .map(|slot| (slot, unsafe { slot.read() }))
        {
            Some((slot, leaf)) if leaf.is_valid() => {
                if access != Access::Write || !leaf.is_copy_on_write() {
                    return Err(AccessError::BadAddress);
                }
                // SAFETY: `slot` holds a user leaf of this space that `fork` marked, and the
                // `sfence.vma` follows.
                unsafe { unshare(pages, slot) }?;
            }
            // A zeroed page that U-mode could execute would need a `fence.i`.
            _ if permissions.allows(Access::Execute) => return Err(AccessError::BadAddress),
            _ => {
                self.map_user(pages, vaddr - vaddr % PAGE_SIZE, permissions)?;
            }
        }
        // The hart may have cached the entry as it was. Not the form for one address: `map` may
        // have linked a new table, and that form only covers leaves.
        // SAFETY: `sfence.vma` only drops this hart's cached translations.
        unsafe { asm!("sfence.vma", options(nostack)) };
        Ok(())
    }

    /// Gives up every page this space owns: its user pages, the tables that map them and its
    /// root. A user page another space still shares stays allocated; the others go back to
    /// `pages`. The tables it shares with the kernel are not touched. Returns how many pages it
    /// gave up, which is `page_count` unless the kernel lost count.
    ///
    /// # Panics
    ///
    /// If `satp` holds this space.
    pub fn free(self, pages: &mut page::Allocator) -> usize {
        let active: usize;
        // SAFETY: reading `satp` changes nothing.
        unsafe { asm!("csrr {}, satp", out(reg) active, options(nomem, nostack)) };
        // After boot, `satp` only moves through `activate`, whose second `sfence.vma` flushes the
        // translations of the space it leaves.
        assert_ne!(active, self.satp(), "free of the active address space");
        // SAFETY: the root is a whole page of initialized entries.
        let user_entry = unsafe { self.root.add(USER_ROOT_INDEX).read() };
        let mut freed = 1;
        if user_entry.is_valid() {
            assert!(user_entry.is_table(), "leaf in a root table");
            // SAFETY: a root starts with this entry empty, so `map` allocated the table
            // for this space alone, and no translation through it is live on this hart, see the
            // assertion above, nor on another: a hart that held the space flushed when its
            // `satp` left it.
            freed += unsafe { free_table(pages, user_entry.child(), LEVELS - 2) };
        }
        // SAFETY: the root came from `pages`, `satp` does not hold it, and `self` is consumed.
        unsafe { pages.free(self.root.cast()) };
        freed
    }

    /// `range` is physical: maps each of its pages at `physical_to_virtual` of its address, for
    /// S-mode.
    fn direct_map(
        &mut self,
        pages: &mut page::Allocator,
        range: Range<usize>,
        permissions: Permissions,
    ) -> Result<(), OutOfMemory> {
        let start = range.start - range.start % PAGE_SIZE;
        for paddr in (start..range.end).step_by(PAGE_SIZE) {
            let vaddr = physical_to_virtual(paddr);
            self.map(pages, vaddr, paddr, permissions, Privilege::Supervisor)?;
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
        let paddr = virtual_to_physical(page.expose_provenance().get());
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
    /// If either address is not a page boundary, if `vaddr` is outside the user range for a user
    /// mapping or below `PHYSICAL_MEMORY_OFFSET` for a kernel one, or if `vaddr` is already
    /// mapped.
    fn map(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        paddr: usize,
        permissions: Permissions,
        privilege: Privilege,
    ) -> Result<(), OutOfMemory> {
        assert!(
            vaddr.is_multiple_of(PAGE_SIZE) && paddr.is_multiple_of(PAGE_SIZE),
            "invalid mapping {vaddr:#x} -> {paddr:#x}"
        );
        match privilege {
            Privilege::User => assert!(
                (USER_START..USER_END).contains(&vaddr),
                "{vaddr:#x} is outside the user range"
            ),
            Privilege::Supervisor => assert!(
                vaddr >= PHYSICAL_MEMORY_OFFSET,
                "{vaddr:#x} is below the upper half"
            ),
        }
        let entry = self.level0_slot_or_alloc(pages, vaddr)?;
        // SAFETY: `level0_slot_or_alloc` returns an entry of a table of this space, which `alloc` zeroed, so
        // it is initialized.
        assert!(
            !unsafe { entry.read() }.is_valid(),
            "page {vaddr:#x} is already mapped"
        );
        // SAFETY: same entry as the read above.
        unsafe { entry.write(Entry::leaf(paddr, permissions, privilege)) };
        Ok(())
    }

    /// The level 0 entry for `vaddr`, with the tables above it allocated when they are missing.
    fn level0_slot_or_alloc(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
    ) -> Result<NonNull<Entry>, OutOfMemory> {
        let mut table = self.root;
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
            table = next.child();
        }
        // SAFETY: `table` is a level 0 table reached through valid entries.
        Ok(unsafe { table.add(index(vaddr, 0)) })
    }

    /// Copies the bytes at user virtual address `source` into `destination`, through the kernel's
    /// own mapping of each page: the kernel never reads a user page through its user address. A
    /// page the process may read and has not touched yet is allocated, as its own access would. A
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
            let (bytes, len) = self.user_chunk(pages, vaddr, rest.len(), Access::Read)?;
            let (chunk, tail) = mem::take(&mut rest).split_at_mut(len);
            // SAFETY: the `len` bytes at `bytes` are inside one user page, which `map_user` took
            // from `page::ALLOCATOR`: free RAM, mapped for the kernel in every address space. No
            // reference to a user page exists, and `chunk` is borrowed exclusively, so the two
            // do not overlap.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), chunk.as_mut_ptr(), len) };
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
    /// page it has not touched yet, or its copy of a page shared since a `fork`, cannot be
    /// allocated. Part of `source` may then be written.
    pub fn write_user(
        &mut self,
        pages: &mut page::Allocator,
        destination: usize,
        source: &[u8],
    ) -> Result<(), AccessError> {
        let mut vaddr = destination;
        let mut rest = source;
        while !rest.is_empty() {
            let (bytes, len) = self.user_chunk(pages, vaddr, rest.len(), Access::Write)?;
            let (chunk, tail) = rest.split_at(len);
            // SAFETY: as in `read_user`, with the user page as the destination. `Elf::parse`
            // refuses a segment that is writable and executable, so no `fence.i` is needed.
            unsafe { ptr::copy_nonoverlapping(chunk.as_ptr(), bytes.as_ptr(), len) };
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

    /// The kernel's pointer to the byte at user address `vaddr`, and how many of the `length`
    /// bytes from there are on its page. Resolves what would be a page fault for the process.
    fn user_chunk(
        &mut self,
        pages: &mut page::Allocator,
        vaddr: usize,
        length: usize,
        access: Access,
    ) -> Result<(NonNull<u8>, usize), AccessError> {
        let bytes = match self.translate_user(vaddr, access) {
            Some(bytes) => bytes,
            None => {
                self.resolve_fault(pages, vaddr, access)?;
                self.translate_user(vaddr, access)
                    .expect("resolve_fault mapped the page with its region's permissions")
            }
        };
        Ok((bytes, length.min(PAGE_SIZE - vaddr % PAGE_SIZE)))
    }

    /// The kernel's pointer to the byte `vaddr` maps to, if its page is a user page that allows
    /// `access`.
    fn translate_user(&self, vaddr: usize, access: Access) -> Option<NonNull<u8>> {
        let leaf = self.level0_entry(vaddr)?;
        let needed = PTE_VALID | PTE_USER | access.bits();
        (leaf.0 & needed == needed).then(|| leaf.page().map_addr(|page| page | (vaddr % PAGE_SIZE)))
    }

    /// The level 0 entry for `vaddr`, valid or not, if the tables above it exist.
    fn level0_entry(&self, vaddr: usize) -> Option<Entry> {
        // SAFETY: `level0_slot` returns an entry of a level 0 table, initialized.
        self.level0_slot(vaddr).map(|slot| unsafe { slot.read() })
    }

    /// Where the level 0 entry for `vaddr` is, if the tables above it exist.
    fn level0_slot(&self, vaddr: usize) -> Option<NonNull<Entry>> {
        // `index` ignores the bits above the lower half, so a non-canonical address would alias
        // one in it.
        if vaddr >= LOWER_HALF_END {
            return None;
        }
        let mut table = self.root;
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
        Some(unsafe { table.add(index(vaddr, 0)) })
    }

    /// Points `satp` at this address space.
    ///
    /// # Safety
    ///
    /// Everything the kernel touches (code, data, stack, MMIO, the trap vector) must be mapped
    /// at the address it is used at, with the permissions that use needs. The tables must not be
    /// freed while `satp` refers to them, and may only gain or change user mappings there, each
    /// change followed by an `sfence.vma` that covers it.
    ///
    /// # Panics
    ///
    /// If `satp` does not take the value.
    pub unsafe fn activate(&self) {
        // SAFETY: the caller guarantees it.
        unsafe { activate(self.satp()) };
    }

    /// The value `activate` writes to `satp`.
    pub fn satp(&self) -> usize {
        SATP_MODE_SV39 | virtual_to_physical(self.root.addr().get()) >> PAGE_SHIFT
    }
}

/// Makes the entry at `slot`, a leaf that `fork` marked, writable again: on a copy of its page
/// when another space still holds the page, on the page itself otherwise.
///
/// # Safety
///
/// `slot` must be a level 0 entry of an address space that holds a user leaf, and the caller
/// must run the `sfence.vma` if `satp` holds that space.
unsafe fn unshare(pages: &mut page::Allocator, slot: NonNull<Entry>) -> Result<(), OutOfMemory> {
    // SAFETY: the caller guarantees the slot.
    let leaf = unsafe { slot.read() };
    let page = leaf.page();
    if !pages.is_shared(page) {
        // SAFETY: same entry.
        unsafe { slot.write(leaf.writable_at(page)) };
        return Ok(());
    }
    let copy = pages.alloc().ok_or(OutOfMemory)?;
    // SAFETY: both are whole pages of free RAM, mapped for the kernel, `copy` is new, and no
    // reference to a user page exists. The space is one of the owners of `page`, and gives it up for
    // `copy`.
    unsafe {
        copy.copy_from_nonoverlapping(page, PAGE_SIZE);
        slot.write(leaf.writable_at(copy));
        pages.free(page);
    }
    Ok(())
}

/// Gives up the pages `table` maps, the tables under it, then `table` itself, and returns how
/// many pages that is.
///
/// # Safety
///
/// `table` must be a table of level `level` that one address space owns, with the tables under
/// it; that space must be an owner of each page they map, and no hart may translate through
/// `table` again.
unsafe fn free_table(pages: &mut page::Allocator, table: NonNull<Entry>, level: usize) -> usize {
    let mut freed = 1;
    for index in 0..ENTRIES_PER_TABLE {
        // SAFETY: `table` is a whole page of initialized entries.
        let entry = unsafe { table.add(index).read() };
        if !entry.is_valid() {
            continue;
        }
        if level == 0 {
            assert!(entry.0 & PTE_USER != 0, "kernel page in a user table");
            // SAFETY: the space is an owner of the page of each of its user leaves: `map_user`
            // allocated it, or `fork` shared it.
            unsafe { pages.free(entry.page()) };
            freed += 1;
        } else {
            assert!(entry.is_table(), "leaf above level 0");
            // SAFETY: `level0_slot_or_alloc` allocated the table for this entry alone.
            freed += unsafe { free_table(pages, entry.child(), level - 1) };
        }
    }
    // After the loop: `free` overwrites the first entry with its list link.
    // SAFETY: the caller owns `table`, and nothing reads it again.
    unsafe { pages.free(table.cast()) };
    freed
}
