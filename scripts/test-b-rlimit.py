#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify process-owned resource limits in two boots of one synthetic kernel.

This is a userspace ABI regression on a separate read-only ext4 fixture. It does
not alter historical contest media or claim the fd-allocation test has passed.
"""
import argparse
import copy
import hashlib
import json
from pathlib import Path
import subprocess

from static_disk_probe import ARCH
import run_disk_suite
from source_identity import source_identity
from test_inventory import json_write

ROOT = Path(__file__).resolve().parents[1]
MARKERS = (
    b"B_RLIMIT_ABI_PASS",
    b"B_RLIMIT_STACK_PASS",
    b"B_RLIMIT_CORE_PASS",
    b"B_RLIMIT_SIGPENDING_PASS",
    b"B_RLIMIT_FORK_PASS",
    b"B_RLIMIT_THREAD_PASS",
    b"B_RLIMIT_EXEC_PASS",
)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--arch", choices=("rv", "la"), default="rv")
    args = parser.parse_args()
    target, alignment = ARCH[args.arch]
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    source = source_identity(ROOT)
    disk_root = output / "root"
    disk_root.mkdir()
    fixture = ROOT / "tests/fixtures/b_rlimit_probe.rs"
    linker = ROOT / "tests/fixtures/c_vfat_probe.ld"
    commands = []
    for name, cfg in (("rlimit-probe", None), ("rlimit-exec-child", "exec_child")):
        command = [
            "rustc", "--edition=2024", "--target", target,
            "-C", "panic=abort", "-C", "opt-level=2", "-C", "relocation-model=static",
            "-Clink-arg=-static", "-Clink-arg=--no-relax", "-Clink-arg=-z",
            f"-Clink-arg=max-page-size={alignment}",
            f"-Clink-arg=-T{linker}",
            *(["--cfg", cfg] if cfg else []), str(fixture), "-o", str(disk_root / name),
        ]
        commands.append(command)
        subprocess.run(command, cwd=ROOT, check=True)
    image = output / "probe.img"
    with image.open("wb") as stream:
        stream.truncate(16 * 1024 * 1024)
    command = ["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-d", str(disk_root), str(image)]
    commands.append(command)
    subprocess.run(command, cwd=ROOT, check=True)
    media = {"path": str(image), "sha256": digest(image)}
    elf = disk_root / "rlimit-probe"
    case = {
        "path": "/rlimit-probe", "name": "process-rlimit", "cwd": "/",
        "status": "not_run", "order": 1, "argv": [],
        "bytes": elf.stat().st_size, "sha256": digest(elf),
        "rv_user_timeout_ms": 12000, "user_timeout_ms": 12000,
    }
    report = {
        "source": source,
        "arch": args.arch,
        "scope": "getrlimit/setrlimit/prlimit64, errors, fork independence, thread sharing and exec retention; synthetic fixture",
        "commands": commands,
        "image": media,
        "programs": {name: digest(disk_root / name) for name in ("rlimit-probe", "rlimit-exec-child")},
        "boots": [],
    }
    # run() normally rebuilds for each invocation. Cache the first kernel and
    # assert an identical manifest so the repeat is a real cold boot of the
    # exact same bytes, independent of compiler reproducibility.
    original_build = run_disk_suite.build
    compiled = None
    first_manifest = None

    def build_once(arch, cases, directory, **kwargs):
        nonlocal compiled, first_manifest
        manifest = run_disk_suite.manifest(cases)
        if compiled is None:
            first_manifest = manifest
            compiled = original_build(arch, cases, directory, **kwargs)
        else:
            if arch != args.arch or manifest != first_manifest:
                raise ValueError("repeat manifest differs from the first cold boot")
            directory.mkdir(parents=True, exist_ok=False)
            (directory / "cases.rs").write_text(manifest)
        return compiled

    run_disk_suite.build = build_once
    try:
        for number in (1, 2):
            cases = [copy.deepcopy(case)]
            group = {"group": "basic", "libc": "musl", "cases": cases}
            directory = output / f"boot-{number}"
            boot = run_disk_suite.run(args.arch, [(group, cases)], media, directory, 40, None)
            raw = Path(cases[0]["raw_output"]).read_bytes() if cases[0].get("raw_output") else b""
            checks = {marker.decode(): raw.splitlines().count(marker) == 1 for marker in MARKERS}
            passed = bool(
                boot["completed"] and not boot["host_timeout"] and boot["qemu_exit_code"] == 0
                and cases[0].get("elf_verified") and cases[0].get("status") == "exit_ok"
                and cases[0].get("exit_code") == 0 and all(checks.values())
                and b"B_RLIMIT_FAIL" not in raw
            )
            report["boots"].append({"boot": boot, "cases": cases, "checks": checks, "passed": passed})
            json_write(output / "result.json", report)
            print(f"{args.arch.upper()} resource limits cold boot {number}: {'PASS' if passed else 'FAIL'}")
    finally:
        run_disk_suite.build = original_build
    report["source_unchanged"] = source_identity(ROOT) == source
    report["image_unchanged"] = digest(image) == media["sha256"]
    report["same_kernel"] = len({record["boot"]["kernel_sha256"] for record in report["boots"]}) == 1
    report["passed"] = bool(report["source_unchanged"] and report["image_unchanged"]
                            and report["same_kernel"] and all(record["passed"] for record in report["boots"]))
    json_write(output / "result.json", report)
    print(json.dumps({key: report[key] for key in ("source_unchanged", "image_unchanged", "same_kernel", "passed")}))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
