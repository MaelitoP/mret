# Virtual memory

With paging on, the addresses code uses aren’t the addresses of RAM. The hart translates each one through a tree of tables, and the kernel decides what goes in the tables.

That gives the kernel two things. It can protect its own memory, such as making its code read-only. And it can give every process the same addresses backed by different pages.

mret uses Sv39, the smallest scheme RV64 offers. The code is in the `memory` crate (`memory/src/paging.rs`).

## Sv39 translation

A virtual address is 39 bits. The hart splits it into three table indexes and an offset.

| Bits | 38–30 | 29–21 | 20–12 | 11–0 |
|---|---|---|---|---|
| Meaning | Index in the root table | Index in the level 1 table | Index in the level 0 table | Offset in the page |

```mermaid
flowchart LR
    satp["satp"] --> root["Root table"]
    root -->|"bits 38–30"| l1["Level 1 table"]
    l1 -->|"bits 29–21"| l0["Level 0 table"]
    l0 -->|"bits 20–12"| page["4 KiB page"]
```

Each table is one 4 KiB page of 512 entries, 8 bytes each. An entry holds a physical page number and flags.

| Bits | Name | Meaning |
|---|---|---|
| 53–10 | PPN | Physical page number of the next table or of the page |
| 8 | | Free for software; mret marks copy-on-write pages with it |
| 7 | D | The page has been written |
| 6 | A | The page has been accessed |
| 4 | U | User mode may use the page |
| 3, 2, 1 | X, W, R | Execute, write, read |
| 0 | V | The entry is valid |

A valid entry with R, W, and X all clear points to the next table. With any of them set, it’s a leaf and the walk stops there.

```rust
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

fn is_table(self) -> bool {
    self.0 & (PTE_VALID | PTE_READ | PTE_WRITE | PTE_EXECUTE) == PTE_VALID
}
```

mret sets A and D on every leaf it writes. A hart without the Svadu extension faults on a leaf whose A bit is clear, and expects the kernel to set it. Setting both up front avoids those faults.

## Mapping a page

`AddressSpace::map` walks the three levels for one page. Where a table is missing, it allocates one from the page allocator. Pages come back zeroed, so a new table starts with every entry invalid.

```rust
let mut table = self.root;
for level in (1..LEVELS).rev() {
    let entry = unsafe { table.add(index(vaddr, level)) };
    let mut next = unsafe { entry.read() };
    if !next.is_valid() {
        next = Entry::table(pages.alloc().ok_or(OutOfMemory)?);
        unsafe { entry.write(next) };
        self.page_count += 1;
    }
    table = next.child();
}
Ok(unsafe { table.add(index(vaddr, 0)) })
```

`map` then writes the leaf. It panics on an address that isn’t page-aligned and on a page that’s already mapped. Outside the boot table, every leaf is at level 0, so every mapping is one 4 KiB page.

## Two halves

Sv39 addresses are sign-extended from bit 38. That leaves two usable ranges with a hole between them.

| Half | Range | Used for |
|---|---|---|
| Lower | `0` to `0x3f_ffff_ffff` | Processes |
| Upper | `0xffff_ffc0_0000_0000` and up | The kernel |

The kernel maps physical memory once, at a fixed offset. A kernel pointer is a physical address plus `0xffff_ffc0_0000_0000`. That rule covers the kernel image, RAM, and the devices.

Two functions do the conversion, and nothing else in Rust adds or subtracts the offset.

```rust
pub fn physical_to_virtual(paddr: usize) -> usize {
    paddr
        .checked_add(PHYSICAL_MEMORY_OFFSET)
        .expect("physical address past the upper half")
}

pub fn virtual_to_physical(vaddr: usize) -> usize {
    vaddr
        .checked_sub(PHYSICAL_MEMORY_OFFSET)
        .expect("not a kernel address")
}
```

Physical addresses show up in few places: the ranges read from the device tree, the contents of page table entries and `satp`, and the addresses handed to the disk. Everything else is a kernel pointer.

Processes get one slice of the lower half: root index 1, from `0x4000_0000` to `0x8000_0000`.

## Kernel address space

`kmain` builds the kernel’s address space from the linker symbols and the ranges in the device tree, then switches to it from the boot table.

| Range | Permissions |
|---|---|
| `.text` | Read, execute |
| `.rodata` | Read |
| `.data`, `.bss`, stacks, free RAM | Read, write |
| Each hart’s guard page | Not mapped |
| UART, PLIC, MSWI, SSWI, test device, disk slot | Read, write |

The boot table mapped the same memory at the same addresses, so the switch is a plain `satp` write. The difference is in the permissions. After it, a write to `.rodata` or a stack overflow raises a page fault, and the trap handler panics with the cause.

Mapping 128 MiB in 4 KiB pages takes 64 level 0 tables, about 70 pages of tables in all.

## Process address spaces

Every process has its own root table. The kernel has to stay mapped in each one, since a trap enters the kernel without changing `satp`.

A new address space copies the kernel’s root and clears the user entry. Copying the root copies pointers to the kernel’s lower tables, so every address space shares those tables. Only the 4 KiB root is new.

