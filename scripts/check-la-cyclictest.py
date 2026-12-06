#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check both original LoongArch cyclictest scripts using disk-suite reports."""
import argparse
import json
from pathlib import Path
import re
import sys


CASES = (("NO_STRESS_P1", 1), ("NO_STRESS_P8", 8), ("STRESS_P1", 1), ("STRESS_P8", 8))
WORKERS = 400
SAMPLE = re.compile(r"^T:\s*(\d+)\s+\([^\n]*\)\s+P:\s*\d+\s+I:\s*\d+\s+C:\s*(\d+)", re.M)
TRACE = re.compile(r"^\[la-process-trace ([0-9a-f]{32})\] (.+)$", re.M)
FORK = re.compile(r"fork parent=(\d+) child=(\d+)")
REAP = re.compile(r"wait4 parent=(\d+) child=(\d+)")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def single(pattern, text, description):
    matches = list(re.finditer(pattern, text, re.M))
    require(len(matches) == 1, f"missing or repeated {description}")
    return matches[0]


def check_hackbench(serial, libc):
    root = int(single(rf"^\[c-suite\] launch pid=(\d+) parent=1 path=/{libc}/busybox$",
                      serial, "BusyBox launch")[1])
    markers = list(TRACE.finditer(serial))
    require(len(markers) >= 2 and serial.count("[la-process-trace ") == len(markers),
            "missing or malformed process trace")
    run_id = markers[0][1]
    require(all(mark[1] == run_id for mark in markers), "mixed process trace runs")
    begin, *events, end = markers
    require([m[2] for m in markers if m[2].startswith(("begin ", "end "))]
            == [f"begin root={root}", f"end root={root}"],
            "process trace must contain one complete BusyBox run")
    group_begin = single(rf"^#### OS COMP TEST GROUP START cyclictest-{libc} ####$",
                         serial, "original Cyclictest start")
    group_end = single(rf"^#### OS COMP TEST GROUP END cyclictest-{libc} ####$",
                       serial, "original Cyclictest end")
    start = single(r"^====== start hackbench ======$", serial, "Hackbench start")
    killed = single(r"^====== kill hackbench: success ======$", serial, "Hackbench signal")
    require(begin.start() < group_begin.start() < start.start() < killed.start()
            < group_end.start() < end.start(), "Hackbench markers outside the original script")

    hackbench_path = rf'exec pid=(\d+) parent=(\d+) path="(?:\./|/{libc}/)hackbench"'
    executions = [(match, event.start()) for event in events
                  if (match := re.fullmatch(hackbench_path, event[2]))]
    require(len(executions) == 1, "expected one Hackbench exec")
    exec_event, exec_at = executions[0]
    pid, parent = map(int, exec_event.groups())
    exits = [event for event in events if re.match(rf"exit pid={pid} ", event[2])]
    require(len(exits) == 1 and exits[0][2] == f"exit pid={pid} status=0x0",
            "Hackbench did not exit once with status 0")
    end_at = exits[0].start()
    require(start.end() < exec_at < end_at < end.start(), "invalid Hackbench execution interval")

    forks = {}
    reaps = {}
    for event in events:
        match = FORK.fullmatch(event[2])
        records = forks
        if match is None:
            match = REAP.fullmatch(event[2])
            records = reaps
        if match is not None:
            owner, child = map(int, match.groups())
            require(child > owner >= root and child not in records,
                    f"invalid or repeated PID {child} in process trace")
            records[child] = (owner, event.start())

    require(pid in forks and forks[pid][0] == parent and start.end() < forks[pid][1] < exec_at,
            "Hackbench exec does not match a child created during startup")
    ancestor = parent
    while ancestor in forks:
        ancestor = forks[ancestor][0]
    require(ancestor == root, "Hackbench is outside the original script's process tree")

    section = serial[exec_at:end_at]
    workload = single(rf"^Running in process mode .*\(== {WORKERS} tasks\)$",
                      section, "Hackbench process workload")
    termination = single(rf"^signaling {WORKERS} worker threads to terminate$",
                         section, "Hackbench worker termination")
    timing = single(r"^Time:\s+(\d+\.\d+)$", section, "Hackbench timing")
    seconds = float(timing[1])
    require(workload.end() < termination.start() < timing.start() and seconds > 0,
            "invalid Hackbench workload/timing order")
    workers = {child for child, (owner, _) in forks.items() if owner == pid}
    collected = {child for child, (owner, _) in reaps.items() if owner == pid}
    require(len(workers) == WORKERS and workers == collected,
            f"Hackbench PID {pid} created {len(workers)} and reaped {len(collected)}; "
            f"expected the same {WORKERS} worker PIDs")
    for child in workers:
        require(exec_at + workload.end() < forks[child][1] < exec_at + termination.start()
                and forks[child][1] < reaps[child][1] < exec_at + timing.start(),
                f"worker {child} created or reaped outside its Hackbench run")
    return {"trace_id": run_id, "hackbench_pid": pid, "hackbench_created": len(workers),
            "hackbench_reaped": len(collected), "hackbench_seconds": seconds}


def check_serial(serial, libc):
    evidence = check_hackbench(serial, libc)
    counts = {}
    last_end = 0
    for name, threads in CASES:
        begin = single(rf"^====== cyclictest {name} begin ======$", serial, f"{name} begin")
        end = single(rf"^====== cyclictest {name} end: success ======$", serial, f"{name} end")
        require(last_end < begin.start() < end.start(), f"out-of-order {name} markers")
        last_end = end.end()
        samples = [(int(index), int(count)) for index, count in SAMPLE.findall(
            serial[begin.end():end.start()])]
        require(sorted(index for index, _ in samples) == list(range(threads)),
                f"{name} did not report all {threads} threads once")
        counts[name] = [count for _, count in sorted(samples)]
    return {**evidence, "cyclictest_samples": counts,
            "cyclictest_sample_coverage": {name: sum(count > 0 for count in values)
                                          for name, values in counts.items()}}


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
    evidence = check_serial(Path(script["raw_output"]).read_text(errors="replace"), libc)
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
    if checks["glibc"]["trace_id"] == checks["musl"]["trace_id"]:
        parser.exit(1, "each cold boot must have its own trace ID\n")
    print(json.dumps(checks, indent=2))
    for libc, evidence in checks.items():
        for name, expected in CASES:
            count = evidence["cyclictest_sample_coverage"][name]
            if count != expected:
                print(f"{libc} {name}: {count}/{expected} threads sampled", file=sys.stderr)
    return int(any(evidence["cyclictest_sample_coverage"][name] != expected
                   for evidence in checks.values() for name, expected in CASES))


if __name__ == "__main__":
    sys.exit(main())
