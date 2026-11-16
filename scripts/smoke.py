#!/usr/bin/env python3
"""Run a boot process to completion; validate output and preserve its log."""
import argparse
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import sys

MARKERS = (b"[boot] rust_main", b"[boot] ready")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=15)
    parser.add_argument("--log", type=Path, default=Path("build/boot.log"))
    parser.add_argument("--arch", choices=("riscv64", "loongarch64"))
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be finite and positive")
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a boot command is required after --")
    try:
        args.log.parent.mkdir(parents=True, exist_ok=True)
        # Open before starting the child so an unwritable log cannot leave it running.
        with args.log.open("wb") as log:
            try:
                process = subprocess.Popen(command, stdout=subprocess.PIPE,
                                           stderr=subprocess.STDOUT, start_new_session=True)
            except OSError as error:
                print(f"FAIL: cannot start boot command: {error}", file=sys.stderr)
                return 1
            timed_out = False
            try:
                output, _ = process.communicate(timeout=args.timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
                timed_out = isinstance(error, subprocess.TimeoutExpired)
                # Kill the whole group, including a launcher shell's child QEMU.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                output, _ = process.communicate()
                if not timed_out:
                    log.write(output)
                    print("FAIL: interrupted", file=sys.stderr)
                    return 130
            log.write(output)
    except OSError as error:
        print(f"FAIL: cannot write boot log: {error}", file=sys.stderr)
        return 1

    sys.stdout.write(output.decode("utf-8", errors="replace"))
    reason = None
    if timed_out:
        reason = f"timeout after {args.timeout:g}s"
    elif re.search(rb"panic|panicked|fatal", output, re.IGNORECASE):
        reason = "panic/fatal output"
    elif process.returncode != 0:
        reason = f"boot command exit {process.returncode}"
    elif any(marker not in output for marker in MARKERS):
        reason = "missing kernel boot markers"
    elif output.index(MARKERS[0]) >= output.index(MARKERS[1]):
        reason = "boot marker order is invalid"
    elif args.arch and f"[boot] arch={args.arch}".encode() not in output.splitlines():
        reason = f"missing or mismatched architecture marker: {args.arch}"
    if reason:
        print(f"FAIL: {reason}; log: {args.log}", file=sys.stderr)
        return 1
    print(f"PASS: kernel booted and shut down; log: {args.log}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
