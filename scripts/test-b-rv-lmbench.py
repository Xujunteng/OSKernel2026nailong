#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check RV wait, signal and accounting interfaces used by lmbench."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    probes = (
        ("b_rv_pselect", b"RV pselect6 fd sets, pipe wakeup, timeout and signal mask verified"),
        ("b_rv_page_signal", b"RV caught page fault, resumed store, SIGBUS and fatal wait status verified"),
        ("b_rv_exec_stack", b"RV default stack, fork isolation, mprotect, 32 KiB exec and guard verified"),
        ("b_rv_rusage_probe", b"RV thread, process and reaped-child CPU usage verified"),
        ("b_rv_itimer_probe", b"RV ITIMER_REAL delivery, interval and process lifetime verified"),
    )
    return not verify_probes("rv", probes, out)


if __name__ == "__main__":
    raise SystemExit(main())
