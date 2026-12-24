#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Usage: sh scripts/test-b-vm-reap.sh [rv|la|both] [--build-only]
# The default runs both disk-suite kernels on separate synthetic read-only disks.
set -eu
cd "$(dirname "$0")/.."
target=both
build_only=0
for arg in "$@"; do
    case "$arg" in
        rv|la|both) target=$arg ;;
        --build-only) build_only=1 ;;
        *) echo "usage: $0 [rv|la|both] [--build-only]" >&2; exit 2 ;;
    esac
done

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT

probe() {
    arch=$1
    dir="$tmp/$arch"
    mkdir -p "$dir/root"
    case "$arch" in
        rv)
            label=RV
            cc="${RV_CC:-riscv64-linux-gnu-gcc}"
            set -- -msmall-data-limit=0 -mno-relax \
                -Wl,-z,noseparate-code,-z,max-page-size=4096,-Ttext-segment=0x10000
            ;;
        la)
            label=LA
            cc="${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}"
            set -- -Wl,-z,noseparate-code,-z,max-page-size=16384,-Ttext-segment=0x120000000
            ;;
    esac
    "$cc" -O2 -ffreestanding -fno-stack-protector -nostdlib -static "$@" \
        tests/fixtures/b_vm_reap.c -o "$dir/root/busybox"
    echo "$label virtual memory guest compiled"
    if [ "$build_only" = 1 ]; then return 0; fi

    echo 'synthetic virtual memory probe' > "$dir/root/memory_testcode.sh"
    truncate -s 16M "$dir/probe.img"
    mke2fs -F -q -t ext4 -b 4096 -d "$dir/root" "$dir/probe.img"
    drive="file=$dir/probe.img,format=raw,if=none,id=d0,readonly=on"
    if [ "$arch" = rv ]; then
        set -- scripts/qemu.sh -m 1G -nic none -drive "$drive" \
            -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0
    else
        # qemu-la.sh already supplies -nic none.
        set -- scripts/qemu-la.sh -drive "$drive" \
            -device virtio-blk-pci,drive=d0,disable-legacy=on
    fi
    timeout 35 sh "$@" > "$dir/log" 2>&1 || {
        cat "$dir/log"
        exit 1
    }
    tr -d '\r' < "$dir/log" > "$dir/serial"
    cat "$dir/serial"
    grep -Fxq "$label worker outlived leader" "$dir/serial"
    for check in 'heap guard' 'leader exit' 'concurrent workers' 'delayed wait' 'guarded stacks' 'sparse fork' 'cgroup accounting'; do
        grep -Fxq "$label $check passed" "$dir/serial"
    done
    if [ "$arch" = la ]; then
        grep -Fxq 'LA parked COW and shared file passed' "$dir/serial"
        grep -Fxq 'LA parked truncate passed' "$dir/serial"
        grep -Fxq 'LA high anonymous mapping passed' "$dir/serial"
    else
        grep -Fxq 'RV file mapping lifetime passed' "$dir/serial"
        grep -Fxq 'RV file buffers passed' "$dir/serial"
        grep -Fxq 'RV thread state passed' "$dir/serial"
        grep -Fxq 'RV private stores passed' "$dir/serial"
        grep -Fxq 'RV wide private mapping passed' "$dir/serial"
        grep -Fxq 'RV private discard passed' "$dir/serial"
    fi
    grep -Fxq '[contest] finished /memory_testcode.sh: exit 0' "$dir/serial"
}

case "$target" in
    both) probe rv; probe la ;;
    *) probe "$target" ;;
esac
