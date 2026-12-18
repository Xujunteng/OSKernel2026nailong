#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Compare two isolated LTP boots. Input is a serial log with monotonic seconds
prepended to each line. This measures coverage, not the contest score.
"""
import argparse
import json
import math
from pathlib import Path
import re

START = re.compile(r"#### OS COMP TEST GROUP START ltp-(musl|glibc) ####")
RUN = re.compile(r"RUN LTP CASE (\S+)")
RESULT = re.compile(r"(?:FAIL|END) LTP CASE (\S+)\s*:\s*(-?\d+)")
COUNTER = re.compile(r"(passed|failed|broken|skipped|warnings)\s+(\d+)")


def parse(lines):
    libc = outcome = current = None
    summary = ended = shutdown = False
    row = None
    previous = 0
    cases = {}
    for raw in lines:
        stamp, separator, line = raw.rstrip("\r\n").partition(" ")
        if not separator:
            raise ValueError("expected seconds followed by a space and serial output")
        line = line.rstrip()
        now = float(stamp)
        if not math.isfinite(now) or now < previous:
            raise ValueError("timestamps must be finite and monotonic")
        previous = now
        if any(marker in line.lower() for marker in ("panicked at", "[panic]", "kernel panic")):
            raise ValueError("kernel panic")
        if match := START.fullmatch(line):
            if libc:
                raise ValueError("expected one isolated LTP group")
            libc = match[1]
        if not libc:
            continue
        if line == f"[contest] finished /{libc}/ltp_testcode.sh: timeout":
            if outcome:
                raise ValueError("duplicate script result")
            outcome = "timeout"
        elif line == f"[contest] finished /{libc}/ltp_testcode.sh: exit 0":
            if outcome or not ended:
                raise ValueError("unexpected script result")
            outcome = "exit 0"
        elif line == "[contest] finished all 1 scripts" and outcome:
            shutdown = True
        elif line == f"#### OS COMP TEST GROUP END ltp-{libc} ####":
            if current or ended or outcome:
                raise ValueError("unexpected group end")
            ended = True
        elif match := RUN.fullmatch(line):
            if current or ended or outcome or match[1] in cases:
                raise ValueError("overlapping or duplicate case")
            current = match[1]
            start = now
            summary = False
            row = cases[current] = dict(exit=None, seconds=None, expirations=0,
                                        tconf=0, tfail=0, tbrok=0, passed=0, failed=0, broken=0,
                                        skipped=0, warnings=0)
        elif match := RESULT.fullmatch(line):
            if row is None or current != match[1] or outcome:
                raise ValueError("mismatched case result")
            row.update(exit=int(match[2]), seconds=round(now - start, 4))
            current = None
        elif current and row is not None and not outcome:
            row["expirations"] += int(line.startswith("[ltp-budget] expired pid="))
            for tag in ("TCONF", "TFAIL", "TBROK"):
                row[tag.lower()] += int(tag in line)
            if line.strip() == "Summary:":
                summary = True
            elif summary and (match := COUNTER.fullmatch(line.strip())):
                row[match[1]] += int(match[2])
            else:
                summary = False
    if not shutdown or not cases or (outcome == "exit 0" and not ended):
        raise ValueError("incomplete serial log or unsuccessful script")
    complete = [r for r in cases.values() if r["exit"] is not None]
    totals = dict(started=len(cases), completed=len(complete),
                  exit_zero=sum(r["exit"] == 0 for r in complete),
                  expired_cases=sum(r["expirations"] > 0 for r in cases.values()),
                  tconf_lines=sum(r["tconf"] for r in cases.values()),
                  tfail_lines=sum(r["tfail"] for r in cases.values()),
                  tbrok_lines=sum(r["tbrok"] for r in cases.values()),
                  summary_passed=sum(r["passed"] for r in complete))
    return dict(libc=libc, outcome=outcome, unfinished=current, totals=totals, cases=cases)


def compare(before, after):
    if before["libc"] != after["libc"]:
        raise ValueError("cannot compare different libc variants")

    def completed(run):
        return {k for k, v in run["cases"].items() if v["exit"] is not None}

    a, b = completed(before), completed(after)
    delta = {k: after["totals"][k] - n for k, n in before["totals"].items()}
    changed_exit = {}
    changed_passed = {}
    for case in sorted(a & b):
        x = before["cases"][case]["exit"]
        y = after["cases"][case]["exit"]
        if x != y:
            changed_exit[case] = [x, y]
        old = before["cases"][case]["passed"]
        new = after["cases"][case]["passed"]
        if old != new:
            changed_passed[case] = [old, new]
    return dict(before=before, after=after, delta=delta, gained=sorted(b - a),
                changed_passed=changed_passed,
                lost=sorted(a - b), changed_exit=changed_exit)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("before", "after"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()

    def load(path):
        with path.open(errors="replace") as stream:
            return parse(stream)

    print(json.dumps(compare(load(args.before), load(args.after)), indent=2))
