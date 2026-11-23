#!/usr/bin/env python3
"""Boots the kernel in QEMU and checks its console output and exit code.

Usage: tests/boot.py [--no-disk | --no-filesystem] [cargo run options, such as --release]

With --no-disk, QEMU runs without the disk: the kernel must say so in place of the block device's
lines and of everything after them, since it has no program to run. With --no-filesystem, the disk
is as large but holds only zeroes: the kernel must say so in place of the filesystem's lines, and
that it has no program to run in place of the processes' lines.
"""

import difflib
import os
import pathlib
import re
import subprocess
import sys
import tempfile

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
EXPECTED = ROOT / "tests" / "boot.expected"
# Read by the runner, tools/qemu.sh.
DISK_VARIABLE = "MRET_DISK"
DISK_SIZE = 256 * 512
NO_PROGRAM_LINE = "no program to run\n"
NO_DISK_LINES = "no virtio block device\n" + NO_PROGRAM_LINE
LINES_FROM_BLOCK_DEVICE = r"(?ms)^virtio block device at .*"
LINES_FROM_PROCESSES = r"(?ms)^created process .*"
NO_FILESYSTEM_LINE = "no filesystem: bad magic\n"
FILESYSTEM_LINES = r"(?m)^filesystem: .*\n(?:.*\n)*?missing: .*\n"


def main():
    arguments = sys.argv[1:]
    expected = EXPECTED.read_text()
    if "--no-disk" in arguments and "--no-filesystem" in arguments:
        return fail("--no-disk and --no-filesystem exclude each other", "")
    if "--no-disk" in arguments:
        arguments.remove("--no-disk")
        return boot(arguments, "none", replace(expected, LINES_FROM_BLOCK_DEVICE, NO_DISK_LINES))
    if "--no-filesystem" in arguments:
        arguments.remove("--no-filesystem")
        expected = replace(expected, FILESYSTEM_LINES, NO_FILESYSTEM_LINE)
        expected = replace(expected, LINES_FROM_PROCESSES, NO_PROGRAM_LINE)
        with tempfile.NamedTemporaryFile() as disk:
            disk.write(bytes(DISK_SIZE))
            disk.flush()
            return boot(arguments, disk.name, expected)
    return boot(arguments, None, expected)


def replace(expected, lines, line):
    expected, count = re.subn(lines, line, expected)
    if count != 1:
        sys.exit(fail(f"{EXPECTED.name} does not hold the lines that {line!r} replaces", ""))
    return expected


def boot(arguments, disk, expected):
    environment = dict(os.environ)
    environment.pop(DISK_VARIABLE, None)
    if disk is not None:
        environment[DISK_VARIABLE] = disk
    command = ["cargo", "run", "--features", "boot-test", *arguments]
    # -icount ties guest time to executed instructions, so the processes exit before the first
    # timer tick whatever the host's speed, but for the waits on the disk: see "Boot test" in
    # ARCHITECTURE.md.
    # -m is not QEMU's default 128M, so the kernel must read the RAM size from the device tree.
    command += ["--", "-icount", "shift=7", "-m", "256M"]
    process = subprocess.Popen(
        command,
        cwd=ROOT,
        env=environment,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
    )
    # `cargo run` replaces itself with the runner, and the runner with QEMU, so killing the
    # process kills QEMU.
    try:
        output, _ = process.communicate(timeout=TIMEOUT_SECONDS)
    except subprocess.TimeoutExpired:
        process.kill()
        output, _ = process.communicate()
        return fail(f"no power-off after {TIMEOUT_SECONDS} s", output)

    # Addresses depend on the size of the kernel image.
    masked = re.sub(r"0x[0-9a-f]+", "0x?", output)
    if masked != expected:
        diff = difflib.unified_diff(
            expected.splitlines(keepends=True),
            masked.splitlines(keepends=True),
            "expected",
            "actual",
        )
        reason = f"unexpected console output (exit code {process.returncode})\n"
        return fail(reason + "".join(diff), output)
    if process.returncode != 0:
        return fail(f"exit code {process.returncode}, expected 0", output)
    print("boot test: ok")
    return 0


def fail(reason, output):
    print(f"boot test: FAILED: {reason}", file=sys.stderr)
    print("--- console output ---", file=sys.stderr)
    print(output, file=sys.stderr, end="")
    return 1


if __name__ == "__main__":
    sys.exit(main())
