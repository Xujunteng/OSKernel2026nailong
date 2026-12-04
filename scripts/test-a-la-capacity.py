#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise LoongArch process limits and slot reuse in QEMU 9.2.1."""
import argparse
from pathlib import Path

from run_disk_suite import run
from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image
from test_inventory import json_write


def probe(out, memory):
    low_ram = memory != "1G"
    disk = out / "root"
    disk.mkdir(parents=True)
    elf = disk / "capacity"
    build_probe("la", "a_la_process_capacity.rs", elf,
                extra=["--cfg", "low_ram"] if low_ram else [])
    image = root_image(out, disk)
    case = {"name": "capacity", "path": "/capacity", "cwd": "/", "argv": [],
            "status": "not_run", "order": 1, "bytes": elf.stat().st_size,
            "sha256": digest(elf), "user_timeout_ms": 90000}
    group = {"group": "basic", "libc": "musl", "cases": [case]}
    boot = run("la", [(group, [case])], {"path": str(image), "sha256": digest(image)},
               out / "boot", 110, None, la_qemu_args=("-m", memory))
    serial = Path(boot["log"]).read_bytes()
    pool_enabled = b"[la-image-pool] pages=" in serial
    report = {"source": source_identity(ROOT), "boot": boot, "case": case,
              "pool_enabled": pool_enabled, "passed": (
                  boot["qemu_exit_code"] == 0 and boot["completed"]
                  and case.get("elf_verified") and case["status"] == "exit_ok"
                  and b"LA process slots filled, reaped and reused" in serial
                  and pool_enabled != low_ram)}
    json_write(out / "result.json", report)
    return report["passed"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    results = [(mem, probe(out / mem, mem)) for mem in ("1G", "256M", "257M")]
    for memory, passed in results:
        print(f"LA capacity {memory}: {'PASS' if passed else 'FAIL'}")
    return not all(passed for _, passed in results)


if __name__ == "__main__":
    raise SystemExit(main())
