#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
"${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}" -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
    -Wl,-z,noseparate-code,-z,max-page-size=16384,-Ttext-segment=0x120000000 \
    tests/fixtures/a_la_waits.c -o "$tmp/root/busybox"
echo 'synthetic wait probe' > "$tmp/root/waits_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
timeout 15 sh scripts/qemu-la.sh \
    -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" \
    -device virtio-blk-pci,drive=d0,disable-legacy=on > "$tmp/log" 2>&1 || {
    cat "$tmp/log"
    exit 1
}
cat "$tmp/log"
grep -Fxq 'LA busy peer and idle wake passed' "$tmp/log"
grep -Fxq 'LA fd wait returns passed' "$tmp/log"
grep -Fxq 'LA wait checks passed' "$tmp/log"
grep -Fq '[contest] finished /waits_testcode.sh: exit 0' "$tmp/log"
