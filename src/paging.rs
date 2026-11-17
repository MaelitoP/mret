use core::arch::asm;
use core::ops::Range;
use core::ptr::{self, NonNull};

use crate::page::{self, PAGE_SIZE};
use crate::plic;
use crate::test_device;
use crate::uart;

const LEVELS: usize = 3;
const INDEX_BITS: usize = 9;
const PAGE_SHIFT: usize = PAGE_SIZE.trailing_zeros() as usize;
const PTE_PPN_SHIFT: usize = 10;
// Sv39 virtual addresses are 39 bits, sign-extended: the lower half stops at bit 38.
const LOWER_HALF_END: usize = 1 << 38;
const SATP_MODE_SV39: usize = 8 << 60;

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
    static _ram_end: [u8; 0];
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

#[derive(Clone, Copy)]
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

    fn child(self) -> *mut Entry {
        ptr::with_exposed_provenance_mut(self.0 >> PTE_PPN_SHIFT << PAGE_SHIFT)
    }
}

fn index(vaddr: usize, level: usize) -> usize {
    (vaddr >> (PAGE_SHIFT + INDEX_BITS * level)) & ((1 << INDEX_BITS) - 1)
}

/// A tree of Sv39 page tables. Its tables come from `page::Allocator` and are never freed.
pub struct AddressSpace {
    root: NonNull<Entry>,
}

impl AddressSpace {
    /// Identity-maps the kernel image (text read/execute, rodata read-only, the rest read/write),
    /// the rest of RAM, and the UART, PLIC and test device blocks. The guard page under the kernel
    /// stack stays unmapped.
    pub fn kernel(pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
        let root = pages.alloc().ok_or(OutOfMemory)?.cast();
        let mut space = Self { root };
        let text_start = (&raw const _text_start).addr();
        let rodata_start = (&raw const _rodata_start).addr();
        let data_start = (&raw const _data_start).addr();
        let stack_guard_start = (&raw const _stack_guard_start).addr();
        let stack_guard_end = (&raw const _stack_guard_end).addr();
        let ram_end = (&raw const _ram_end).addr();
        space.identity_map(pages, text_start..rodata_start, Permissions::ReadExecute)?;
        space.identity_map(pages, rodata_start..data_start, Permissions::Read)?;
        space.identity_map(pages, data_start..stack_guard_start, Permissions::ReadWrite)?;
        space.identity_map(pages, stack_guard_end..ram_end, Permissions::ReadWrite)?;
        space.identity_map(pages, uart::MMIO, Permissions::ReadWrite)?;
        space.identity_map(pages, plic::MMIO, Permissions::ReadWrite)?;
        space.identity_map(pages, test_device::MMIO, Permissions::ReadWrite)?;
        Ok(space)
    }

    fn identity_map(
        &mut self,
        pages: &mut page::Allocator,
        range: Range<usize>,
        permissions: Permissions,
    ) -> Result<(), OutOfMemory> {
        for addr in range.step_by(PAGE_SIZE) {
            self.map(pages, addr, addr, permissions, Privilege::Supervisor)?;
        }
        Ok(())
    }

    /// Maps a new zeroed page at `vaddr` for U-mode and returns it. S-mode faults on `vaddr`; the
    /// kernel reaches the page through the returned pointer.
    ///
    /// # Panics
    ///
    /// If `vaddr` is not a page boundary, if it is outside the lower half of the Sv39 address
    /// space, or if it is already mapped.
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
    /// Sv39 address space, or if `vaddr` is already mapped.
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

    /// Turns paging on with this address space.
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
        let satp = SATP_MODE_SV39 | self.root.addr().get() >> PAGE_SHIFT;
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
}
