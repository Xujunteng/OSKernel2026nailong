#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify live RV or LA Linux socket options and UDP peer selection."""
import argparse
from pathlib import Path

from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image, run_probe
from test_inventory import json_write


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--arch", choices=("la", "rv"), required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    disk = out / "root"
    disk.mkdir(parents=True, exist_ok=False)
    elf = disk / "socket-probe"
    # Keep this static test image clear of the LA stack guard below 0x20000.
    build_probe(args.arch, "b_socket_options.rs", elf, base=0x100000 if args.arch == "la" else None)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe(args.arch, elf, media, out / "boot")
    result.update(source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    marker = b"Socket options, bind conflicts and UDP peer selection verified"
    result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
    json_write(out / "result.json", result)
    print("Socket options:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
