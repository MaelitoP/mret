#!/usr/bin/env python3
"""Boots the kernel in QEMU and checks its console output and exit code.

Usage: tests/boot.py [--harts N] [--no-aclint] [--no-disk | --no-filesystem | --fault NAME] [cargo run options, such as --release]

With --harts N, QEMU runs N harts instead of one: each hart but the first must say that it reached
the kernel, in order, up to the MAX_HARTS the kernel has stacks for, and one of the harts must
take a process while another hart runs one. When that happens depends on the host, so those
lines are counted and left out of the comparison. A hart that a fork woke and one whose tick came
print the same line: this shows a takeover, not that the wake-up works.

With --no-aclint, QEMU's machine has a CLINT and no ACLINT: the harts must start all the same,
and with several the kernel must say that an idle hart waits for its tick.

With --no-disk, QEMU runs without the disk: the kernel must say so in place of the block device's
lines and of everything after them, since it has no program to run. With --no-filesystem, the disk
is as large but holds only zeroes: the kernel must say so in place of the filesystem's lines, and
that it has no program to run in place of the processes' lines.

With --fault NAME, the kernel is built to fault on purpose (the Cargo feature fault-NAME) and must
panic: the output must be the usual one up to the place of the fault, then the panic of FAULTS, and
the exit code must be the failure one. kernel-stack-overflow is the only NAME: hart 0 overflows its
kernel stack once the kernel's address space is on.

When the shell prompts, the script types COMMANDS, then KEY_AND_EXIT: with several harts, only once
a hart has taken a process over.
"""

import difflib
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import threading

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
# hart::MAX_HARTS in src/hart.rs.
MAX_HARTS = 8
HART_LINES = r"(?m)(?:^hart \d+ running in S-mode\n)+"
NO_SSWI_LINE = "no riscv,aclint-sswi: an idle hart waits for its tick\n"
# The line of a hart that leaves its idle loop with a process. Hart 0 prints the first one, at
# boot, at a known place. With several harts, a hart prints another whenever a fork wakes it, or
# its tick comes, while a process is ready, which the program `harts` makes sure of.
TAKEOVER_LINE = r"(?m)^hart \d+ runs process \d+\n"
# What the kernel prints last before it faults, and everything after it.
LINES_AFTER_KERNEL_SPACE = r"(?ms)(^kernel address space on [^\n]*\n).*"
# The panic each fault must end in, after masking.
FAULTS = {
    "kernel-stack-overflow": "panicked at src/trap.rs:?:?:\n"
    "unhandled trap on hart 0: store page fault (scause 0x?) at sepc 0xffffff?, "
    "stval 0xffffff?, in the guard page of its kernel stack\n",
}
PROMPT = "\n> "
# An empty line, and Enter as a terminal sends it.
COMMANDS = "\nsecond\rmissing\nfaults\nfork\nharts\n"
# The key that ends `harts`.
KEY_AND_EXIT = "\nexit\n"


def main():
    arguments = sys.argv[1:]
    harts = 1
    if "--harts" in arguments:
        index = arguments.index("--harts")
        value = arguments[index + 1 : index + 2]
        if not value or not value[0].isdecimal() or int(value[0]) == 0:
            return fail("--harts takes a number of harts", "")
        harts = int(value[0])
        del arguments[index : index + 2]
    hart_lines = ""
    # After the runner's own -machine option, which QEMU merges it with.
    machine = []
    if "--no-aclint" in arguments:
        arguments.remove("--no-aclint")
        machine = ["-machine", "aclint=off"]
        if harts > 1:
            hart_lines = NO_SSWI_LINE
    if harts > MAX_HARTS:
        hart_lines += f"{harts} harts, of which only {MAX_HARTS} have stacks\n"
    for hart in range(1, min(harts, MAX_HARTS)):
        hart_lines += f"hart {hart} running in S-mode\n"
    expected = replace(EXPECTED.read_text(), HART_LINES, hart_lines)
    exclusive_options = {"--no-disk", "--no-filesystem", "--fault"}.intersection(arguments)
    if len(exclusive_options) > 1:
        return fail(f"{' and '.join(sorted(exclusive_options))} exclude each other", "")
    if "--fault" in arguments:
        index = arguments.index("--fault")
        value = arguments[index + 1 : index + 2]
        if not value or value[0] not in FAULTS:
            return fail(f"--fault takes one of: {', '.join(FAULTS)}", "")
        name = value[0]
        del arguments[index : index + 2]
        expected = replace(expected, LINES_AFTER_KERNEL_SPACE, r"\g<1>" + FAULTS[name])
        return boot(arguments, harts, machine, None, expected, False, name)
    if "--no-disk" in arguments:
        arguments.remove("--no-disk")
        expected = replace(expected, LINES_FROM_BLOCK_DEVICE, NO_DISK_LINES)
        return boot(arguments, harts, machine, "none", expected, False, None)
    if "--no-filesystem" in arguments:
        arguments.remove("--no-filesystem")
        expected = replace(expected, FILESYSTEM_LINES, NO_FILESYSTEM_LINE)
        expected = replace(expected, LINES_FROM_PROCESSES, NO_PROGRAM_LINE)
        with tempfile.NamedTemporaryFile() as disk:
            disk.write(bytes(DISK_SIZE))
            disk.flush()
            return boot(arguments, harts, machine, disk.name, expected, False, None)
    return boot(arguments, harts, machine, None, expected, harts > 1, None)


