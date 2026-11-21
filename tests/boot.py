#!/usr/bin/env python3
"""Boots the kernel in QEMU and checks its console output and exit code.

Usage: tests/boot.py [--no-disk] [cargo run options, such as --release]

With --no-disk, QEMU runs without the disk: the kernel must say so in place of the block device's
lines, and print everything else.
"""

import difflib
import os
import pathlib
import re
import subprocess
import sys

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
EXPECTED = ROOT / "tests" / "boot.expected"
RUNNER_VARIABLE = "CARGO_TARGET_RISCV64GC_UNKNOWN_NONE_ELF_RUNNER"
# The runner of .cargo/config.toml, without the disk.
RUNNER_WITHOUT_DISK = "qemu-system-riscv64 -machine virt -bios none -nographic -kernel"
NO_DISK_LINE = "no virtio block device\n"
BLOCK_DEVICE_LINES = r"virtio block device at .*\nsector \d+ holds: .*\nrefused sector .*\n"


def main():
    arguments = sys.argv[1:]
    no_disk = "--no-disk" in arguments
    environment = dict(os.environ)
    if no_disk:
        arguments.remove("--no-disk")
        environment[RUNNER_VARIABLE] = RUNNER_WITHOUT_DISK
    command = ["cargo", "run", "--features", "boot-test", *arguments]
    # -icount ties guest time to executed instructions, so the processes exit before the first
    # timer tick on any host, however slow.
    # -m is not QEMU's default 128M, so the kernel must read the RAM size from the device tree.
    command += ["--", "-icount", "shift=10", "-m", "256M"]
    process = subprocess.Popen(
        command,
        cwd=ROOT,
        env=environment,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
    )
    # `cargo run` replaces itself with QEMU, so killing the process kills QEMU.
    try:
        output, _ = process.communicate(timeout=TIMEOUT_SECONDS)
    except subprocess.TimeoutExpired:
        process.kill()
        output, _ = process.communicate()
        return fail(f"no power-off after {TIMEOUT_SECONDS} s", output)

    # Addresses depend on the size of the kernel image.
    masked = re.sub(r"0x[0-9a-f]+", "0x?", output)
    expected = EXPECTED.read_text()
    if no_disk:
        expected, count = re.subn(BLOCK_DEVICE_LINES, NO_DISK_LINE, expected)
        if count != 1:
            return fail(f"{EXPECTED.name} does not hold the block device's lines", output)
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
