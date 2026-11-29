#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check RV robust-list registration, exec reset and a blocked futex waiter."""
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
    elf = disk / "robust-probe"
    for path, cfg in ((elf, []), (disk / "check-exec", ["--cfg", "exec_child"])):
        build_probe("rv", "b_robust_probe.rs", path, ["-Clink-arg=--no-relax", *cfg])
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe("rv", elf, media, out / "boot")
    result.update(source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    result["passed"] = bool(result["passed"] and raw and
                            b"robust-list ABI, owner death, wake and exec verified" in Path(raw).read_bytes().splitlines())
    json_write(out / "result.json", result)
    print("RV robust-list probe:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
