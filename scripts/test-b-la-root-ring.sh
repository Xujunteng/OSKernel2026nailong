#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# 在 make official-la 后运行。只用自建测试盘，检查用户断言和内核完成标志。
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
printf 'synthetic supervisor\n' >"$tmp/root/ltp_testcode.sh"
"${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}" -O2 -ffreestanding -fno-stack-protector \
    -nostdlib -static -Wl,-z,noseparate-code,-z,max-page-size=16384,-Ttext-segment=0x120000000 \
    tests/fixtures/b_la_root_ring.c -o "$tmp/root/busybox"
truncate -s 16M "$tmp/root.img"
mke2fs -q -F -t ext4 -b 4096 -d "$tmp/root" "$tmp/root.img"
for mode in default virtual; do
    case "$mode" in
        default) set -- -rtc base=utc ;;
        virtual) set -- -icount shift=1,align=off,sleep=off -rtc base=utc,clock=vm ;;
    esac
    echo "LA root ring $mode"
    timeout 90 sh scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on \
        -drive "file=$tmp/root.img,format=raw,if=none,id=d0,readonly=on" "$@" \
        >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fq 'LA ring: 31 private mappings passed' "$tmp/serial"
    grep -Fq 'LA ring: 67 peers and eviction passed' "$tmp/serial"
    grep -Fq 'LA ring: fd and process slot reuse passed' "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
