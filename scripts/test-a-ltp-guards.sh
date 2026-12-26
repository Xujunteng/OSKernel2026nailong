#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Run after make -j2 official-rv official-la, with the default budgets.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
if [ "$#" -eq 0 ]; then set -- rv la; fi
for arch in "$@"; do
    case "$arch" in
    rv) cc=${RV_CC:-riscv64-linux-gnu-gcc}
        flags='-msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096,-Ttext-segment=0x10000'
        set -- scripts/qemu.sh -m 1G -nic none -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 ;;
    la) cc=${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}
        flags='-Wl,-z,max-page-size=16384,-Ttext-segment=0x120000000'
        set -- scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on ;;
    *) exit 2 ;;
    esac
    for mode in FORK_BATCH PERIODIC SPIN RATE ALARMS SUSPEND SIGWAIT; do
        echo "$arch $mode"
        src=a_ltp_guard
        if [ "$mode" = RATE ]; then src=a_posix_rate; fi
        if [ "$mode" = ALARMS ]; then src=a_alarm_clocks; fi
        "$cc" -O2 -ffreestanding -fno-stack-protector -nostdlib -static $flags \
            -Wl,-z,noseparate-code "-D$mode" "tests/fixtures/$src.c" -o "$tmp/root/busybox"
        echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
        truncate -s 16M "$tmp/$mode.img"
        mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/$mode.img"
        # 仅对两个信号等待探针传入指令时钟参数，保持原有探针的时钟不变。
        clock_args=
        if [ "$mode" = SUSPEND ] || [ "$mode" = SIGWAIT ]; then
            clock_args='-icount shift=1,align=off,sleep=off -rtc base=utc,clock=vm'
        fi
        timeout 15 sh "$@" $clock_args -drive "file=$tmp/$mode.img,format=raw,if=none,id=d0,readonly=on" >"$tmp/log" 2>&1 || {
            cat "$tmp/log"
            exit 1
        }
        tr -d '\r' < "$tmp/log" > "$tmp/serial"
        cat "$tmp/serial"
        grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
        if [ "$mode" = ALARMS ]; then
            grep -Fq 'alarm clocks and TAI passed' "$tmp/serial"
        elif [ "$mode" = RATE ]; then
            grep -Fq 'POSIX timer rate passed' "$tmp/serial"
        else
            grep -Fq 'job guard passed' "$tmp/serial"
        fi
        if [ "$mode" = SPIN ] || [ "$mode" = SUSPEND ] || [ "$mode" = SIGWAIT ]; then
            grep -Fq '[ltp-budget] expired pid=' "$tmp/serial"
        elif grep -Fq '[ltp-budget] expired pid=' "$tmp/serial"; then
            exit 1
        fi
    done
done
