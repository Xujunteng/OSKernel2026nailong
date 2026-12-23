#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Run with the official LA kernel on a separate synthetic disk.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
"${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}" -O2 -ffreestanding \
    -fno-stack-protector -nostdlib -static \
    -Wl,-z,max-page-size=16384,-Ttext-segment=0x120000000,-z,noseparate-code \
    tests/fixtures/b_la_device_io.c -o "$tmp/root/busybox"
echo 'synthetic supervisor' >"$tmp/root/ltp_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
for mode in contest default; do
    echo "LA device I/O $mode"
    case "$mode" in
        contest) set -- -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm ;;
        default) set -- -rtc base=utc ;;
    esac
    timeout 45 sh scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on \
        -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" "$@" \
        >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' <"$tmp/log" >"$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq 'LA device I/O and shared RAM offsets passed' "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
