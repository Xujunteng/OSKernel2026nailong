#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot the futex mask, requeue, and timeout probe on a disk-suite kernel."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=("rv", "la"), required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    probe = ("b_futex_bitset", b"futex masks, requeue, relative and absolute deadlines verified")
    return not verify_probes(args.arch, [probe], args.output.resolve())


if __name__ == "__main__":
    raise SystemExit(main())
