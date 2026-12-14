#!/usr/bin/env python3
"""Boot the LoongArch platform probe, optionally with a read-only raw disk."""
import argparse
import json
import math
from pathlib import Path
import re
import sys
import tempfile

from smoke import run_boot

PAGING = b"[la-mmu] paging=on page_size=4096"
NO_DISK = b"[la-pci] no virtio-blk-pci"
DISK = re.compile(
    rb"\[la-pci\] virtio-blk-pci bdf=00:[0-1][0-9a-f]\.[0-7] id=1af4:1042 "
    rb"common_mmio=0x80000000[4-7][0-9a-f]{7} queues=[1-9][0-9]* status=0"
)
TRAP = (b"[la-trap] plv=3 first=17 kernel_reply=8 second=42 "
        b"text_va=0x10000 stack_va=0x201000 stack_word=17")
READY = b"[boot] ready"


def platform_reason(output, expect_disk, nx_hit=False, nx_guard=False):
    lines = output.splitlines()
    pci = [(i, line) for i, line in enumerate(lines) if line.startswith(b"[la-pci]")]
    expected = len(pci) == 1 and (
        DISK.fullmatch(pci[0][1]) if expect_disk else pci[0][1] == NO_DISK
    )
    if not expected:
        return "unexpected PCI result for the requested disk configuration"
    nx = (b"[la-nx] read PNX verified", b"[la-nx] neighbor PNX verified") if nx_hit else ()
    if nx_guard:
        nx = (b"[la-mmu] NX refill verified on both leaves",
              b"[la-nx] data permissions verified",
              b"[la-nx] read PIF verified", b"[la-nx] neighbor PIF verified",
              b"[la-mmu] protection-and-unmap verified")
    markers = (PAGING, pci[0][1], TRAP, *nx, READY)
    if any(lines.count(marker) != 1 for marker in markers):
        return "missing or duplicate LoongArch platform evidence"
    positions = [lines.index(marker) for marker in markers]
    if positions != sorted(positions):
        return "LoongArch platform evidence is out of order"
    return None


def disk_args(image):
    # JSON avoids QEMU's comma-separated path parsing. Both layers are read-only.
    file_node = {"driver": "file", "node-name": "fixture-file", "filename": str(image), "read-only": True}
    raw_node = {"driver": "raw", "node-name": "fixture", "file": "fixture-file", "read-only": True}
    return ["-blockdev", json.dumps(file_node), "-blockdev", json.dumps(raw_node),
            "-device", "virtio-blk-pci,drive=fixture,disable-legacy=on"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=15)
    parser.add_argument("--image", type=Path, help="raw disk image")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--nx-guard", action="store_true", help="require kernel guard PIF evidence")
    mode.add_argument("--nx-hit", action="store_true", help="require both cached fetch faults")
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be finite and positive")
    if args.image is not None and not args.image.is_file():
        parser.error(f"disk image does not exist or is not a regular file: {args.image}")
    evidence = Path("build/la-platform")
    evidence.mkdir(parents=True, exist_ok=True)
    session = Path(tempfile.mkdtemp(prefix="run-", dir=evidence))
    passed = True
    cases = [("no-disk", [])]
    if args.image is not None:
        cases.append(("virtio-pci", disk_args(args.image.resolve())))
    for name, extra in cases:
        log = session / f"{name}.log"
        result = run_boot(["sh", "scripts/qemu-la.sh", *extra], args.timeout, log, "loongarch64")
        sys.stdout.buffer.write(result.output)
        sys.stdout.flush()
        reason = result.reason or platform_reason(result.output, bool(extra), args.nx_hit, args.nx_guard)
        if reason is not None:
            print(f"FAIL {name}: {reason}; log: {log}", file=sys.stderr)
            if reason == "interrupted":
                return 130
            passed = False
        else:
            print(f"PASS {name}: PCI, PLV3 trap and shutdown; log: {log}", flush=True)
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
