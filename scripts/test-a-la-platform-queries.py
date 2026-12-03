#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot a LoongArch user process to verify clock resolution and affinity."""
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
    elf = disk / "platform-queries"
    build_probe("la", "a_la_platform_queries.rs", elf)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe("la", elf, media, out / "boot")
    raw = result["case"].get("raw_output")
    marker = b"LA clock resolution and single-hart affinity verified"
    result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
    result.update(source=source_identity(ROOT), image=media)
    json_write(out / "result.json", result)
    print("LA platform queries:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
