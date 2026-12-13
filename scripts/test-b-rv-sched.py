#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot userspace checks for the RV cyclictest scheduling and timing interfaces."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    probes = (
        ("a_rv_drain", b"RV background parent reaped all 16 children after root exit"),
        ("b_rv_sched", b"RV affinity, FIFO priority, fork reset and dispatch order verified"),
        ("b_futex_bitset", b"futex masks, requeue, relative and absolute deadlines verified"),
        ("b_rv_clock_probe", b"RV clock sources, absolute deadlines and interrupted sleeps verified"),
        ("b_pgroup", b"process groups, thread sharing, exec permissions and group selection verified"),
        ("b_rv_mlock_probe", b"RV resident pages and fork isolation verified"),
    )
    return not verify_probes("rv", probes, out)


if __name__ == "__main__":
    raise SystemExit(main())
