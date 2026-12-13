#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot both real VirtIO transports and verify isolated auxiliary writes."""
import argparse
import hashlib
import os
from pathlib import Path
import struct
import subprocess

from run_disk_suite import capture
from test_inventory import json_write


ROOT = Path(__file__).resolve().parents[1]
SECTOR = 512
FIRST = 64 * SECTOR
MARKER = b"[dual-block] verified primary 252:0 auxiliary 252:16 partition 252:17"


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def fixture():
    disk = bytearray(4096 * SECTOR)
    disk[446:462] = struct.pack("<B3xB3xII", 0, 0x83, 64, 128)
    disk[510:512] = b"\x55\xaa"
    disk[FIRST:FIRST + SECTOR] = b"\x5a" * SECTOR
    return disk


def command(arch, primary, auxiliary):
    def drive(path, index, readonly):
        file = str(path).replace(",", ",,")
        flags = "readonly=on" if readonly else "cache=writeback"
        return f"file={file},format=raw,if=none,id=x{index},{flags}"

    if arch == "rv":
        launcher = ["sh", str(ROOT / "scripts/qemu.sh"), "-m", "1G", "-nic", "none"]
        device = "virtio-blk-device,drive=x{index},bus=virtio-mmio-bus.{index}"
    else:
        launcher = ["sh", str(ROOT / "scripts/qemu-la.sh")]
        device = "virtio-blk-pci,drive=x{index},disable-legacy=on"
    return launcher + [
        "-drive", drive(primary, 0, True), "-device", device.format(index=0),
        "-drive", drive(auxiliary, 1, False), "-device", device.format(index=1),
    ]


def verify(arch, primary, kernel, output, timeout):
    auxiliary = output / f"aux-{arch}.img"
    initial = fixture()
    auxiliary.write_bytes(initial)
    expected = initial[:]
    expected[FIRST:FIRST + SECTOR] = b"\xa5" * SECTOR
    original = digest(primary)
    env = {**os.environ, "KERNEL" if arch == "rv" else "KERNEL_LA": str(kernel)}
    args = command(arch, primary, auxiliary)
    runs = []
    # A cold second boot must read the flushed sector from the host image.
    for attempt in (1, 2):
        log = output / f"{arch}-{attempt}.serial.log"
        records, status, timed_out, seconds = capture(args, env, log, timeout)
        lines = [line for _, line in records]
        if (status != 0 or timed_out or lines.count(MARKER) != 1
                or any(b"PANIC" in line for line in lines)):
            raise RuntimeError(f"{arch} boot {attempt} failed; see {log}")
        if auxiliary.read_bytes() != expected or digest(primary) != original:
            raise RuntimeError(f"{arch} boot {attempt} did not isolate the auxiliary write")
        runs.append(dict(log=str(log), elapsed_seconds=round(seconds, 3), qemu_exit=status))
    return dict(primary_sha256=original, auxiliary_sha256=digest(auxiliary),
                kernel_sha256=digest(kernel), command=args, runs=runs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rv-image", type=Path, required=True)
    parser.add_argument("--la-image", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--timeout", type=float, default=45)
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    rv, la = (output / f"kernel-{arch}" for arch in ("rv", "la"))
    subprocess.run([
        "make", "-j2", "build", "build-la", "FEATURES=dual-block-probe",
        f"RV_KERNEL={rv}", f"LA_KERNEL={la}",
    ], cwd=ROOT, check=True)
    runs = {}
    for arch, image, kernel in (("rv", args.rv_image, rv), ("la", args.la_image, la)):
        runs[arch] = verify(arch, image.resolve(strict=True), kernel, output, args.timeout)
        json_write(output / "result.json", {"runs": runs})
        print(f"{arch}: two boots, primary unchanged, auxiliary sector persisted")


if __name__ == "__main__":
    main()
