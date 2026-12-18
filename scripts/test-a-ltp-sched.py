#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check both LTP 20240524 scheduling query variants on the read-only disks."""
import argparse
import json
from pathlib import Path

from run_disk_suite import ROOT, run
from test_inventory import Image, json_write

# Expected assertions per variant (libc and direct syscall).
QUERIES = {"sched_getparam01": 2, "sched_getparam03": 3, "sched_getscheduler02": 1}


def passed(case):
    if not (case.get("elf_verified") and case["status"] == "exit_ok" and case["exit_code"] == 0):
        return False
    log = Path(case["raw_output"]).read_text(errors="replace")
    if any(token in log for token in ("TCONF:", "TFAIL:", "TBROK:")):
        return False
    _, libc, rest = log.partition("Testing libc variant")
    first, syscall, second = rest.partition("Testing syscall variant")
    count = QUERIES[case["name"]]
    return bool(libc and syscall and first.count("TPASS:") == second.count("TPASS:") == count)


def check(image, output):
    arch = image.arch
    fixture = "firstcase-fixture.json" if arch == "rv" else "loongarch-firstcase-fixture.json"
    expected = json.loads((ROOT / "tools" / fixture).read_text())["image_sha256"]
    media = {"path": str(image.path), "sha256": expected}
    groups = []
    image.identities(f"/{libc}/ltp/testcases/bin/{name}"
                     for libc in ("musl", "glibc") for name in QUERIES)
    for libc in ("musl", "glibc"):
        cases = []
        for order, name in enumerate(QUERIES, 1):
            path = f"/{libc}/ltp/testcases/bin/{name}"
            cases.append({**image.assets[path], "name": name, "path": path, "cwd": "/" + libc,
                          "argv": [], "order": order, "status": "not_run", "user_timeout_ms": 12000})
        groups.append(({"group": "ltp", "libc": libc, "cases": cases}, cases))
    boot = run(arch, groups, media, output, 60, None, rv_musl_lp64d=arch == "rv")
    ok = boot["completed"] and not boot["host_timeout"] and boot["qemu_exit_code"] == 0
    for group, cases in groups:
        for case in cases:
            case["passed"] = passed(case)
            print(arch, group["libc"], case["name"], "PASS" if case["passed"] else "FAIL")
            ok &= case["passed"]
    json_write(output / "result.json", {"boot": boot, "groups": [g for g, _ in groups], "passed": ok})
    return ok


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rv-image", type=Path, required=True)
    parser.add_argument("--la-image", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    rv = check(Image(args.rv_image, "rv"), out / "rv")
    la = check(Image(args.la_image, "la"), out / "la")
    raise SystemExit(0 if rv and la else 1)
