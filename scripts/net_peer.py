#!/usr/bin/env python3
"""Verify TCP and UDP between an RV and an LA guest on a private Ethernet link."""

import argparse
from contextlib import ExitStack
import math
from pathlib import Path
import socket
import subprocess
import tempfile
import time


def verify(directory, timeout):
    guests = (
        ("rv", "scripts/qemu.sh", "virtio-net-device"),
        ("la", "scripts/qemu-la.sh", "virtio-net-pci,disable-legacy=on,romfile="),
    )
    children = []
    with ExitStack() as stack:
        ends = socket.socketpair(type=socket.SOCK_DGRAM)
        for end in ends:
            stack.enter_context(end)
        try:
            for index, (arch, script, device) in enumerate(guests, 1):
                log = stack.enter_context((directory / f"{arch}.log").open("wb"))
                fd = ends[index - 1].fileno()
                options = ["-global", "virtio-mmio.force-legacy=false"] if arch == "rv" else []
                command = [
                    "sh", script, *options, "-netdev", f"socket,id=peer,fd={fd}",
                    "-device", f"{device},netdev=peer,mac=02:00:00:00:02:{index:02x}",
                ]
                children.append(subprocess.Popen(command, stdin=subprocess.DEVNULL,
                                                 stdout=log, stderr=subprocess.STDOUT,
                                                 pass_fds=(fd,)))
            for end in ends:
                end.close()
            deadline = time.monotonic() + timeout
            for child in children:
                child.wait(timeout=max(0, deadline - time.monotonic()))
        finally:
            for child in children:
                if child.poll() is None:
                    child.kill()
                    child.wait()
    for index, ((arch, _, _), child) in enumerate(zip(guests, children), 1):
        log = directory / f"{arch}.log"
        output = log.read_bytes().splitlines()
        expected = f"[net-platform] peer={index} tcp_bytes=11 udp_bytes=13".encode()
        if (child.returncode != 0 or output.count(expected) != 1
                or any(b"PANIC" in line or b"FATAL" in line for line in output)):
            raise RuntimeError(f"{arch} peer failed (exit {child.returncode}); log: {log}")
        print(f"PASS {arch}: bidirectional TCP and UDP over VirtIO; log: {log}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be finite and positive")
    directory = Path("build/net-platform")
    directory.mkdir(parents=True, exist_ok=True)
    run = Path(tempfile.mkdtemp(prefix="peer-", dir=directory))
    try:
        verify(run, args.timeout)
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"FAIL: {error}; logs: {run}\n")
