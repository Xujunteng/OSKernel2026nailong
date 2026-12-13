#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Diagnostic two-disk run. Requires the auxiliary block and tmpfs size interfaces."""
import argparse
import json
import re
from pathlib import Path

from run_disk_suite import run
from source_identity import source_identity
from static_disk_probe import ARCH, digest
from test_inventory import json_write

# Install the original shell's applets in a fresh volatile workspace. Do not
# select a filesystem or alter LTP arguments, scripts, or the read-only disk.
SETUP = (
    'export PATH=/bin:/sbin:/usr/bin:/usr/sbin; '
    '"$0" mkdir -p /bin /sbin /usr/bin /usr/sbin /tmp || exit 1; '
    '"$0" --install -s || exit 1; '
    '[ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1; '
    '[ -b /dev/vdb ] || { echo "missing auxiliary /dev/vdb"; exit 1; }; '
    'export LTP_DEV=/dev/vdb; exec "$1"'
)


def cases_for(inventory, arch):
    groups = {(g["libc"], g["group"]): g["cases"] for g in inventory["combinations"]
              if g["arch"] == arch}
    plan = []
    for libc in ("musl", "glibc"):
        shell = groups[libc, "busybox"][0]
        cases = []
        for i, name in enumerate(("close_range01", "close_range02"), 1):
            target = next(c for c in groups[libc, "ltp"] if c["name"] == name)
            if (shell["path"] != f"/{libc}/busybox"
                    or target["path"] != f"/{libc}/ltp/testcases/bin/{name}"):
                raise ValueError("expected the historical split-libc layout")
            executable = shell if i == 1 else target
            cases.append(dict(name=name, path=executable["path"], cwd=f"/{libc}",
                              order=i, status="not_run", bytes=executable["bytes"],
                              sha256=executable["sha256"], target_sha256=target["sha256"],
                              argv=["sh", "-c", SETUP, shell["path"], target["path"]] if i == 1 else [],
                              user_timeout_ms=45000))
        plan.append((dict(group="ltp", libc=libc, cases=cases), cases))
    return plan


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("--arch", required=True, choices=ARCH)
    parser.add_argument("--output", required=True, type=Path)
    opts = parser.parse_args()
    arch, out = opts.arch, opts.output.resolve()
    inventory = json.loads(opts.inventory.read_text())
    plan = cases_for(inventory, arch)
    out.mkdir(parents=True, exist_ok=False)
    aux = out / "aux.img"
    with aux.open("xb") as stream:
        stream.truncate(512 * 1024 * 1024)
    device = ("virtio-blk-device,drive=aux,bus=virtio-mmio-bus.1" if arch == "rv"
              else "virtio-blk-pci,drive=aux,disable-legacy=on")
    extra = ["-drive", f"file={str(aux).replace(',', ',,')},if=none,format=raw,cache=writeback,id=aux",
             "-device", device]
    before = digest(aux)
    boot = run(arch, plan, inventory["images"][arch], out, 220, None, case_timeout=62,
               rv_musl_lp64d=True, rv_qemu_args=extra, la_qemu_args=extra)
    passed = boot["completed"] and boot["qemu_exit_code"] == 0 and not boot["host_timeout"]
    for group, cases in plan:
        for case in cases:
            raw = case.get("raw_output")
            text = Path(raw).read_text(errors="replace") if raw else ""
            counts = {k: int(v) for k, v in re.findall(
                r"^(passed|failed|broken|skipped|warnings)\s+(\d+)\s*$", text, re.M)}
            case["summary"] = counts
            filesystems = re.findall(r"=== Testing on (\w+) ===", text)
            case["filesystems"] = filesystems
            first = case["name"] == "close_range01"
            expected = 4 * len(filesystems) if first else 11
            ok = (case.get("elf_verified") and case["status"] == "exit_ok"
                  and counts.get("passed") == expected and expected > 0
                  and counts.get("broken") == counts.get("failed") == counts.get("skipped") == 0
                  and (not first or "Using test device LTP_DEV='/dev/vdb'" in text))
            passed &= bool(ok)
            print(arch, group["libc"], case["name"], filesystems, counts, "PASS" if ok else "FAIL")
    json_write(out / "result.json", dict(boot=boot, groups=[g for g, _ in plan],
                                        source=source_identity(Path(__file__).resolve().parents[1]),
                                        aux_before=before, aux_after=digest(aux), passed=passed))
    return 0 if passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
