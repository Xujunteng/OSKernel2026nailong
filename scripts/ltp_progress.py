#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Summarize stock LTP serial output. Counts are observations, not a judge score."""
import argparse
import json
from pathlib import Path
import re


def summarize(lines):
    groups = []
    group = case = None
    in_summary = False
    for line in lines:
        line = line.strip()
        start = re.fullmatch(r"#### OS COMP TEST GROUP START (ltp(?:-musl|-glibc)?) ####", line)
        if start:
            group = {"group": start[1], "end_marker": False, "cases": []}
            groups.append(group)
            case = None
            continue
        if not group:
            continue
        if line == f"#### OS COMP TEST GROUP END {group['group']} ####":
            group["end_marker"] = True
            group = case = None
            continue
        if line.startswith(("[contest] finished ", "[contest] running ", "#### OS COMP TEST GROUP START ")):
            group = case = None
            continue
        begin = re.fullmatch(r"RUN LTP CASE (\S+)", line)
        if begin:
            in_summary = False
            case = {"summary_passed": 0, "name": begin[1], "exit": None, "expired": False, "TPASS": 0,
                    "TFAIL": 0, "TBROK": 0, "TCONF": 0}
            group["cases"].append(case)
            continue
        if case is None:
            continue
        # The disk script always prints the word FAIL, even for status 0.
        end = re.fullmatch(r"FAIL LTP CASE (\S+) : (\d+)", line)
        if end:
            if end[1] == case["name"]:
                case["exit"] = int(end[2])
            case = None
        elif line == "Summary:":
            in_summary = True
        elif not line:
            in_summary = False
        elif in_summary and (passed := re.fullmatch(r"passed\s+([0-9]+)", line)):
            case["summary_passed"] += int(passed[1])
        elif "[ltp-budget] expired pid=" in line:
            case["expired"] = True
        elif result := re.search(r"\b(TPASS|TFAIL|TBROK|TCONF)\s*:", line):
            case[result[1]] += 1
    for group in groups:
        cases = group["cases"]
        def clean(c):
            return c["exit"] == 0 and not c["expired"] and not c["TFAIL"] and not c["TBROK"]

        # The public parser accumulates multiple Summary blocks per case.
        # Keep the last closed result per name, including partially successful
        # runs. Separate clean exits from counts observed before a failure.
        completed = {c["name"]: c for c in cases if c["exit"] is not None}.values()
        group.update(started=len(cases), last=cases[-1]["name"] if cases else None,
                     expired=sum(c["expired"] for c in cases),
                     incomplete=sum(c["exit"] is None for c in cases),
                     tpass_lines=sum(c["TPASS"] for c in cases),
                     clean_tpass_lines=sum(c["TPASS"] for c in cases if clean(c)),
                     completed_unique=len(completed),
                     positive_cases=sum(c["summary_passed"] > 0 for c in completed),
                     summary_passed=sum(c["summary_passed"] for c in completed),
                     clean_summary_passed=sum(c["summary_passed"] for c in completed if clean(c)))
    return groups


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("serial", type=Path)
    args = parser.parse_args()
    with args.serial.open(errors="replace") as log:
        report = summarize(log)
    if not report:
        parser.error("no LTP group start in serial log")
    print(json.dumps(report, indent=2))
