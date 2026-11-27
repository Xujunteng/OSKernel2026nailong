#!/usr/bin/env python3
"""Verify VirtIO discovery and real ARP/ICMP round trips to QEMU's gateway."""

import argparse
import math
from pathlib import Path
import re
import sys
import tempfile

from smoke import run_boot

PREFIX = b"[net-platform] "
MAC = rb"(?:[0-9a-f]{2}:){5}[0-9a-f]{2}"
ARP_REPLY = re.compile(re.escape(PREFIX) + rb"arp-reply ipv4=10\.0\.2\.2 mac=" + MAC)
ICMP_REPLY = PREFIX + b"icmp-reply ipv4=10.0.2.2 payload_bytes=14"


def probe_reason(output, transport):
    lines = [line for line in output.splitlines() if line.startswith(PREFIX)]
    if transport is None:
        return None if lines == [PREFIX + b"no-device"] else "expected no-device marker"
    device = re.compile(rb"\[net-platform\] transport=" + re.escape(transport.encode()) +
                        rb" mac=" + MAC)
    if (len(lines) != 3 or not device.fullmatch(lines[0]) or
            not ARP_REPLY.fullmatch(lines[1]) or lines[2] != ICMP_REPLY):
        return "missing or incorrect VirtIO device, ARP or ICMP evidence"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=("riscv64", "loongarch64"), required=True)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be finite and positive")
    base = Path("build/net-platform")
    base.mkdir(parents=True, exist_ok=True)
    directory = Path(tempfile.mkdtemp(prefix=f"{args.arch}-", dir=base))
    is_riscv = args.arch == "riscv64"
    script = "scripts/qemu.sh" if is_riscv else "scripts/qemu-la.sh"
    device = "virtio-net-device" if is_riscv else "virtio-net-pci,disable-legacy=on,romfile="
    nic = ["-netdev", "user,id=nailong,restrict=on", "-device", device + ",netdev=nailong"]
    cases = [(None, ["-nic", "none"])]
    if is_riscv:
        cases.extend([
            ("mmio-v1", ["-global", "virtio-mmio.force-legacy=true", *nic]),
            ("mmio-v2", ["-global", "virtio-mmio.force-legacy=false", *nic]),
        ])
    else:
        cases.append(("pci", nic))
    for transport, options in cases:
        log = directory / f"{transport or 'no-device'}.log"
        result = run_boot(["sh", script, *options], args.timeout, log, args.arch)
        reason = result.reason or probe_reason(result.output, transport)
        if reason:
            sys.stdout.buffer.write(result.output)
            print(f"FAIL {transport or 'no-device'}: {reason}; log: {log}", file=sys.stderr)
            return 1
        print(f"PASS {transport or 'no-device'}: log: {log}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
