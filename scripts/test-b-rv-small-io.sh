#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Run after make official-rv. The guest is separate from the contest image.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
"${RV_CC:-riscv64-linux-gnu-gcc}" -O2 -ffreestanding -fno-stack-protector -nostdlib -static \
    -msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096,-Ttext-segment=0x10000,-z,noseparate-code \
    tests/fixtures/b_rv_small_io.c -o "$tmp/root/busybox"
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
truncate -s 16M "$tmp/probe.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/probe.img"
for mode in contest default; do
    echo "RV small I/O $mode"
    case "$mode" in
        contest) set -- -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm ;;
        default) set -- -rtc base=utc ;;
    esac
    (
        if [ "$mode" = contest ]; then export SBI=default; fi
        timeout 30 sh scripts/qemu.sh -m 1G -nic none \
            -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
            -drive "file=$tmp/probe.img,format=raw,if=none,id=d0,readonly=on" "$@"
    ) >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq 'RV small I/O permissions, mappings and reuse passed' "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
