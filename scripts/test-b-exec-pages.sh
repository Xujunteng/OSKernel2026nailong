#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# RV only. Build the official kernel before running this synthetic probe.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
compile() {
    name=$1
    shift
    "$RV_CC" -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
        -msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096 \
        -Wl,-Ttext-segment=0x10000,-z,noseparate-code "$@" \
        tests/fixtures/b_exec_pages.c -o "$tmp/root/$name"
}
RV_CC=${RV_CC:-riscv64-linux-gnu-gcc}
compile busybox
compile one -DMARK=41
compile two -DMARK=52
compile three -DMARK=63
compile four -DMARK=74
for other in two three four; do
    test "$(stat -c %s "$tmp/root/one")" = "$(stat -c %s "$tmp/root/$other")"
done
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
truncate -s 16M "$tmp/test.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/test.img"
timeout 15 sh scripts/qemu.sh -m 1G -nic none \
    -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
    -drive "file=$tmp/test.img,format=raw,if=none,id=d0,readonly=on" >"$tmp/log" 2>&1 || {
    cat "$tmp/log"
    exit 1
}
tr -d '\r' < "$tmp/log" > "$tmp/serial"
cat "$tmp/serial"
grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
grep -Fxq 'RV exec text and private fork pages verified' "$tmp/serial"
! grep -Fq '[ltp-budget] expired pid=' "$tmp/serial"
