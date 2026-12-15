#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot CPU usage, vfork and file limit probes on both disk kernels."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    passed = []
    for arch in ("rv", "la"):
        probes = (
            ("b_limits_clone_probe", b"NPROC and non-thread clone verified"),
            ("b_rv_rusage_probe", arch.upper().encode() + b" thread, process and reaped-child CPU usage verified"),
            ("b_vfork_fsize_probe", b"vfork and RLIMIT_FSIZE verified"),
        )
        passed.append(verify_probes(arch, probes, out / arch))
    return not all(passed)


if __name__ == "__main__":
    raise SystemExit(main())
