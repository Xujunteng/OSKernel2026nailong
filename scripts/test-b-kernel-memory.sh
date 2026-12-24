#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# 默认验证 official-rv 的填充与复制。传入 la 时验证 official-la 的填充与复制。
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
arch=${1:-rv}
case "$arch" in
    rv)
        cc=${RV_CC:-riscv64-linux-gnu-gcc}
        elf=${KERNEL:-kernel-rv}
        flags='-msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096,-Ttext-segment=0x10000'
        set -- scripts/qemu.sh -m 1G -nic none -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0
        ;;
    la)
        cc=${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}
        elf=${KERNEL_LA:-kernel-la}
        flags='-Wl,-z,max-page-size=16384,-Ttext-segment=0x120000000'
        set -- scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on
        ;;
    *) echo "usage: $0 [rv|la]" >&2; exit 2 ;;
esac
python3 scripts/b-memory-elf.py "$elf" "$arch" "$tmp/target.s"
"$cc" -O2 -fno-builtin -ffreestanding -fno-stack-protector -nostdlib -static $flags \
    -Wl,-z,noseparate-code tests/fixtures/b_kernel_memory.c "$tmp/target.s" -o "$tmp/root/busybox"
truncate -s 16M "$tmp/target.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/target.img"
chmod 444 "$tmp/target.img"
for mode in contest default; do
    echo "$arch kernel memory $mode"
    case "$mode" in
        contest) clock='-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm' ;;
        default) clock='-rtc base=utc' ;;
    esac
    (
        if [ "$mode" = contest ]; then export SBI=default; fi
        timeout 45 sh "$@" -drive "file=$tmp/target.img,format=raw,if=none,id=d0,readonly=on" $clock
    ) >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if [ "$arch" = rv ]; then
        grep -Fxq "RV kernel fill 13500 bounds and return values passed" "$tmp/serial"
        grep -Fxq "RV kernel copy 25920 bounds and return values passed" "$tmp/serial"
    else
        grep -Fxq "LA kernel fill 13500 bounds and return values passed" "$tmp/serial"
        grep -Fxq "LA kernel fill 10800 additional alignments passed" "$tmp/serial"
        grep -Fxq "LA kernel copy 86400 bounds and return values passed" "$tmp/serial"
    fi
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
