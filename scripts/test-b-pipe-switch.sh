#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Independent regression, after make -j2 official-rv official-la.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
fixture=b_pipe_switch
if [ "${1:-}" = --pages ]; then
    fixture=b_pipe_pages
    shift
fi
if [ "$#" -eq 0 ]; then set -- rv la; fi
for arch in "$@"; do
    case "$arch" in
        rv) cc=${RV_CC:-riscv64-linux-gnu-gcc}
            flags='-msmall-data-limit=0 -mno-relax -Wl,-z,max-page-size=4096,-Ttext-segment=0x10000'
            set -- scripts/qemu.sh -m 1G -nic none -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 ;;
        la) cc=${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}
            flags='-Wl,-z,max-page-size=16384,-Ttext-segment=0x120000000'
            set -- scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on ;;
        *) echo 'Expected rv or la' >&2; exit 2 ;;
    esac
    "$cc" -O2 -ffreestanding -fno-stack-protector -nostdlib -static $flags \
        -Wl,-z,noseparate-code "tests/fixtures/$fixture.c" -o "$tmp/root/busybox"
    truncate -s 16M "$tmp/$arch.img"
    mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/$arch.img"
    for mode in contest default; do
        echo "$arch $fixture $mode"
        case "$mode" in
            contest) clock='-icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm' ;;
            default) clock='-rtc base=utc' ;;
        esac
        (
            if [ "$mode" = contest ]; then export SBI=default; fi
            timeout 45 sh "$@" -drive "file=$tmp/$arch.img,format=raw,if=none,id=d0,readonly=on" $clock
        ) >"$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
        tr -d '\r' < "$tmp/log" > "$tmp/serial"
        cat "$tmp/serial"
        grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
        grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
        if [ "$fixture" = b_pipe_pages ]; then
            grep -Fq '15 pipe reads with guard bytes passed' "$tmp/serial"
            grep -Fq 'full-page EINTR, short prefix and EOF passed' "$tmp/serial"
            grep -Fq 'pipe protection and retry passed' "$tmp/serial"
        else
            for marker in 'atomicity, nonblocking, EOF and EPIPE' 'signal and retry' \
                'root eviction and cleanup' 'isolation and remap checks'; do
                grep -Fq " pipe $marker passed" "$tmp/serial"
            done
            if [ "$arch" = rv ]; then
                grep -Fq 'RV pipe mixed readers, shared fds and timeout passed' "$tmp/serial"
            fi
        fi
        if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
    done
done
