# User mode and the ELF loader

A user program is a file on the disk. To run it, the kernel has to check the file, place its code and data at the addresses it was linked for, give it a stack, and drop to U-mode at its entry point.

The kernel treats the file as untrusted. Nothing proves that this kernel’s build wrote it.

## User programs

The programs are the binaries of the `user` crate. Each one is a `#![no_std]`, `#![no_main]` Rust program, built as an ordinary ELF executable and linked at `0x4000_0000`.

This is a complete one (`user/src/bin/second.rs`):

```rust
#![no_std]
#![no_main]

use user::{exit, write};

const TEXT: &[u8] = b"hello from the second program\n";

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    exit((write(TEXT) != Ok(TEXT.len())).into())
}
```

The crate’s library holds the system call wrappers and a panic handler that exits with status 2.

| Program | What it shows |
|---|---|
| `user` | Two processes taking turns, then eleven system calls that must fail |
| `second` | The program `user` replaces itself with through `exec` |
| `shell` | A prompt that runs the program you name |
| `fork` | A child with its own copy of the parent’s memory |
| `faults` | A stack that grows on demand, then a fault that ends the process |
| `harts` | Two processes kept alive so a second hart picks one up |

The user linker script starts `.text`, `.rodata`, `.data`, and `.bss` on page boundaries. The linker then writes one loadable segment per permission: read and execute, read-only, and read and write.

## Checking the file

`Elf::parse` in the `elf` crate reads the first 1024 bytes of the file and checks everything before the kernel maps anything. It does no I/O and returns the entry point and up to 8 segments.

| Check | Error |
|---|---|
| The file starts with `\x7fELF` | `BadMagic` |
| 64-bit, little-endian | `UnsupportedFormat` |
| A static executable, not position-independent | `UnsupportedType` |
| Built for RISC-V | `UnsupportedMachine` |
| Headers and segment bytes end inside the file | `Truncated` |
| No dynamic linking or thread-local storage segments | `UnsupportedSegment` |
| Each segment is read, read-write, or read-execute | `BadPermissions` |
| File size at most memory size; address and offset agree modulo a page | `MalformedSegment` |
| Every page of every segment is in the allowed user range | `SegmentOutOfRange` |
| Segments are in ascending order and no two share a page | `Overlap` |
| The entry point is in an executable segment | `BadEntry` |

The parser reads each field with `from_le_bytes` from a checked slice. It never casts the buffer to a struct, so a short or hostile file produces an error and can’t make the parser read out of bounds.

A segment that is both writable and executable is refused. Along with the page rule, that means no page a process can write is ever executed.

The crate has no dependency on the kernel, so its tests run on the host. They feed it files no linker would write, one per row of the table.

## Loading

`user::load` reads the file into a new address space (`src/user.rs`).

```rust
let program = Elf::parse(prefix, file.size(), SEGMENT_RANGE)?;
for segment in program.segments() {
    let data = segment.data_range();
    let permissions = segment.permissions();
    space.add_region(segment.page_range(), permissions);
    for vaddr in segment.page_range().step_by(PAGE_SIZE) {
        let start = data.start.max(vaddr);
        let end = data.end.min(vaddr + PAGE_SIZE);
        if start >= end && matches!(permissions, Permissions::ReadWrite) {
            continue;
        }
        let page = space.map_user(pages, vaddr, permissions)?;
        if start < end {
            let bytes = unsafe {
                slice::from_raw_parts_mut(page.as_ptr().add(start - vaddr), end - start)
            };
            file.read_exact_at(bytes, (segment.offset() + start - data.start) as u64)?;
        }
    }
}
```

For each page of a segment, it maps a fresh page and reads that page’s share of the file straight into it. The kernel writes through its own mapping of the page, since the process’s address space isn’t active.

Pages come zeroed from the allocator. The part of a segment past its bytes in the file, which is `.bss`, reads as zero without any work.

No buffer ever holds the whole file. The kernel heap can’t allocate more than a page, and a program is larger than that.

## Address space of a process

| Address | Contents | Permissions |
|---|---|---|
| `0x4000_0000` and up | The program’s segments | Per segment |
| `0x7ffe_e000` | One unmapped page | None |
| `0x7ffe_f000` to `0x7fff_f000` | The stack, 16 pages | Read, write |
| `0x7fff_f000` | One unmapped page | None |

