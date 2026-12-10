#!/usr/bin/env python3
"""Boots the kernel of the feature `benchmark` in QEMU and compares what its operations cost, in
instructions, with the committed baseline.

Usage: tests/benchmark.py [--update] [--release]

The kernel and its program print one line per measurement, `benchmark NAME SIZE INSTRUCTIONS`, and
the kernel powers off.
The counts must be those of tests/benchmark.debug.expected, or of tests/benchmark.release.expected
with --release, to the instruction: QEMU counts instructions under -icount, so the same kernel
gives the same counts. A count of OVERCOUNTS may also be that much above its baseline. And an
operation measured at a SIZE other than 1 must also be measured at
twice or at half that SIZE, and must not cost more than MAX_GROWTH times as much at the larger,
whatever the baseline says.

With --update, the baseline is rewritten with the counts of this run instead of compared with
them, unless the growth check fails or the run lacks a measurement of the baseline: to drop one,
delete its line from the baseline first.
"""

import difflib
import os
import pathlib
import subprocess
import sys

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
# Read by the runner, tools/qemu.sh.
DISK_VARIABLE = "MRET_DISK"
PREFIX = "benchmark "
# A cost per item that does not depend on the size gives at most 2; the rest is margin.
MAX_GROWTH = 2.1
# What a QEMU before 11.1.3, as CI's 10.2, counts above the baseline. It counts an `ecall`, which
# does not retire, and it counts twice the instructions that follow a `wfi` in its translation
# block: the kernel's `wfi` is followed by a call, 2 instructions, and a disk read sleeps once per
# sector. The table is two sectors.
OVERCOUNTS = {"filesystem_find": 4, "block_read_sector": 2, "system_call_yield": 1}


def main():
    options = set(sys.argv[1:])
    if not options <= {"--update", "--release"}:
        return fail("usage: tests/benchmark.py [--update] [--release]", "")
    profile = "release" if "--release" in options else "debug"
    baseline = ROOT / "tests" / f"benchmark.{profile}.expected"
    environment = dict(os.environ)
    environment.pop(DISK_VARIABLE, None)
    command = ["cargo", "run", "--features", "boot-test,benchmark"]
    if profile == "release":
        command.append("--release")
    # One hart: under -icount the counter holds the instructions of every hart.
    command += ["--", "-icount", "shift=7", "-m", "256M", "-smp", "1"]
    try:
        # `cargo run` replaces itself with the runner, and the runner with QEMU, so the kill at
        # the timeout kills QEMU.
        completed = subprocess.run(
            command,
            cwd=ROOT,
            env=environment,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            text=True,
            errors="replace",
            timeout=TIMEOUT_SECONDS,
        )
    except subprocess.TimeoutExpired as expired:
        output = expired.stdout or ""
        if isinstance(output, bytes):
            output = output.decode(errors="replace")
        return fail(f"no power-off after {TIMEOUT_SECONDS} s", output)
    output = completed.stdout
    if completed.returncode != 0:
        return fail(f"exit code {completed.returncode}", output)
    lines = [line for line in output.splitlines(keepends=True) if line.startswith(PREFIX)]
    if not lines:
        return fail("the kernel measured nothing", output)
    counts, problems = parse(lines)
    problems += growth_problems(counts)
    expected = baseline.read_text().splitlines(keepends=True) if baseline.exists() else []
    if update := "--update" in options:
        problems += [
            f"{name} at {size} is in the baseline and was not measured"
            for name, size in parse(expected)[0]
            if (name, size) not in counts
        ]
        if not problems:
            baseline.write_text("".join(lines))
            print(f"benchmark test: wrote {baseline.relative_to(ROOT)}")
    else:
        if not matches(counts, parse(expected)[0]):
            diff = difflib.unified_diff(expected, lines, baseline.name, "measured")
            problems.append(
                "the counts are not the baseline's (tests/benchmark.py --update rewrites it, if "
                "the change is meant)\n" + "".join(diff).rstrip("\n")
            )
    if problems:
        return fail("\n".join(problems), output)
    if not update:
        print("benchmark test: ok")
    return 0


def parse(lines):
    """Returns the instructions of each (name, size), in the order of the lines, and one sentence
    per line that is not a measurement."""
    counts = {}
    problems = []
    for line in lines:
        fields = line.removeprefix(PREFIX).split()
        if len(fields) != 3 or not fields[1].isdecimal() or not fields[2].isdecimal():
            problems.append(f"not a measurement: {line.rstrip()}")
            continue
        counts[fields[0], int(fields[1])] = int(fields[2])
    return counts, problems


def matches(counts, expected):
    """Whether the measurements are the expected ones, in the same order, each count the expected
    one or that plus the overcount of its operation."""
    return list(counts) == list(expected) and all(
        instructions - expected[name, size] in (0, OVERCOUNTS.get(name, 0))
        for (name, size), instructions in counts.items()
    )


def growth_problems(counts):
    """Returns one sentence per operation that costs more than MAX_GROWTH times as much at twice
    a size as at that size, and per operation measured at a size, other than 1, that has no such
    pair."""
    problems = []
    for (name, size), instructions in counts.items():
        doubled = counts.get((name, 2 * size))
        if doubled is None:
            if size != 1 and (size % 2 or (name, size // 2) not in counts):
                problems.append(f"{name} is measured at {size} and not at {2 * size}")
        elif doubled > MAX_GROWTH * instructions:
            problems.append(
                f"{name} costs {instructions} instructions at {size} and {doubled} at {2 * size}: "
                f"{doubled / instructions:.2f} times as much, above {MAX_GROWTH}"
            )
    return problems


def fail(reason, output):
    print(f"benchmark test: FAILED: {reason}", file=sys.stderr)
    print("--- console output ---", file=sys.stderr)
    print(output, file=sys.stderr, end="")
    return 1


if __name__ == "__main__":
    sys.exit(main())
