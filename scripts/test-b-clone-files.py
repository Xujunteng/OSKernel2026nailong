#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot the clone and fd-table ABI fixture on a separate read-only test filesystem."""
import argparse
from pathlib import Path

from static_disk_probe import ARCH, verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", required=True, choices=ARCH)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    probes = [("b_clone_files_probe", b"B_CLONE_FILES_PASS")]
    return 0 if verify_probes(args.arch, probes, args.output.resolve()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