The stack sits at the top of the user range, far from the program. The page under it belongs to no region. A stack that outgrows its 64 KiB faults there, and the kernel ends the process before it can run into the program’s data.

## Lazy allocation

The loader doesn’t map everything a process might use. It maps what the file fills, plus the top page of the stack.

| Pages | Mapped |
|---|---|
| Any page with bytes from the file | By the loader |
| Read-only or executable pages | By the loader |
| `.bss` pages past the end of `.data` | On first touch |
| The 15 lower stack pages | On first touch |

The first touch of an unmapped page raises a page fault. The kernel finds the address in one of the process’s regions, maps a zeroed page there, and returns. The hart runs the instruction again and this time it succeeds. The program can’t tell.

The `faults` program shows it. It first calls `exec` with a name on a stack page it hasn’t touched, so the kernel has to allocate the page to read the name. Then it puts a three-page array on its stack and writes to each page, which takes store page faults. Last, it stores one byte below the stack’s region, and the kernel ends it:

```text
> faults
process 1 replaced its program and returned every page of the old one
process 1: system call 4 failed: file not found
touched its stack below the first page
touched the lowest page of its stack
process 1 killed: store page fault at 0x7ffeefff, sepc 0x400004b0: bad address
no process left, starting shell
```

Nothing is read from the disk at a fault. Any page with file contents is mapped up front, so the fault handler never waits for a device.

## Entering user mode

`load` returns a trap frame for a program that hasn’t run: the entry point in `sepc`, the stack pointer, two arguments in `a0` and `a1`, and zero in every other register so no kernel value leaks.

`trap::enter_user` then takes the same exit as every trap. It clears `sstatus.SPP`, points `sp` at the frame, and jumps to the part of the trap handler that restores registers and runs `sret`.

There is no separate path for starting a process. From the hart’s point of view, the first entry into a program is a return from a trap that never happened, the same trick `_start` used with `mret`.

One step comes first. The kernel wrote the program’s code as data, and a page may have held another program’s code before. The hart that will run it executes `fence.i`, which discards any instructions it has cached.

## The shell

The shell is another program on the disk. It prints `> `, reads a line, and calls `exec` with the line as a file name.

The program replaces the shell in the same process. When it exits, no process is left, and the kernel loads the shell again. That’s how the shell gets control back without `fork` or `wait`. Each prompt is a brand-new shell that remembers nothing.

The console is raw, so the shell does its own line editing. It echoes printable bytes, handles backspace, and drops everything else, so the bytes of an arrow key can’t end up in a name unseen.

## Trade-offs

- **Static executables only.** No relocation and no dynamic linking. Every program is linked at the same address and carries its own copy of the `user` library. Linux loads position-independent executables at a random address and maps shared libraries on top.
- **Eager file pages.** The whole program is read before it starts. Linux maps the file and reads each page at the first fault, which starts large programs faster and never loads code that isn’t run. It needs a fault handler that can sleep.
- **A fixed stack.** 64 KiB, with no way to ask for more. There is no `brk` or `mmap` either, so a program has no heap.
- **No arguments.** A program started by `exec` gets an empty text. The whole command line is the file name.
- **One guard page.** A single stack frame larger than 4 KiB can step over the unmapped page under the stack and land in whatever is below.

## References

- The ELF format is defined by the System V ABI. Chapter 5 covers program headers and loading. [System V ABI, generic part](https://refspecs.linuxfoundation.org/elf/gabi4+/contents.html) · [`elf(5)`](https://man7.org/linux/man-pages/man5/elf.5.html)
- The unprivileged specification explains why `fence.i` is needed after writing code. [Zifencei extension](https://docs.riscv.org/reference/isa/unpriv/zifencei.html)
- The xv6 book covers `exec` and the layout of a user address space in chapter 3. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf) · [xv6 `kernel/exec.c`](https://github.com/mit-pdos/xv6-riscv/blob/riscv/kernel/exec.c)
- Stephen Marz loads ELF programs in the last chapter of his course. [The Adventures of OS, chapter 11](https://osblog.stephenmarz.com/ch11.html)
