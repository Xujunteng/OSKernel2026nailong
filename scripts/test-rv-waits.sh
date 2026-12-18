#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Use the same guest and assertions as test-la-waits.sh.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
"${RV_CC:-riscv64-linux-gnu-gcc}" -O2 -ffreestanding -fno-stack-protector \
    -msmall-data-limit=0 -mno-relax -nostdlib -static \
    -Wl,-z,noseparate-code,-z,max-page-size=4096,-Ttext-segment=0x10000 \
    tests/fixtures/a_la_waits.c -o "$tmp/root/busybox"
echo 'synthetic wait probe' > "$tmp/root/waits_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
timeout 15 sh scripts/qemu.sh -m 1G -nic none \
    -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" \
    -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 > "$tmp/log" 2>&1 || {
    cat "$tmp/log"
    exit 1
}
cat "$tmp/log"
tr -d '\r' < "$tmp/log" | grep -Fxq 'RV busy peer and idle wake passed'
tr -d '\r' < "$tmp/log" | grep -Fxq 'RV wait checks passed'
grep -Fq '[contest] finished /waits_testcode.sh: exit 0' "$tmp/log"