def replace(expected, lines, line):
    expected, count = re.subn(lines, line, expected)
    if count != 1:
        sys.exit(fail(f"{EXPECTED.name} does not hold the lines that {line!r} replaces", ""))
    return expected


def boot(arguments, harts, machine, disk, expected, expects_takeover, fault):
    environment = dict(os.environ)
    environment.pop(DISK_VARIABLE, None)
    if disk is not None:
        environment[DISK_VARIABLE] = disk
    features = "boot-test" if fault is None else f"boot-test,fault-{fault}"
    command = ["cargo", "run", "--features", features, *arguments]
    # -icount ties guest time to executed instructions, so the two processes of the boot exit
    # before the first timer tick switches between them, whatever the host's speed, but for the
    # waits on the disk: see "Boot test" in ARCHITECTURE.md.
    # -m is not QEMU's default 128M, so the kernel must read the RAM size from the device tree.
    command += ["--", "-icount", "shift=7", "-m", "256M", "-smp", str(harts), *machine]
    process = subprocess.Popen(
        command,
        cwd=ROOT,
        env=environment,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
    )
    timed_out = threading.Event()

    # `cargo run` replaces itself with the runner, and the runner with QEMU, so killing the
    # process kills QEMU, which ends the reads of its output.
    def kill():
        timed_out.set()
        process.kill()

    watchdog = threading.Timer(TIMEOUT_SECONDS, kill)
    watchdog.start()
    try:
        with process:
            output = converse(process, expects_takeover)
    finally:
        watchdog.cancel()
    compared = output
    if expects_takeover:
        compared, takeovers = drop_takeovers(output)
        if takeovers == 0:
            return fail("no hart took a process over", output)
    if timed_out.is_set():
        return fail(f"no power-off after {TIMEOUT_SECONDS} s", output)

    # Addresses depend on the size of the kernel image. Those of the upper half of Sv39, where
    # the kernel is, keep their first digits: the expected output says which values they are.
    masked = re.sub(
        r"0x[0-9a-f]+",
        lambda found: "0xffffff?" if int(found[0], 16) >= 0xFFFFFFC000000000 else "0x?",
        compared,
    )
    masked = re.sub(r"(?m)^(panicked at [^:\n]+):\d+:\d+:$", r"\1:?:?:", masked)
    if masked != expected:
        diff = difflib.unified_diff(
            expected.splitlines(keepends=True),
            masked.splitlines(keepends=True),
            "expected",
            "actual",
        )
        reason = f"unexpected console output (exit code {process.returncode})\n"
        return fail(reason + "".join(diff), output)
    exit_code = 0 if fault is None else 1
    if process.returncode != exit_code:
        return fail(f"exit code {process.returncode}, expected {exit_code}", output)
    print("boot test: ok")
    return 0


def drop_takeovers(output):
    """Returns the output without the lines of the harts that took a process over, and how many
    such lines there were. The first line of the kind is hart 0's at boot, and stays."""
    lines = re.findall(TAKEOVER_LINE, output)
    if not lines:
        return output, 0
    head, tail = output.split(lines[0], 1)
    return head + lines[0] + re.sub(TAKEOVER_LINE, "", tail), len(lines) - 1


def converse(process, expects_takeover):
    """Returns the console output, having typed COMMANDS once the shell prompted, then
    KEY_AND_EXIT: at once, or once a hart has taken a process over when one must.

    Not before the prompt: QEMU's UART drops what it received when the kernel sets it up.
    """
    output = read_until(process, "", lambda output: output.endswith(PROMPT))
    if not output.endswith(PROMPT):
        return output
    process.stdin.write(COMMANDS)
    if expects_takeover:
        process.stdin.flush()
        output = read_until(process, output, lambda output: drop_takeovers(output)[1] > 0)
        if drop_takeovers(output)[1] == 0:
            return output
    process.stdin.write(KEY_AND_EXIT)
    process.stdin.flush()
    return output + process.stdout.read()


def read_until(process, output, is_reached):
    """Returns `output` with what the console printed until `is_reached` held, or until its end."""
    while not is_reached(output):
        character = process.stdout.read(1)
        if not character:
            break
        output += character
    return output


def fail(reason, output):
    print(f"boot test: FAILED: {reason}", file=sys.stderr)
    print("--- console output ---", file=sys.stderr)
    print(output, file=sys.stderr, end="")
    return 1


if __name__ == "__main__":
    sys.exit(main())
