#!/usr/bin/env python3
"""Fails when the kernel image is larger, or the boot longer, than the committed limits.

Usage: tests/budget.py [--release]

The image is the kernel `cargo build` links, with no feature, and its size the bytes of
IMAGE_SECTIONS, which llvm-size reads: what the image takes in RAM but for the harts' stacks, whose
size is a constant.

The boot is counted in instructions by a kernel of the feature `boot-instructions`, under QEMU's
-icount and on one hart: it prints `boot instructions COUNT` once it has loaded the shell, and
powers off. The count is what the machine ran since its reset.

LIMITS is raised by hand, in the commit that means the growth.
"""

import os
import pathlib
import subprocess
import sys

TIMEOUT_SECONDS = 120
ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "riscv64gc-unknown-none-elf"
# Read by the runner, tools/qemu.sh.
DISK_VARIABLE = "MRET_DISK"
IMAGE_SECTIONS = {".text", ".rodata", ".data", ".bss"}
# Loaded as well, and not counted: its size is a constant of linker.ld.
STACKS_SECTION = ".stacks"
PREFIX = "boot instructions "
# In bytes and in instructions. The boot's count depends on the size of RAM, which -m sets below.
LIMITS = {
    "debug": {"image": 205_000, "boot": 90_500_000},
    "release": {"image": 95_000, "boot": 11_460_000},
}


def main():
    options = set(sys.argv[1:])
    if not options <= {"--release"}:
        return fail("usage: tests/budget.py [--release]", "")
    profile = "release" if "--release" in options else "debug"
    flags = ["--release"] if profile == "release" else []
    limits = LIMITS[profile]
    environment = dict(os.environ)
    environment.pop(DISK_VARIABLE, None)

    built = subprocess.run(["cargo", "build", *flags], cwd=ROOT)
    if built.returncode != 0:
        return fail(f"cargo build: exit code {built.returncode}", "")
    # Before the run, which links its own kernel at the same path.
    image = image_size(ROOT / "target" / TARGET / profile / "mret")

    command = ["cargo", "run", "--features", "boot-test,boot-instructions", *flags]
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
    counts = [line.removeprefix(PREFIX) for line in output.splitlines() if line.startswith(PREFIX)]
    if len(counts) != 1 or not counts[0].isdecimal():
        return fail("the kernel did not print the boot's instructions", output)
    boot = int(counts[0])

    summary = (
        f"image {image} of {limits['image']} bytes, "
        f"boot {boot} of {limits['boot']} instructions"
    )
    problems = []
    if image > limits["image"]:
        problems.append("the image is larger than its limit")
    if boot > limits["boot"]:
        problems.append("the boot is longer than its limit")
    if problems:
        reason = (
            f"{' and '.join(problems)} (LIMITS in tests/budget.py is raised by hand, if the "
            f"growth is meant): {summary}"
        )
        return fail(reason, output)
    print(f"budget test: ok ({summary})")
    return 0


def image_size(kernel):
    """Returns the bytes of IMAGE_SECTIONS in the ELF file `kernel`, as the llvm-size of the
    pinned toolchain's llvm-tools reads them."""
    sysroot = subprocess.run(
        ["rustc", "--print", "sysroot"], cwd=ROOT, stdout=subprocess.PIPE, text=True
    )
    if sysroot.returncode != 0:
        sys.exit(fail(f"rustc --print sysroot: exit code {sysroot.returncode}", ""))
    # The directory between is the host's target.
    found = list(pathlib.Path(sysroot.stdout.strip()).glob("lib/rustlib/*/bin/llvm-size"))
    if len(found) != 1:
        sys.exit(fail("no llvm-size under the sysroot (the component llvm-tools)", ""))
    listed = subprocess.run([found[0], "-A", kernel], stdout=subprocess.PIPE, text=True)
    listing = listed.stdout
    if listed.returncode != 0:
        sys.exit(fail(f"llvm-size: exit code {listed.returncode}", listing))
    sizes = {}
    for line in listing.splitlines():
        fields = line.split()
        if len(fields) != 3 or not fields[1].isdecimal() or not fields[2].isdecimal():
            continue
        name, size, address = fields[0], int(fields[1]), int(fields[2])
        if name in IMAGE_SECTIONS:
            sizes[name] = size
        # llvm-size gives a section that is not loaded the address 0.
        elif address != 0 and name != STACKS_SECTION:
            sys.exit(fail(f"a loaded section that the budget does not count: {name}", listing))
    if set(sizes) != IMAGE_SECTIONS:
        sys.exit(fail(f"llvm-size did not list {', '.join(sorted(IMAGE_SECTIONS))}", listing))
    return sum(sizes.values())


def fail(reason, output):
    print(f"budget test: FAILED: {reason}", file=sys.stderr)
    print("--- console output ---", file=sys.stderr)
    print(output, file=sys.stderr, end="")
    return 1


if __name__ == "__main__":
    sys.exit(main())
