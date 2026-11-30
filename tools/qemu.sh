#!/bin/sh
# Cargo's runner: boots the kernel given as the first argument in QEMU, with the disk image that
# build.rs wrote, whose path cargo passes in DISK_IMAGE. The other arguments go to QEMU.
# MRET_DISK names another image, or is `none` to boot without a disk.
set -eu

kernel=$1
shift
disk=${MRET_DISK:-${DISK_IMAGE:?run the kernel with cargo run, or set MRET_DISK}}

set -- -kernel "$kernel" "$@"
if [ "$disk" != none ]; then
    # QEMU splits the option on commas, and reads two of them as one that belongs to the path.
    escaped=$(printf '%s' "$disk" | sed 's/,/,,/g')
    set -- -drive "file=$escaped,if=none,format=raw,readonly=on,id=disk" \
        -device virtio-blk-device,drive=disk "$@"
fi
exec qemu-system-riscv64 -machine virt,aclint=on -bios none -nographic \
    -global virtio-mmio.force-legacy=false "$@"
