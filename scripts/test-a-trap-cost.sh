#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Trap cost and signal action fixture. Shares the standalone guest ABI and boot flags
# with test-a-ltp-guards.sh. Run after make -j2 official-rv official-la.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
case ${PROBE:-trap} in
    lsx) source=a_la_lsx.c; marker='LA LSX signal checks passed'
        if [ "$#" -eq 0 ]; then set -- la; fi
        [ "$*" = la ] || { echo "LSX requires la" >&2; exit 2; } ;;
    trap) source=a_trap_cost.c; marker='trap checks passed' ;;
    resident) source=a_resident.c; marker='resident checks passed' ;;
    fork-image) source=a_fork_image.c; marker='fork image checks passed' ;;
    inodes) source=a_inode_space.c; marker='inode space checks passed' ;;
    unlink) source=b_unlink_window.c; marker='unlink window checks passed' ;;
    fileset) source=a_fileset.c; marker='large fileset checks passed' ;;
    fifo) source=a_fifo_load.c; marker='FIFO checks passed' ;;
    *) echo 'Expected PROBE=lsx, trap, resident, fork-image, inodes, unlink, fileset or fifo' >&2; exit 2 ;;
esac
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
    echo "$arch syscall timings"
    "$cc" -O2 -ffreestanding -fno-stack-protector -nostdlib -static $flags \
        -Wl,-z,noseparate-code "tests/fixtures/$source" -o "$tmp/root/busybox"
    echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
    truncate -s 16M "$tmp/$arch.img"
    mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/$arch.img"
    timeout 15 sh "$@" -drive "file=$tmp/$arch.img,format=raw,if=none,id=d0,readonly=on" >"$tmp/log" 2>&1 || {
        cat "$tmp/log"
        exit 1
    }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fq "$marker" "$tmp/serial"
    if [ "${PROBE:-trap}" = trap ]; then
        grep -Fq 'memory device permissions and inherited dups passed' "$tmp/serial"
    fi
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if grep -Eiq 'panic|^failed ' "$tmp/serial"; then exit 1; fi
    if grep -Fq '[ltp-budget] expired pid=' "$tmp/serial"; then
        exit 1
    fi
done
