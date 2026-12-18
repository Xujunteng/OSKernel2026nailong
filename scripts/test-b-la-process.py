#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify LoongArch process, pselect, scheduling and VM behavior in live disk processes."""
import argparse
import re
from pathlib import Path

from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image, run_probe
from test_inventory import json_write


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    out = parser.parse_args().output.resolve()
    disk = out / "root"
    disk.mkdir(parents=True, exist_ok=False)
    elf = disk / "process-probe"
    build_probe("la", "b_la_process_probe.rs", elf)
    pgroup = disk / "b_pgroup"
    # Keep the growing probe away from the LA stack guard below 0x20000.
    build_probe("la", "b_pgroup.rs", pgroup, base=0x100000)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    result = run_probe("la", elf, media, out / "boot")
    result.update(source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    lines = Path(raw).read_bytes().splitlines() if raw else []
    markers = (
        b"LA fork TIDs and image, anonymous and file page protections verified",
        b"LA shared file aliases preserve per-mapping write access across fork and unmap verified",
        b"LA pselect readiness, signal mask, scheduling and sessions verified",
        b"LA caught synchronous page faults, retried store, SIGBUS and fatal wait status verified",
    )
    result["passed"] = bool(result["passed"] and all(marker in lines for marker in markers))
    groups = run_probe("la", pgroup, media, out / "pgroup")
    raw = groups["case"].get("raw_output")
    marker = b"process groups, thread sharing, exec permissions and group selection verified"
    serial = Path(raw).read_bytes() if raw else b""
    measurement = re.search(
        rb"^LA wait4 rusage user_us=(\d+) system_us=(\d+) "
        rb"children_user_ticks=(\d+) children_system_ticks=(\d+)$", serial, re.MULTILINE)
    if measurement:
        fields = ("user_us", "system_us", "children_user_ticks", "children_system_ticks")
        groups["wait4_rusage"] = dict(zip(fields, map(int, measurement.groups())))
    job_control = b"LA job-control handlers, group stop, blocked and ignored continue, wait4 and waitid verified"
    altstack = b"LA altstack handler addresses, nesting, autodisarm, fork and thread state verified"
    pending = b"LA sigpending private and shared signals, realtime queue and short copies verified"
    masks = re.search(rb"^LA sigpending leader=(0x[0-9a-f]+) worker=(0x[0-9a-f]+)$",
                      serial, re.MULTILINE)
    if masks:
        groups["sigpending_masks"] = dict(zip(("leader", "worker"),
                                              (value.decode() for value in masks.groups())))
    quota = b"LA sigpending UID quota, target limit, exit, dequeue and kill fallback verified"
    groups["sigpending_quota"] = quota in serial.splitlines()
    groups["sigqueue"] = b"LA queued siginfo FIFO and sigval64 verified" in serial.splitlines()
    groups["sigpending"] = bool(masks and pending in serial.splitlines()
                                and groups["sigpending_quota"] and groups["sigqueue"])
    suspend = b"LA sigsuspend pending and timer EINTR, handler mask and restored mask verified"
    groups["sigsuspend"] = suspend in serial.splitlines()
    waitid = b"LA waitid exit 123, EINVAL, WNOHANG, WNOWAIT, group and signal status verified"
    groups["waitid"] = waitid in serial.splitlines()
    groups["core_dump"] = b"LA core ELF, SIGCHLD, saved registers, stack bytes and bounded output verified" in serial.splitlines()
    groups["altstack"] = altstack in serial.splitlines()
    groups["job_control"] = job_control in serial.splitlines()
    groups["passed"] = bool(groups["passed"] and marker in serial.splitlines()
                            and groups["job_control"] and groups["altstack"] and groups["sigpending"]
                            and groups["sigsuspend"] and groups["waitid"] and groups["core_dump"] and measurement)
    result["process_groups"] = groups
    result["passed"] = result["passed"] and groups["passed"]
    json_write(out / "result.json", result)
    print("LA process and page protections:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
