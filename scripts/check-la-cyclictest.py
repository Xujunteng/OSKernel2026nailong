#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check both original LoongArch cyclictest scripts using disk-suite reports."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import re


CASES = (("NO_STRESS_P1", 1), ("NO_STRESS_P8", 8), ("STRESS_P1", 1), ("STRESS_P8", 8))
WORKERS = 400
SAMPLE = re.compile(r"^T:\s*(\d+)\s+\([^\n]*\)\s+P:\s*\d+\s+I:\s*\d+\s+C:\s*(\d+)", re.M)
REAP = re.compile(r"^\[la-signal\] wait4 parent=(\d+) reaped=(\d+) status=0x[0-9a-f]+$", re.M)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def check_serial(serial):
    counts = {}
    for name, threads in CASES:
        begin = f"====== cyclictest {name} begin ======"
        end = f"====== cyclictest {name} end: success ======"
        require(serial.count(begin) == serial.count(end) == 1, f"missing or repeated {name} markers")
        section = serial.split(begin, 1)[1].partition(end)
        require(bool(section[1]), f"{name} ended before it began")
        samples = [(int(index), int(count)) for index, count in SAMPLE.findall(section[0])]
        require(sorted(index for index, _ in samples) == list(range(threads)),
                f"{name} did not report all {threads} threads once")
        counts[name] = [count for _, count in sorted(samples)]
        require(any(counts[name]), f"{name} collected no samples")
    require("====== kill hackbench: success ======" in serial, "original script did not signal Hackbench")
    require(f"signaling {WORKERS} worker threads to terminate" in serial,
            f"Hackbench did not report starting {WORKERS} workers")
    reaped = defaultdict(set)
    for parent, child in REAP.findall(serial):
        reaped[parent].add(child)
    parents = [pid for pid, children in reaped.items() if len(children) == WORKERS]
    require(len(parents) == 1, f"could not verify {WORKERS} reaps by one Hackbench parent")
    times = re.findall(r"^Time:\s+(\d+\.\d+)$", serial, re.M)
    require(len(times) == 1 and float(times[0]) > 0, "missing Hackbench timing")
    return {"cyclictest_samples": counts, "hackbench_reaped": WORKERS,
            "hackbench_seconds": float(times[0])}


def check_report(path, libc):
    report = json.loads(path.read_text())
    run = report["runs"]["la"]
    require(run["qemu_exit_code"] == 0 and run["single_boot_completed"] and not run["host_timeout"],
            "QEMU failed to complete one boot normally")
    require(run["image"]["writable"] is False, "historical disk must be read-only")
    group, = [g for g in report["combinations"]
              if (g["arch"], g["libc"], g["group"]) == ("la", libc, "cyclictest")]
    script = group["script_probe"]
    require(script["original_script"]["path"] == f"/{libc}/cyclictest_testcode.sh",
            "expected the original disk script")
    require(script["elf_verified"] and script["script_frame_complete"]
            and script["status"] == "exit_ok" and script["exit_code"] == 0,
            f"original script did not finish successfully ({script['status']})")
    evidence = check_serial(Path(script["raw_output"]).read_text(errors="replace"))
    return {**evidence, "source_sha256": report["source"]["sha256"],
            "image_sha256": run["image"]["sha256"], "kernel_sha256": run["kernel_sha256"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--glibc", required=True, type=Path, help="glibc result.json")
    parser.add_argument("--musl", required=True, type=Path, help="musl result.json")
    args = parser.parse_args()
    checks = {}
    for libc in ("glibc", "musl"):
        try:
            checks[libc] = check_report(getattr(args, libc), libc)
        except (OSError, ValueError, KeyError, TypeError) as error:
            parser.exit(1, f"{libc}: {error}\n")
    for key in ("source_sha256", "image_sha256"):
        if checks["glibc"][key] != checks["musl"][key]:
            parser.exit(1, f"reports differ in {key}\n")
    print(json.dumps(checks, indent=2))


if __name__ == "__main__":
    main()
