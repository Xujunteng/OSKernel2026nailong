#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify LoongArch fork TIDs and page protections in live disk processes."""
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
    elf = disk / "process-probe"
    build_probe("la", "b_la_process_probe.rs", elf)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe("la", elf, media, out / "boot")
    result.update(source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    marker = b"LA fork TIDs and image, anonymous and file page protections verified"
    result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
    json_write(out / "result.json", result)
    print("LA fork and page protections:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
