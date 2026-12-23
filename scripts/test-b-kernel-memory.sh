#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# RV64 内核内存原语回归。先构建 official-rv。
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
cc=${RV_CC:-riscv64-linux-gnu-gcc}
elf=${KERNEL:-kernel-rv}
flags='-msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096,-Ttext-segment=0x10000'
set -- scripts/qemu.sh -m 1G -nic none -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0
python3 scripts/b-memory-elf.py "$elf" "rv" "$tmp/rv.s"
"$cc" -O2 -fno-builtin -ffreestanding -fno-stack-protector -nostdlib -static $flags \
    -Wl,-z,noseparate-code tests/fixtures/b_kernel_memory.c "$tmp/rv.s" -o "$tmp/root/busybox"
truncate -s 16M "$tmp/rv.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/rv.img"
chmod 444 "$tmp/rv.img"
for mode in contest default; do
    echo "rv kernel memory $mode"
    case "$mode" in
        contest) clock='-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm' ;;
        default) clock='-rtc base=utc' ;;
    esac
    (
        if [ "$mode" = contest ]; then export SBI=default; fi
        timeout 45 sh "$@" -drive "file=$tmp/rv.img,format=raw,if=none,id=d0,readonly=on" $clock
    ) >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    grep -Fxq "RV kernel fill 13500 bounds and return values passed" "$tmp/serial"
    grep -Fxq "RV kernel copy 25920 bounds and return values passed" "$tmp/serial"
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
