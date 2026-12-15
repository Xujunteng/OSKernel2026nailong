#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Repeat LA fork into low slots and check child writes and parent isolation."""
import argparse
from pathlib import Path

from static_disk_probe import verify_probes


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    marker = b"LA repeated fork, private ELF and clock copyout COW verified"
    return not verify_probes("la", [("a_la_fork_reuse", marker)], parser.parse_args().output.resolve())


if __name__ == "__main__":
    raise SystemExit(main())
