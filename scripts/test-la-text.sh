#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Use a fresh, synthetic disk. No contest image or test binary is modified.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
prefix=${LA_CROSS:-loongarch64-linux-gnu-}
mkdir "$tmp/root"
"${prefix}as" tests/fixtures/a_la_text.S -o "$tmp/text.o"
"${prefix}ld" -static -z noseparate-code -z max-page-size=16384 -Ttext-segment=0x120000000 \
    "$tmp/text.o" -o "$tmp/root/busybox"
# Padding outside PT_LOAD exercises both the large immutable cache and
# the full-size fallback when execve switches back from the small helper.
truncate -s 320K "$tmp/root/busybox"
"${prefix}as" --defsym helper=1 tests/fixtures/a_la_text.S -o "$tmp/short.o"
"${prefix}ld" -static -z noseparate-code -z max-page-size=16384 -Ttext-segment=0x120000000 \
    "$tmp/short.o" -o "$tmp/root/short"
echo 'synthetic launcher probe' > "$tmp/root/text_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
timeout 30 sh scripts/qemu-la.sh \
    -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" \
    -device virtio-blk-pci,drive=d0,disable-legacy=on > "$tmp/log" 2>&1 || {
    cat "$tmp/log"
    exit 1
}
cat "$tmp/log"
grep -Fxq 'helper text=073' "$tmp/log"
grep -Fxq 'execve text=042' "$tmp/log"
grep -Fxq 'parent text=042' "$tmp/log"
grep -Fq '[contest] finished /text_testcode.sh: exit 0' "$tmp/log"
