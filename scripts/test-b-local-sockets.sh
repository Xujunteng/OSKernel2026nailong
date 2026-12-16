#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Usage: sh scripts/test-b-local-sockets.sh [rv|la|both] [--build-only] [--musl]
# The default runs both disk-suite kernels on separate synthetic read-only disks.
set -eu
cd "$(dirname "$0")/.."
target=both
build_only=0
# --musl additionally runs the LP64 wrappers from the matching make all build.
musl=0
for arg in "$@"; do
    case "$arg" in
        rv|la|both) target=$arg ;;
        --build-only) build_only=1 ;;
        --musl) musl=1 ;;
        *) echo "usage: $0 [rv|la|both] [--build-only] [--musl]" >&2; exit 2 ;;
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
            interp=/lib/ld-musl-riscv64.so.1
            kernel=${KERNEL:-kernel-rv}
            cc="${RV_CC:-riscv64-linux-gnu-gcc}"
            set -- -msmall-data-limit=0 -mno-relax \
                -Wl,-z,noseparate-code,-z,max-page-size=4096,-Ttext-segment=0x10000
            ;;
        la)
            label=LA
            interp=/lib64/ld-musl-loongarch-lp64d.so.1
            kernel=${KERNEL_LA:-kernel-la}
            cc="${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}"
            set -- -Wl,-z,noseparate-code,-z,max-page-size=16384,-Ttext-segment=0x120000000
            ;;
    esac
    if [ "$musl" = 1 ]; then
        mkdir -p "$dir/root/lib" "$dir/root/lib64"
        # Cargo may have several outputs, including stale loaders from lint.
        python3 - "$arch" "$kernel" "$dir/root$interp" <<'PYTHON'
from pathlib import Path
import sys

arch, kernel, dest = sys.argv[1:]
image = Path(kernel).read_bytes()
for loader in Path("target/official-" + arch).glob("*/release/build/*/out/" + Path(dest).name):
    data = loader.read_bytes()
    if data and data in image:
        Path(dest).write_bytes(data)
        break
else:
    raise SystemExit(f"No matching musl loader in target/official-{arch}. Run make all first.")
PYTHON
        chmod 755 "$dir/root$interp"
        cp "$dir/root$interp" "$dir/root/lib/libc.so"
        set -- "$@" -DMUSL_MESSAGES -fPIE -pie "-Wl,-z,now,--dynamic-linker=$interp" -L"$dir/root/lib" -lc
    else
        set -- "$@" -static
    fi
    "$cc" -O2 -ffreestanding -fno-stack-protector -nostdlib tests/fixtures/b_local_socket.c \
        "$@" -o "$dir/root/busybox"
    echo "$label local socket guest compiled"
    if [ "$build_only" = 1 ]; then return 0; fi

    echo 'synthetic local socket probe' > "$dir/root/sockets_testcode.sh"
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
    timeout 15 sh "$@" > "$dir/log" 2>&1 || {
        cat "$dir/log"
        exit 1
    }
    tr -d '\r' < "$dir/log" > "$dir/serial"
    cat "$dir/serial"
    if [ "$musl" = 1 ]; then
        grep -Fxq "$label dynamic musl guarded messages passed" "$dir/serial"
    fi
    for check in 'checked message copies and TCP errors' 'UDP loopback groups' 'UNIX DGRAM' 'UNIX SEQPACKET' \
        'UNIX STREAM sendmsg/recvmsg' 'UNIX DGRAM sendmsg/recvmsg' 'UNIX DGRAM sendmmsg/recvmmsg' 'local socket checks'; do
        grep -Fxq "$label $check passed" "$dir/serial"
    done
    grep -Fxq '[contest] finished /sockets_testcode.sh: exit 0' "$dir/serial"
}

case "$target" in
    both) probe rv; probe la ;;
    *) probe "$target" ;;
esac
