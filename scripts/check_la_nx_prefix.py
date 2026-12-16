#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Compare the first eight original LA scripts, never a full-run verdict."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import sys

from test_inventory import score, verify_judge

PREFIX = [(lib, group) for group in ("basic", "busybox", "lua", "libctest")
          for lib in ("musl", "glibc")]
EVENT = re.compile(rb"^\[contest\] (running|finished) (/[^:\n]+)(?:: (.*))?$", re.M)
BOUNDARY = b"[contest] running /musl/iozone_testcode.sh\n"


def timeout_details(payload):
    """Attribute source diagnostics only inside matching, complete case markers."""
    rows = []
    active = None
    for line in payload.splitlines():
        event = re.fullmatch(rb"========== (START|END) entry-(static|dynamic)\.exe (\S+) ==========", line)
        if event:
            kind, entry, case = event.groups()
            if kind == b"START":
                active = (entry, case)
                count, first, timed_out = 0, None, False
            else:
                if active == (entry, case) and timed_out:
                    rows.append({"entry": entry.decode(), "case": case.decode(errors="replace"),
                                 "diagnostics": count, "first": first})
                active = None
        elif active and not timed_out:
            if line == b"FAIL " + active[1] + b" [timed out]":
                timed_out = True
            elif re.match(rb"src/[^:]+\.c:\d+:", line):
                count += 1
                if first is None:
                    first = line[:256].decode(errors="replace")
    return rows


def parse(raw, judge, *, explain_timeouts=False):
    raw = raw.replace(b"\r", b"")
    data, boundary, _ = raw.partition(b"\n" + BOUNDARY)
    data += b"\n"
    # BusyBox dmesg replays the boot banner in each group.
    boot = data.partition(b"[contest] running ")[0]
    if not boundary or boot.count(b"[boot] arch=loongarch64\n") != 1 or not re.search(
            rb"^\[la-disk\] virtio-blk-pci readonly=true sectors=8388608$", boot, re.M):
        raise ValueError("expected one read-only LA historical disk run up to iozone")
    if b"[boot] PANIC" in data or b"Kernel panic" in data:
        raise ValueError("panic before iozone")
    events = list(EVENT.finditer(data))
    if len(events) != 2 * len(PREFIX):
        raise ValueError("missing or duplicate script event")
    results = {}
    for i, (lib, group) in enumerate(PREFIX):
        name = f"{group}-{lib}"
        path = f"/{lib}/{group}_testcode.sh".encode()
        start, end = events[2 * i:2 * i + 2]
        if (start.groups() != (b"running", path, None)
                or end.groups()[:2] != (b"finished", path) or not end[3]):
            raise ValueError(f"out-of-order script events for {name}")
        payload = data[start.end():end.start()]
        markers = re.findall(rb"^#### OS COMP TEST GROUP (.+) ####$", payload, re.M)
        expected = [f"{event} {name}".encode() for event in ("START", "END")]
        # Retain partial counts for diagnosis even if a script timed out.
        items = score(judge, name, payload)
        passed = [x["name"] for x in items if x["pass"] == x.get("all", x.get("total"))]
        results[name] = {
            "status": end[3].decode(), "framed": markers == expected,
            "passed": passed, "total": len(items),
            "faults": re.findall(r"user fault ecode=(\d+)", payload.decode(errors="replace")),
        }
        if explain_timeouts and group == "libctest":
            results[name]["timeouts"] = timeout_details(payload)
    return results


def compare(baseline, candidate):
    failures = []
    for name, old in baseline.items():
        new = candidate[name]
        for label, row in (("baseline", old), ("candidate", new)):
            if row["status"] != "exit 0" or not row["framed"] or not row["passed"]:
                failures.append(f"{name} {label}: {row['status']}, "
                                f"framed={row['framed']}, passed={len(row['passed'])}")
        lost = Counter(old["passed"]) - Counter(new["passed"])
        extra = Counter(new["faults"]) - Counter(old["faults"])
        if lost:
            failures.append(f"{name}: lost {sum(lost.values())}, first: {next(iter(lost))}")
        if extra:
            failures.append(f"{name}: additional fault codes {dict(extra)}")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--judge", type=Path, required=True)
    parser.add_argument("--explain-timeouts", action="store_true",
                        help="include source diagnostics before libctest timeouts")
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    args = parser.parse_args()
    judge = verify_judge(args.judge)
    old, new = (parse(p.read_bytes(), judge, explain_timeouts=args.explain_timeouts)
                for p in (args.baseline, args.candidate))
    failures = compare(old, new)
    print(json.dumps({"baseline": old, "candidate": new, "failures": failures}, indent=2))
    return int(bool(failures))


if __name__ == "__main__":
    sys.exit(main())
