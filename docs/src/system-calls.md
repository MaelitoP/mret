# System calls

A process in U-mode can compute and touch its own memory. It can’t reach a device, another process, or the kernel. To print, read a key, or exit, it has to ask.

The `ecall` instruction is how it asks. It raises an exception, the hart traps into the kernel, and the trap handler finds out what the process wanted from its registers.

## Calling convention

| Register | On `ecall` | On return |
|---|---|---|
| `a7` | The system call number | Unchanged |
| `a0`, `a1` | The arguments | `a0` holds the result |
| Everything else | | Unchanged |

On the user side, the whole mechanism is one instruction. From `user/src/lib.rs`:

```rust
pub unsafe fn system_call(number: usize, arguments: [usize; 2]) -> isize {
    let result;
    unsafe {
        asm!(
            "ecall",
            in("a7") number,
            inlateout("a0") arguments[0] => result,
            in("a1") arguments[1],
            options(nostack),
        );
    }
    result
}
```

The numbers live in the `abi` crate. The kernel and the user programs both depend on it, so each number is defined once.

## The calls

| Number | Call | Arguments | Result |
|---:|---|---|---|
| 1 | `write` | Address, length | Bytes printed |
| 2 | `yield` | | 1 if another process exists, 0 if the caller is alone |
| 3 | `exit` | Status | Doesn’t return |
| 4 | `exec` | Address and length of a file name | Doesn’t return on success |
| 5 | `read` | Address, length | Bytes received, 0 if none has arrived |
| 6 | `fork` | | The child’s number plus one in the parent, 0 in the child |

In the kernel, the trap handler advances the frame’s `sepc` past the `ecall` and calls `syscall::handle`, which dispatches on `a7` (`src/syscall.rs`).

```rust
pub fn handle(frame: &mut TrapFrame) -> Next {
    match frame.a7() {
        abi::WRITE => {
            let result = write(frame.a0(), frame.a1());
            return_result(frame, result);
        }
        abi::YIELD => {
            let mut scheduler = SCHEDULER.lock();
            return_result(frame, Ok(scheduler.has_several().into()));
            scheduler.switch(frame);
        }
        abi::EXIT => return exit(frame),
        // ...
        _ => return_result(frame, Err(Error::UnknownSystemCall)),
    }
    Next::Resume
}
```

`sepc` moves before the dispatch because several calls replace the frame. `yield` and `exit` swap in another process’s frame, `exec` swaps in the new program’s, and `fork` copies the frame for the child.

## Errors

A call that fails returns a negative value in `a0`. A count of bytes is never negative, so the two can’t be confused.

| Value | Error | Example |
|---:|---|---|
| -1 | `BadAddress` | `write` from an address the process can’t read |
| -2 | `UnknownSystemCall` | A number that isn’t in the table |
| -3 | `NotFound` | `exec` of a name no file has |
| -4 | `NotExecutable` | `exec` of a text file |
| -5 | `Io` | The disk failed during `exec` |
| -6 | `OutOfMemory` | No page left for the new program |
| -7 | `TooManyProcesses` | `fork` with the process table full |

A failed call doesn’t end the process. The kernel prints a line and returns to it.

The `user` crate wraps the raw call in safe functions that take slices and return `Result`. A program never sees the negative number.

```rust
pub fn write(bytes: &[u8]) -> Result<usize, Error> {
    decode_result(unsafe {
        system_call(
            abi::WRITE,
            [bytes.as_ptr().expose_provenance(), bytes.len()],
        )
    })
}
```

## `write` in detail

`write` shows the pattern every call that touches user memory follows.

```rust
fn write(pointer: usize, length: usize) -> Result<usize, Error> {
    let mut buffer = [0; WRITE_BUFFER_SIZE];
    let bytes = &mut buffer[..length.min(WRITE_BUFFER_SIZE)];
    SCHEDULER
        .lock()
        .current_mut()
        .read_user(&mut page::ALLOCATOR.lock(), pointer, bytes)
        .map_err(access_error)?;
    uart::print_bytes(bytes);
    Ok(bytes.len())
}
```

It copies at most 256 bytes into a buffer on the kernel stack, through `read_user`, which checks every page. Then it prints from the buffer. If any byte of the range is bad, nothing is printed.

A longer request is a short write. The call returns 256 and the program calls again for the rest.

The locks are held for the copy only. The copy may allocate a stack page the process hasn’t touched yet, which is why the page allocator’s lock is taken too.

## `read` and `yield`

`read` never waits. With nothing in the input buffer it returns 0, and the caller decides what to do. The shell yields and tries again.

Before it takes any byte from the input buffer, `read` checks that the whole destination range is writable. A call that fails consumes no input.

`yield` gives up the rest of the caller’s turn. Its result says whether another process exists, which gives programs a crude way to wait: a parent that loops on `yield` until it returns 0 has waited for every other process to be gone.

`exit`, `exec`, and `fork` are covered with processes.

## Trade-offs

- **Two arguments.** Every call so far fits in `a0` and `a1`. Linux passes up to six, in `a0` to `a5`.
- **Copying through a kernel buffer.** `write` copies each byte twice and caps a call at 256 bytes, in exchange for never holding a lock while printing and never printing part of a bad range.
- **No blocking calls.** Nothing in the kernel can put a process to sleep until an event. `read` polls, and there’s no `wait` for a child. A process that waits burns its time slice yielding.
- **A print per failure.** The kernel logs every failed call to the console. That made the boot test’s expected output a record of each check. A real kernel returns the error silently.
- **No file descriptors.** `write` always goes to the console and `read` always comes from it. `exec` is the only call that names a file.

## References

- The RISC-V calling convention says which registers carry arguments. Linux’s system call ABI on RISC-V uses the same `a7` and `a0` layout. [RISC-V ELF psABI](https://github.com/riscv-non-isa/riscv-elf-psabi-doc) · [`syscall(2)`](https://man7.org/linux/man-pages/man2/syscall.2.html)
- The xv6 book follows a system call from `ecall` to the kernel function and back, and explains why user pointers need checking. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf), chapter 4
- Stephen Marz adds system calls from machine mode in chapter 7. [The Adventures of OS, chapter 7](https://osblog.stephenmarz.com/ch7.html)
