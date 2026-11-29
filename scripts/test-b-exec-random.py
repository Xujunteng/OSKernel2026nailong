#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check RV Linux AT_RANDOM on initial entry and after execve."""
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
    elf = disk / "exec-random"
    build_probe("rv", "b_exec_random_probe.rs", elf, ["-Clink-arg=--no-relax"])
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe("rv", elf, media, out / "boot")
    result.update(source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    marker = b"fresh 16-byte AT_RANDOM and argv/envp verified across execve"
    result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
    json_write(out / "result.json", result)
    print("RV exec AT_RANDOM:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
