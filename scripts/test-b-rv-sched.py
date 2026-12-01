#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot userspace checks for the RV cyclictest scheduling and timing interfaces."""
import argparse
from pathlib import Path

from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image, run_probe
from test_inventory import json_write


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    disk = out / "root"
    disk.mkdir(parents=True, exist_ok=False)
    probes = (
        ("b_rv_sched", b"RV affinity, FIFO priority, fork reset and dispatch order verified"),
        ("b_rv_clock_probe", b"RV clock sources, absolute deadlines and interrupted sleeps verified"),
        ("b_rv_mlock_probe", b"RV resident pages and fork isolation verified"),
    )
    for name, _ in probes:
        build_probe("rv", name + ".rs", disk / name)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    results = {}
    for name, marker in probes:
        result = run_probe("rv", disk / name, media, out / name)
        raw = result["case"].get("raw_output")
        result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
        results[name] = result
        print(name, "PASS" if result["passed"] else "FAIL")
    passed = all(r["passed"] for r in results.values())
    json_write(out / "result.json", {"source": source_identity(ROOT), "image": media,
                                     "probes": results, "passed": passed})
    return not passed


if __name__ == "__main__":
    raise SystemExit(main())
