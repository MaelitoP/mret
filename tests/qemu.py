"""What the test scripts share: how they run a kernel in QEMU, and how they report a failure."""

import os
import pathlib
import subprocess
import sys

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
# Read by the runner, tools/qemu.sh.
DISK_VARIABLE = "MRET_DISK"


def environment(disk=None):
    """Returns the environment of a `cargo run` on the disk image of the build, or on `disk`."""
    environment = dict(os.environ)
    environment.pop(DISK_VARIABLE, None)
    if disk is not None:
        environment[DISK_VARIABLE] = disk
    return environment


def run_on_one_hart(cargo_options):
    """Runs the kernel that `cargo run` builds with `cargo_options`, under -icount, until it
    powers off. Returns its console output, and why the run failed when it did."""
    command = ["cargo", "run", *cargo_options]
    # One hart: under -icount the counter holds the instructions of every hart.
    command += ["--", "-icount", "shift=7", "-m", "256M", "-smp", "1"]
    try:
        # `cargo run` replaces itself with the runner, and the runner with QEMU, so the kill at
        # the timeout kills QEMU.
        completed = subprocess.run(
            command,
            cwd=ROOT,
            env=environment(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=TIMEOUT_SECONDS,
        )
    except subprocess.TimeoutExpired as expired:
        output = expired.stdout or ""
        # Bytes on POSIX, whatever `text` says: https://github.com/python/cpython/issues/87597
        if isinstance(output, bytes):
            output = output.decode(errors="replace")
        return output, f"no power-off after {TIMEOUT_SECONDS} s"
    if completed.returncode != 0:
        return completed.stdout, f"exit code {completed.returncode}"
    return completed.stdout, None


def fail(test, reason, output):
    print(f"{test} test: FAILED: {reason}", file=sys.stderr)
    print("--- console output ---", file=sys.stderr)
    print(output, file=sys.stderr, end="")
    return 1
