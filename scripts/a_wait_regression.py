#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Prepare the stock-disk wait workload or verify one cold boot. No score estimate."""
import argparse
import re
from pathlib import Path


def cases(arch):
    for name, label in (("epoll_wait02", "epollwait02"), ("clock_nanosleep02", "clocksleep")):
        for libc in ("musl", "glibc"):
            yield libc, name, f"probe-{label}-{libc}", 7
    if arch == "la":
        for libc in ("musl", "glibc"):
            for name, count in (("crash01", 1), ("dup01", 2)):
                yield libc, name, f"probe-{name}-{libc}", count


def prepare(arch, path):
    from run_disk_suite import manifest
    from test_inventory import Image

    image = Image(path, arch)
    image.identities(["/musl/busybox", "/glibc/busybox"])
    setup = ('export PATH=/bin:/sbin:/usr/bin:/usr/sbin; '
             '"$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1; '
             '"$0" --install -s || exit 1; ')
    selection = []
    for libc, name, group, _ in cases(arch):
        app = f"/{libc}/busybox"
        args = ["sh", "-c", setup + "exec ./ltp/testcases/bin/" + name, app]
        selection.append((group, dict(path=app, cwd=f"/{libc}", **image.assets[app],
                                      argv=args, user_timeout_ms=15_000)))
    return manifest(selection)


def evaluate(arch, log, qemu_exit):
    lines = log.splitlines()
    workload = list(cases(arch))
    ok = qemu_exit == 0 and not re.search(r"\b(?:TFAIL|TBROK)\b|panic", log, re.I)
    cursor, report = 0, []
    for i, (libc, name, group, expected) in enumerate(workload, 1):
        start = f"#### OS COMP TEST GROUP START {group} ####"
        end = f"#### OS COMP TEST GROUP END {group} ####"
        if lines.count(start) != 1 or lines.count(end) != 1:
            return False, report + [f"{group} missing or duplicate group"]
        left, right = lines.index(start), lines.index(end)
        body = lines[left + 1:right]
        frames = [line for line in body if line.startswith(("[c-suite] begin ",
                  "[c-suite] verified ", "[c-suite] end "))]
        passed = sum(bool(re.search(r"\bTPASS\s*:", line)) for line in body)
        complete = frames == [f"[c-suite] begin {i} /{libc}/busybox",
                              f"[c-suite] verified {i}", f"[c-suite] end {i} exit 0"]
        ok &= cursor <= left < right and passed == expected and complete
        report.append(f"{libc} {name} {passed}/{expected} clean_exit={complete}")
        cursor = right + 1
    done = [line for line in lines if line.startswith("[c-suite] complete ")]
    ok &= done == [f"[c-suite] complete {len(workload)}"] and done[0] in lines[cursor:]
    return ok, report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=("rv", "la"))
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--image", type=Path, help="print Rust manifest to stdout")
    action.add_argument("--check", type=Path, help="directory with serial.log and qemu.exit")
    args = parser.parse_args()
    if args.image:
        print(prepare(args.arch, args.image), end="")
        return 0
    ok, report = evaluate(args.arch, (args.check / "serial.log").read_text(errors="replace"),
                          int((args.check / "qemu.exit").read_text()))
    print(*report, sep="\n")
    return int(not ok)


if __name__ == "__main__":
    raise SystemExit(main())
