#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise resident I/O and the scheduler in one LA official kernel boot."""

import argparse
import os
import subprocess
from pathlib import Path

from static_disk_probe import ROOT, build_probe, digest, root_image
from test_inventory import json_write

PROBES = (
    ("a_la_clock_sleep", "a_la_clock_sleep", b"LA clock_nanosleep deadlines and signal remainder verified"),
    ("b_futex_bitset", "b_futex_bitset", b"futex masks, requeue, relative and absolute deadlines verified"),
    ("b_pgroup", "b_pgroup", b"LA job-control handlers, group stop, blocked and ignored continue, wait4 and waitid verified"),
    ("a_la_resident_io", "a_la_resident_io", b"LA resident file I/O verified"),
    ("b_la_process_probe", "process-probe", b"LA fork TIDs and image, anonymous and file page protections verified"),
    ("a_la_fork_reuse", "fork-clock", b"LA repeated fork, private ELF and clock copyout COW verified"),
    ("c_file_mapping_probe", "file-mapping", b"C file-backed faults, copyout, EOF and alias lifetime verified"),
    ("a_la_sched", "a_la_sched", b"LA sched_attr, FIFO dispatch and reset-on-fork verified"),
    ("b_rv_vm_shm_probe", "vm-shm-probe", b"LA private mmap, fork copyout and SysV shm lifetime verified"),
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--image", type=Path, required=True, help="LA test disk containing /musl/busybox")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    root = out / "root"
    out.mkdir(parents=True, exist_ok=False)
    root.mkdir()
    # Never attach or write the original image. Build a separate 16 MiB ext4.
    subprocess.run(["debugfs", "-R", "dump /musl/busybox busybox", args.image.resolve()],
                   check=True, cwd=root)
    (root / "busybox").chmod(0o755)
    lines = ["#!/bin/sh", "set -e"]
    for source, name, _ in PROBES:
        build_probe("la", source + ".rs", root / name)
        lines.extend([f'echo "START {name}"', f"/{name}", f'echo "PASS {name}"'])
    (root / "integration_testcode.sh").write_text("\n".join(lines) + "\n")
    # Same immutable file bytes as the standalone C mapping probe.
    (root / "immutable-mapping-data").write_bytes(bytes(
        (37 * (i // 4096) + i % 4096) % 251 for i in range(128 * 4096 + 2)))
    image = root_image(out, root)
    cmd = ["timeout", "-k", "3", "75", "sh", "scripts/qemu-la.sh",
           "-drive", f"file={str(image).replace(',', ',,')},format=raw,if=none,id=d0,readonly=on",
           "-device", "virtio-blk-pci,drive=d0,disable-legacy=on"]
    kernel = args.kernel.resolve()
    result = subprocess.run(cmd, cwd=ROOT, env=dict(os.environ, KERNEL_LA=str(kernel)),
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    (out / "serial.log").write_bytes(result.stdout)
    serial = result.stdout.splitlines()
    checks = {name: marker in serial and f"PASS {name}".encode() in serial
              for _, name, marker in PROBES}
    passed = (result.returncode == 0 and all(checks.values())
              and b"[contest] finished /integration_testcode.sh: exit 0" in serial
              and b"[contest] finished all 1 scripts" in serial)
    json_write(out / "result.json", {"kernel_sha256": digest(kernel), "image_sha256": digest(image),
                                     "qemu_exit": result.returncode, "probes": checks, "passed": passed})
    print("LA I/O and dispatch", "PASS" if passed else "FAIL", out)
    return not passed


if __name__ == "__main__":
    raise SystemExit(main())
