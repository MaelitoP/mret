#!/usr/bin/env python3
"""Boots the kernel in QEMU and checks its console output and exit code.

Usage: tests/boot.py [cargo run options, such as --release]
"""

import difflib
import pathlib
import re
import subprocess
import sys

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
EXPECTED = ROOT / "tests" / "boot.expected"


def main():
    command = ["cargo", "run", "--features", "boot-test", *sys.argv[1:]]
    # -icount ties guest time to executed instructions, so the ticks and the system calls of the
    # user programs, which wait on the timer, come in the same order on any host.
    # -m is not QEMU's default 128M, so the kernel must read the RAM size from the device tree.
    command += ["--", "-icount", "shift=10", "-m", "256M"]
    process = subprocess.Popen(
        command,
        cwd=ROOT,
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