```rust
pub fn empty_sibling(&self, pages: &mut page::Allocator) -> Result<Self, OutOfMemory> {
    let root: NonNull<Entry> = pages.alloc().ok_or(OutOfMemory)?.cast();
    unsafe {
        root.copy_from_nonoverlapping(self.root, ENTRIES_PER_TABLE);
        root.add(USER_ROOT_INDEX).write(Entry(0));
    }
    Ok(Self::with_root(root))
}
```

Kernel leaves don’t have the U bit, so a process can’t read or jump into the kernel even though the kernel is in its tables. User leaves have it, and S-mode faults on those unless `sstatus.SUM` is set. mret never sets it.

## Switching

Activating an address space writes `satp` with the Sv39 mode and the root’s physical page number.

```rust
asm!(
    "sfence.vma",
    "csrw satp, {satp}",
    "sfence.vma",
    "csrr {active}, satp",
    // ...
);
```

The first `sfence.vma` orders earlier page table writes before the switch. The second drops the hart’s cached translations, which belong to the previous address space. Reading `satp` back checks that the hart accepted the mode.

The instruction after the `csrw` runs under the new tables. It works because the kernel is at the same addresses in every address space.

## Regions and page faults

An address space also records which user ranges belong to the process, whether or not pages are mapped there. A `Region` is a range of whole pages and its permissions. There are at most 9: up to 8 program segments and the stack.

When a process touches a page the tables refuse, the hart raises a page fault. `resolve_fault` decides what it means.

```mermaid
flowchart TD
    fault["Page fault at an address"] --> region{"In a region that allows the access?"}
    region -->|"No"| bad["BadAddress"]
    region -->|"Yes"| mapped{"Page mapped?"}
    mapped -->|"No"| lazy["Map a zeroed page"]
    mapped -->|"Yes"| cow{"Store to a copy-on-write page?"}
    cow -->|"No"| bad
    cow -->|"Yes"| copy["Give the process its own writable page"]
    lazy --> flush["sfence.vma, then retry the instruction"]
    copy --> flush
```

The first success case is lazy allocation, covered in the user mode chapter. The second is the copy-on-write half of `fork`, covered in the processes chapter. On `BadAddress`, the kernel ends the process.

The regions are a fixed array inside the `AddressSpace`. The fault handler holds the page allocator’s lock, and the heap takes that same lock when it refills, so nothing on this path may allocate from the heap.

## User memory from the kernel

A system call such as `write` gets a pointer and a length from the process. The kernel can’t trust either.

`read_user` and `write_user` never dereference the user address. For each page the range touches, they walk the process’s tables in software and accept only a level 0 leaf with V, U, and the permission the access needs. The copy then goes through the kernel’s own mapping of that physical page.

```rust
fn translate_user(&self, vaddr: usize, access: Access) -> Option<NonNull<u8>> {
    let leaf = self.level0_entry(vaddr)?;
    let needed = PTE_VALID | PTE_USER | access.bits();
    (leaf.0 & needed == needed).then(|| leaf.page().map_addr(|page| page | (vaddr % PAGE_SIZE)))
}
```

When the walk refuses a page, the kernel calls `resolve_fault` and tries again. So a system call can use any address the process itself could, including a stack page it hasn’t touched yet.

The walk refuses any address at or above 2³⁸ before it starts. The index function ignores the upper bits, so without that check `0x8000_0000_7fff_eff8` would alias a user page.

## Trade-offs

- **4 KiB pages only.** One page size keeps `map`, `free`, and the fault handler simple. The kernel’s map of RAM costs about 70 pages of tables and a TLB entry per page. Linux maps its direct map with 2 MiB and 1 GiB leaves.
- **A direct map of everything.** Any physical page is one addition away, which makes page tables and user copies easy to write. It also means a stray kernel pointer can reach any page in the machine.
- **No ASIDs.** Each `satp` write flushes the whole TLB, so every context switch starts cold. With address space IDs, the hart tags its cached translations and keeps them across switches.
- **A and D always set.** The kernel never learns which pages a process used or dirtied. It doesn’t need to, since it never swaps or writes pages back. A kernel that does has to start with the bits clear.
- **Software walks for user memory.** Each system call that touches user memory pays for a table walk per page. xv6 does the same in `copyin` and `copyout`. Linux sets `SUM`, dereferences the user pointer directly, and recovers through a fixup table when the access faults.
- **Full flush after a fault.** `resolve_fault` flushes every translation. The form of `sfence.vma` that takes one address only covers leaf entries, and `map` may have linked a new table.

## References

- The supervisor chapter of the privileged specification defines `satp`, Sv39, the entry format, the A and D rules, and `sfence.vma`. [Supervisor-level ISA](https://docs.riscv.org/reference/isa/priv/supervisor.html)
- The xv6 book’s chapter on page tables covers Sv39 and a kernel address space built the same way, without the upper half. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/vm.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/vm.c)
- *Operating Systems: Three Easy Pieces* explains multi-level tables and TLBs from first principles. [Paging: Smaller Tables](https://pages.cs.wisc.edu/~remzi/OSTEP/vm-smalltables.pdf) · [Translation Lookaside Buffers](https://pages.cs.wisc.edu/~remzi/OSTEP/vm-tlbs.pdf)
- Stephen Marz builds Sv39 tables with an identity map in the second half of his memory chapter. [The Adventures of OS, chapter 3](https://osblog.stephenmarz.com/ch3.html)
