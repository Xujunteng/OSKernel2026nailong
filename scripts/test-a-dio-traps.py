#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Run individual original ELFs on fixed read-only disks, outside the full groups."""
import argparse
import json
from pathlib import Path
import re
import shlex

from run_disk_suite import ROOT, run
from test_inventory import Image, json_write


def check(image, out):
    arch = image.arch
    fixture = "firstcase-fixture.json" if arch == "rv" else "loongarch-firstcase-fixture.json"
    expected = json.loads((ROOT / "tools" / fixture).read_text())["image_sha256"]
    media = {"path": str(image.path), "sha256": expected}
    groups = []
    for group in ("ltp", "lmbench"):
        for libc in ("musl", "glibc"):
            if group == "ltp":
                exe, args, limit = "ltp/testcases/bin/dio_sparse", [], 12000
            else:
                exe, args, limit = "lmbench_all", ["lat_sig", "-P", "1", "install"], 800000
                script = image.script(f"/{libc}/lmbench_testcode.sh")[0]
                if not any(shlex.split(line) == ["./lmbench_all", *args]
                           for line in script.splitlines() if line.startswith("./lmbench_all ")):
                    raise ValueError(f"{libc} signal installation command changed")
            path = f"/{libc}/{exe}"
            image.identities([path])
            cases = [{**image.assets[path], "name": Path(path).name, "path": path,
                      "cwd": "/" + libc, "argv": args, "order": 1, "status": "not_run",
                      "user_timeout_ms": limit}]
            groups.append(({"group": group, "arch": arch, "libc": libc, "cases": cases}, cases))
    boot = run(arch, groups, media, out, 1620, None, rv_qemu_args=("-m", "1G"),
               rv_musl_lp64d=arch == "rv")
    ok = boot["completed"] and not boot["host_timeout"] and boot["qemu_exit_code"] == 0
    for group, (case,) in groups:
        text = Path(case["raw_output"]).read_text(errors="replace") if case.get("raw_output") else ""
        passed = case["status"] == "exit_ok" and case.get("elf_verified", False)
        if group["group"] == "ltp":
            readers = set(re.findall(r"TINFO: child (\d+) reading file", text))
            case["readers"] = len(readers)
            passed &= len(readers) == 16 and "TPASS: All bytes read were zeroed" in text
            passed &= not any(tag in text for tag in ("TFAIL:", "TBROK:", "TCONF:"))
        else:
            match = re.search(r"^Signal handler installation: ([0-9]+(?:\.[0-9]+)?) microseconds",
                              text, re.MULTILINE)
            case["installation_us"] = float(match[1]) if match else None
            passed &= bool(match and case["installation_us"] > 0)
        ok &= passed
        case["passed"] = passed
        print(arch, group["libc"], case["name"], case.get("elapsed_seconds"), "s",
              case.get("installation_us", ""), "PASS" if passed else "FAIL", flush=True)
    json_write(out / "result.json", {"boot": boot, "groups": [g for g, _ in groups], "passed": ok})
    return ok


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rv-image", type=Path)
    parser.add_argument("--la-image", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not (args.rv_image or args.la_image):
        parser.error("specify at least one read-only disk")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    results = [check(Image(path, arch), output / arch)
               for arch, path in (("rv", args.rv_image), ("la", args.la_image)) if path]
    raise SystemExit(0 if all(results) else 1)
