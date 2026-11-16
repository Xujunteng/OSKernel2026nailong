#!/bin/sh
# Native by default; optional extracted Ubuntu packages live in ignored .tools/.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
qemu=${QEMU:-qemu-system-riscv64}
firmware=${SBI:-default}
if ! command -v "$qemu" >/dev/null 2>&1; then
    if [ "$qemu" = qemu-system-riscv64 ] && [ -x "$root/.tools/usr/bin/$qemu" ]; then
        qemu="$root/.tools/usr/bin/$qemu"
        export LD_LIBRARY_PATH="$root/.tools/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        if [ "$firmware" = default ]; then
            firmware="$root/.tools/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin"
        fi
    else
        echo "QEMU executable not found: $qemu (see docs/environment.md)" >&2
        exit 127
    fi
fi
if [ "$firmware" != default ] && [ ! -r "$firmware" ]; then
    echo "OpenSBI firmware not readable: $firmware" >&2
    exit 1
fi
kernel=${KERNEL:-"$root/kernel-rv"}
if [ ! -r "$kernel" ]; then
    echo "Kernel not readable: $kernel; run make all" >&2
    exit 1
fi
exec "$qemu" -machine virt -m 128M -smp 1 -nographic -monitor none \
    -no-reboot -bios "$firmware" -kernel "$kernel" "$@"
