#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check pre-20250615 performance groups. No guest-side score or thresholds."""
import argparse
from pathlib import Path
import re


def require(condition, message):
    if not condition:
        raise ValueError(message)


def span(log, start, end):
    require(log.count(start) == log.count(end) == 1, f"missing/duplicate {start} or {end}")
    head, sep, rest = log.split(start)[1].partition(end)
    require(sep, f"{end} not after {start}")
    return head, rest


def cyclic(log, tail=""):
    pattern = (r"^T:\s*(\d+)\s+\([^)]+\)\s+P:\s*99\s+I:\s*(\d+)\s+C:\s*(\d+)"
               r"\s+Min:\s*(\d+)\s+Act:\s*\d+\s+Avg:\s*\d+\s+Max:\s*(\d+)\s*$")
    results = {}
    require(len(re.findall("^T:", log, re.M)) == 18, "expected 18 workers")
    for name in ("NO_STRESS_P1", "NO_STRESS_P8", "STRESS_P1", "STRESS_P8"):
        if name == "STRESS_P1":
            _, log = span(log, "====== start hackbench ======", "(== 400 tasks)")
        marker = f"====== cyclictest {name} "
        body, log = span(log, marker + "begin ======", marker + "end: success ======")
        rows = [tuple(map(int, r)) for r in re.findall(pattern, body, re.M)]
        expected = [(i, 1000 + 500 * i) for i in range(int(name[-1]))]
        require(sorted(r[:2] for r in rows) == expected, f"bad thread set in {name}")
        require(all(n > 0 and 0 <= low <= high and high > 0 for _, _, n, low, high in rows),
                f"missing measurements in {name}")
        results[name] = sum(r[4] for r in rows) / len(rows)
    # The shell's kill success and the workers' termination message can race.
    require(log.count("====== kill hackbench: success ======") == 1, "kill failed")
    # On LA the supervised child can finish after the script prints GROUP END.
    _, log = span(log + tail, "signaling 400 worker threads to terminate", "Time:")
    require(re.match(r" *\d+(?:\.\d+)?\s", log) and float(log.split()[0]) > 0,
            "missing Hackbench time")
    return results


def lmbench(log):
    for key in ("Simple syscall", "Simple read", "Simple write", "Simple stat", "Simple fstat",
                "Simple open/close", "Select on 100 fd's", "Signal handler installation",
                "Signal handler overhead", "Pipe latency", "Process fork+exit",
                "Process fork+execve", "Process fork+/bin/sh -c", "Pagefaults on /var/tmp/XXX"):
        latency = re.findall(rf"^{re.escape(key)}: +([\d.]+) microseconds$", log, re.M)
        require(len(latency) == 1 and float(latency[0]) > 0, f"bad {key}")
    files, _ = span(log, "file system latency", "Bandwidth measurements")
    rows = re.findall(r"^(\d+)k\s+(\d+)\s+(\d+)\s+(\d+)$", files, re.M)
    require([row[0] for row in rows] == ["0", "1", "4", "10"] and
            all(int(n) > 0 for row in rows for n in row[1:]), "invalid lat_fs results")
    sizes = re.findall(r"^0\.524288\s+([\d.]+)$", log, re.M)
    require(len(sizes) == 5 and all(float(n) > 0 for n in sizes), "missing mmap or bandwidth")
    pipe = re.findall(r"^Pipe bandwidth:\s+([\d.]+) MB/sec$", log, re.M)
    require(len(pipe) == 1 and float(pipe[0]) > 0, "missing pipe bandwidth")
    contexts = re.findall(r"^(\d+)\s+([\d.]+)$", log, re.M)
    require([int(n) for n, _ in contexts] == [2, 4, 8, 16, 24, 32, 64, 96] and
            all(float(t) > 0 for _, t in contexts), "missing context switches")
    return "36/36"


def verify_iozone(log, arch):
    """Check each four-worker phase on pre-20250615, even in a longer run."""
    machine = "loongarch64" if arch == "la" else "riscv64"
    require(f"[boot] arch={machine}\n" in log, "wrong architecture")
    require(not re.search(r"kernel panic|panicked at", log, re.I), "kernel panic")

    def positive(phase, label, field, unit):
        values = re.findall(rf"^[ \t]*{field}[ \t]*=[ \t]*(\d+(?:\.\d+)?) {unit}[ \t]*$",
                            phase, re.M)
        require(len(values) == 1 and float(values[0]) > 0, f"{label}: bad {field}")
        return float(values[0])

    floors = {}
    for libc in ("musl", "glibc"):
        path = f"/{libc}/iozone_testcode.sh"
        tag = f"iozone-{libc} ####"
        body, log = span(log, f"[contest] running {path}\n", f"[contest] finished {path}: exit 0\n")
        group, _ = span(body, "#### OS COMP TEST GROUP START " + tag,
                        "#### OS COMP TEST GROUP END " + tag)
        phases = re.split(r"(?m)^[ \t]*Children see throughput for[ \t]+", group)[1:]
        require(len(phases) == 20, f"{libc}: expected 20 throughput phases")
        amounts = []
        for index, phase in enumerate(phases, 1):
            label = f"{libc} phase {index}"
            require(phase.startswith("4 "), f"{label}: expected four workers")
            positive(phase, label, r"Parent sees throughput for[ \t]+4 [^=\n]+", "kB/sec")
            positive(phase, label, "Min throughput per process", "kB/sec")
            amounts.append(positive(phase, label, "Min xfer", "kB"))
        floors[libc] = min(amounts)
    require(re.search(r"^\[contest\] finished all \d+ scripts$", log, re.M), "incomplete boot")
    return floors


def verify(log, arch):
    if arch == "rv":
        require(re.search(r"\bOpenSBI v1\.7\b", log), "check the SBI banner")
    log = log.replace("WARN: stat /dev/cpu_dma_latency failed: No such file or directory", "")
    require(not re.search(r"panic|aborted|timeout|timed out|No measurements|Cannot allocate memory|"
                          r"not found|No such file or directory|not permitted|No space left", log, re.I),
            "guest error in serial output")
    require(log.count("[contest] finished all 4 scripts") == 1, "not a complete two-group run")
    result = {}
    for name, check in (("cyclictest", cyclic), ("lmbench", lmbench)):
        for libc in ("musl", "glibc"):
            path = f"/{libc}/{name}_testcode.sh"
            tag = f"{name}-{libc} ####"
            body, log = span(log, f"[contest] running {path}\n", f"[contest] finished {path}: exit 0\n")
            output, tail = span(body, "#### OS COMP TEST GROUP START " + tag,
                             "#### OS COMP TEST GROUP END " + tag)
            result[path] = check(output, tail) if name == "cyclictest" else check(output)
    require("[contest] finished all 4 scripts" in log, "out of order completion")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=("rv", "la"))
    parser.add_argument("serial", type=Path)
    parser.add_argument("--iozone", action="store_true",
                        help="check IOzone only and show the smallest per-worker transfer in KiB")
    args = parser.parse_args()
    check = verify_iozone if args.iozone else verify
    for group, data in check(args.serial.read_text(errors="replace"), args.arch).items():
        print(group, data)
