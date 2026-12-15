#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Run the LA user-mode VM probe. Timings are not acceptance thresholds."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    probes = [("a_la_vm_phases", b"LA VM private pages and unmap verified")]
    raise SystemExit(not verify_probes("la", probes, args.output.resolve()))
