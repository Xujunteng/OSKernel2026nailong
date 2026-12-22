#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Boot the same kernel and one synthetic, read-only guest on both clocks.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir -p "$tmp/root/musl"
"${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}" -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
    -Wl,-z,noseparate-code,-z,max-page-size=16384,-Ttext-segment=0x120000000 \
    tests/fixtures/b_la_rtc.c -o "$tmp/root/musl/busybox"
echo 'synthetic RTC probe' > "$tmp/root/musl/clock_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
for pass in 1 2 3; do
    for mode in contest default; do
        echo "LA RTC $mode boot $pass"
        case "$mode" in
            contest) set -- -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm ;;
            default) set -- -rtc base=utc ;;
        esac
        timeout 60 sh scripts/qemu-la.sh \
            -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" \
            -device virtio-blk-pci,drive=d0 "$@" > "$tmp/log" 2>&1 || {
            cat "$tmp/log"
            exit 1
        }
        cat "$tmp/log"
        grep -Fxq 'LA RTC subsecond, rollover and wall steps passed' "$tmp/log"
        grep -Fq '[contest] finished /musl/clock_testcode.sh: exit 0' "$tmp/log"
        grep -Fq '[contest] finished all 1 scripts' "$tmp/log"
    done
done
