#!/bin/sh
# Optional first-week LoongArch probe, separate from the default RV entry.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
qemu=${QEMU_LA:-qemu-system-loongarch64}
if ! command -v "$qemu" >/dev/null 2>&1; then
    if [ "$qemu" = qemu-system-loongarch64 ] && [ -x "$root/.tools/usr/bin/$qemu" ]; then
        qemu="$root/.tools/usr/bin/$qemu"
        export LD_LIBRARY_PATH="$root/.tools/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    else
        echo "LoongArch QEMU executable not found: $qemu (see docs/environment.md)" >&2
        exit 127
    fi
fi
kernel=${KERNEL_LA:-"$root/kernel-la"}
if [ ! -r "$kernel" ]; then
    echo "LoongArch kernel not readable: $kernel; run make build-la" >&2
    exit 1
fi
# v8.2.2 requires at least 1 GiB. Direct ELF boot needs no BIOS or OpenSBI.
exec "$qemu" -machine virt -m 1G -smp 1 -nographic -monitor none \
    -no-reboot -nic none -kernel "$kernel" "$@"
