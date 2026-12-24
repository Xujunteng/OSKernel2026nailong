#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-only
# make official-rv 后运行。独立构建仓库已有的 musl 和压力测试盘。
set -eu
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
mkdir "$tmp/root" "$tmp/libc"
cc=${RV_CC:-riscv64-linux-gnu-gcc}
src="$PWD/tests/fixtures/b_rv_thread_pressure.c"
musl="$PWD/third_party/musl-rv64"
archive="$musl/musl-b76f37fd5625d038141b52184956fb4b7838e9a5.tar.gz"
hash=b65870590770e068c41d6f19d04f65588d52c546360bba78a72d67ac17e62903
echo "$hash  $archive" | sha256sum -c -
(
    cd "$tmp/libc"
    tar --strip-components=1 -xf "$archive"
    for f in clone-arguments.patch epoll-size.patch nice-errno.patch ../musl-message.patch sched-queries.patch; do
        patch -p1 --fuzz=0 < "$musl/$f"
    done
    export CC="$cc" CFLAGS='-Os -march=rv64gc -mabi=lp64d' AR=ar RANLIB=ranlib LC_ALL=C
    ./configure --target=riscv64-linux-musl --disable-shared --disable-gcc-wrapper
    make -j2 -s lib/libc.a lib/crt1.o lib/crti.o lib/crtn.o
    "$cc" -march=rv64gc -mabi=lp64d -static -O2 -nostdlib -nostdinc \
        -isystem arch/riscv64 -isystem arch/generic -isystem obj/include -isystem include \
        -Wl,-z,max-page-size=4096 -Wall -Werror lib/crt1.o lib/crti.o "$src" \
        lib/libc.a -lgcc lib/crtn.o -o "$tmp/root/busybox"
)
echo 'synthetic supervisor' > "$tmp/root/ltp_testcode.sh"
truncate -s 16M "$tmp/disk.img"
mke2fs -F -q -t ext4 -b 4096 -d "$tmp/root" "$tmp/disk.img"
chmod 444 "$tmp/disk.img"
for mode in contest default; do
    echo "rv thread pressure $mode"
    case "$mode" in
        contest) set -- -icount shift=3,align=off,sleep=off -rtc base=utc,clock=vm ;;
        default) set -- -rtc base=utc ;;
    esac
    (
        if [ "$mode" = contest ]; then export SBI=default; fi
        timeout 45 sh scripts/qemu.sh -m 1G -nic none \
            -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
            -drive "file=$tmp/disk.img,format=raw,if=none,id=d0,readonly=on" "$@"
    ) > "$tmp/log" 2>&1 || { cat "$tmp/log"; exit 1; }
    tr -d '\r' < "$tmp/log" > "$tmp/serial"
    cat "$tmp/serial"
    grep -Fxq 'rv thread pressure created=2048 checked=2048' "$tmp/serial"
    grep -Fxq 'rv worker fork and private TLS checked=16' "$tmp/serial"
    grep -Fxq '[contest] finished /ltp_testcode.sh: exit 0' "$tmp/serial"
    grep -Fxq '[contest] finished all 1 scripts' "$tmp/serial"
    if grep -Eiq 'panic|^failed |\[ltp-budget\] expired' "$tmp/serial"; then exit 1; fi
done
