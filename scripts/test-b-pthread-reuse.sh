#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# Independent regression, after make -j2 official-rv official-la.
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root"
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
src="$PWD/tests/fixtures/b_pthread_reuse.c"
success='128 joins, per-thread errno, TLS, shared memory and zero reuse passed'
if [ "${1:-}" = --waiters ]; then
    shift
    src="$PWD/tests/fixtures/b_futex_quiet.c"
    success='futex requeue, timed peer, signals, slot reuse and shared waits passed'
fi
if [ "$#" -eq 0 ]; then set -- rv la; fi
for arch in "$@"; do
    case "$arch" in
        rv)
            cc=${RV_CC:-riscv64-linux-gnu-gcc}
            "$cc" -O2 -static -pthread -Wl,-z,max-page-size=4096 "$src" -o "$tmp/root/busybox"
            set -- scripts/qemu.sh -m 1G -nic none -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0
            ;;
        la)
            cc=${LA_JITTER_CC:-loongarch64-linux-gnu-gcc}
            # The cross compiler need not have pthread headers or a sysroot.
            # Build the checked-in musl sources in a private temporary tree.
            musl="$PWD/third_party/la-musl"
            archive="$musl/musl-1.2.5.tar.gz"
            hash=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
            echo "$hash  $archive" | sha256sum -c -
            mkdir "$tmp/libc"
            (
                cd "$tmp/libc"
                tar --strip-components=1 -xf "$archive"
                for f in linux-scheduler.patch linux-clone.patch main-textrel.patch ../musl-message.patch; do
                    patch -p1 --fuzz=0 < "$musl/$f"
                done
                export CC="$cc" CFLAGS='-Os -march=loongarch64 -mabi=lp64d' AR=ar RANLIB=ranlib
                ./configure --target=loongarch64-linux-musl --disable-shared --disable-gcc-wrapper
                make -j2 -s lib/libc.a lib/crt1.o lib/crti.o lib/crtn.o
                "$cc" -O2 -static -nostdlib -nostdinc -isystem arch/loongarch64 -isystem arch/generic \
                    -isystem obj/include -isystem include -Wl,-z,max-page-size=16384,-Ttext-segment=0x120000000 \
                    lib/crt1.o lib/crti.o "$src" lib/libc.a -lgcc lib/crtn.o -o "$tmp/root/busybox"
            )
            set -- scripts/qemu-la.sh -device virtio-blk-pci,drive=d0,disable-legacy=on
            ;;
        *) echo 'Expected rv or la' >&2; exit 2 ;;
    esac
    truncate -s 16M "$tmp/$arch.img"
    mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/$arch.img"
    for mode in contest default; do
        echo "$arch $(basename "$src") $mode"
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
        grep -Fxq "$success" "$tmp/serial"
        if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
    done
done
