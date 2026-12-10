# System calls

A user process needs the kernel to print to the console, read input, or exit. It puts a system call number and its arguments in registers, then runs `ecall`. The instruction traps into S-mode, where the kernel reads those registers from the trap frame.

## Calling convention

| Register | On `ecall` | On return to the caller |
|---|---|---|
| `a7` | System call number | Unchanged |
| `a0` | First argument | Result |
| `a1` | Second argument | Unchanged |
| Other registers | | Unchanged |

The `abi` crate defines the call numbers for both the kernel and user programs. The raw wrapper in `user/src/lib.rs` puts the arguments in the right registers and reads the result from `a0`.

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

## The calls

| Number | Call | Arguments | Result |
|---:|---|---|---|
| 1 | `write` | Buffer address and length | Bytes printed |
| 2 | `yield` | | `1` if another process exists, `0` if the caller is alone |
| 3 | `exit` | Exit status | Does not return |
| 4 | `exec` | Filename address and length | Starts the new program on success |
| 5 | `read` | Buffer address and length | Bytes received, or `0` when no input is available |
| 6 | `fork` | | Child’s process number plus one in the parent, `0` in the child |

The trap handler advances the saved `sepc` past `ecall` before calling `syscall::handle` in `src/syscall.rs`. That way, `yield` saves a frame that can resume after the call, and `fork` gives the child a frame that resumes there too. `exec` installs the new program’s frame, and `exit` can install another process’s frame.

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

## Errors

A failed call returns a negative value in `a0`. Byte counts and other successful results are nonnegative.

| Value | Error | Example |
|---:|---|---|
| -1 | `BadAddress` | `write` points to memory the process can’t read |
| -2 | `UnknownSystemCall` | `a7` contains an unknown call number |
| -3 | `NotFound` | `exec` names a file that doesn’t exist |
| -4 | `NotExecutable` | `exec` tries to load a text file |
| -5 | `Io` | A disk read fails during `exec` |
| -6 | `OutOfMemory` | The loader runs out of pages |
| -7 | `TooManyProcesses` | `fork` runs with a full process table |

The kernel logs the failure and returns to the caller. The safe wrappers in the `user` crate take slices where appropriate and decode the raw return value into a `Result`.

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

## Console output

`write` copies up to 256 bytes from user memory into a buffer on the kernel stack. `read_user` checks each page the copy touches. If any part of that chunk is invalid, the call returns an error before printing anything.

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

The copy can fault in a lazily allocated user stack page, so it takes the page allocator lock as well as the scheduler lock. Both locks are released before printing. For a request longer than 256 bytes, `write` returns a short count and the caller can send the rest in another call.

## Console input and `yield`

`read` checks that the destination range is writable before taking bytes from the UART input buffer. A bad address leaves the input in the buffer. When there’s no input, `read` returns `0` immediately. The shell calls `yield` and tries again.

`yield` lets the scheduler pick another ready process. Its result tells the caller whether any other process exists, including one already running on another hart. The demos loop until `yield` returns `0`, which tells them they’re the only process left.

See [Processes](processes.md) for `fork`, `exec`, and `exit`.

## Trade-offs

- **Two arguments.** All six calls fit in `a0` and `a1`. Linux’s RISC-V ABI uses `a0` through `a5` for up to six arguments.
- **A stack buffer for `write`.** Staging the bytes adds a copy and limits each call to 256 bytes. It lets the kernel finish checking the user buffer and release the scheduler and allocator locks before touching the UART.
- **Polling.** User code stays runnable while waiting for input or for another process to exit. There’s no sleeping state or `wait` call.
- **Logging failures.** The console messages let the boot test verify which checks ran. They also mean a program can fill the console by repeatedly making a bad call.
- **No file descriptors.** `read` and `write` use the console. `exec` is the only call that takes a filename.

## References

- The RISC-V ABI defines the argument registers. The Linux `syscall(2)` page shows how Linux uses them for system calls. [RISC-V ELF psABI](https://github.com/riscv-non-isa/riscv-elf-psabi-doc) · [`syscall(2)`](https://man7.org/linux/man-pages/man2/syscall.2.html)
- Chapter 4 of the xv6 book follows a system call through the trap handler and explains how the kernel checks user pointers. [xv6 book](https://pdos.csail.mit.edu/6.1810/2025/xv6/book-riscv-rev5.pdf)
- Stephen Marz’s course implements system calls in machine mode. [The Adventures of OS, chapter 7](https://osblog.stephenmarz.com/ch7.html)
