#!/usr/bin/env python3
"""Generate reproducible local boot evidence, never an official contest score."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import time

from elfcheck import inspect_elf
from smoke import run_boot

ROOT = Path(__file__).resolve().parents[1]
ARCHES = {
    "riscv64": ("build", "kernel-rv", "qemu.sh"),
    "loongarch64": ("build-la", "kernel-la", "qemu-la.sh"),
}
IGNORED = {".git", ".tools", ".superpowers", "target", "build", "__pycache__"}


def root_make(*args):
    """Pin builds that inspect and restore the public root artifacts."""
    # Use relative paths so nested builds in test checkouts use their own tree.
    # Their launchers should also discover kernels local to those checkouts.
    return ["make", *args, "RV_KERNEL=kernel-rv", "RV_TARGET_DIR=target",
            "KERNEL=", "KERNEL_LA=", "LA_KERNEL=kernel-la", "LA_TARGET_DIR=target/la"]


def root_boot(arch):
    _, binary, script = ARCHES[arch]
    kernel_var = "KERNEL" if arch == "riscv64" else "KERNEL_LA"
    return ["env", f"{kernel_var}={ROOT / binary}", "sh", str(ROOT / "scripts" / script)]


def source_identity(root):
    root = Path(root)
    digest = hashlib.sha256()
    paths = []
    for directory, folders, files in os.walk(root):
        folders[:] = sorted(f for f in folders if f not in IGNORED)
        for name in sorted(files):
            if name in IGNORED:
                continue
            path = Path(directory) / name
            if name in ("kernel-rv", "kernel-la") or name.endswith(".pyc"):
                continue
            paths.append(path)
    for path in sorted(paths):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        digest.update(os.readlink(path).encode() if path.is_symlink() else path.read_bytes())
        digest.update(b"\0")
    commit, dirty = None, None
    if (root / ".git").exists():
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=root))
    return {"commit": commit, "dirty": dirty, "sha256": digest.hexdigest(),
            "file_count": len(paths)}


def expected_failure(kind, arch, output, timed_out, returncode, meta):
    lines = output.splitlines()
    if f"[boot] arch={arch}".encode() not in lines or b"[boot] rust_main" not in output:
        return False
    if kind == "hang":
        return (timed_out and returncode is not None and returncode < 0
                and b"[boot] ready" in lines and b"[boot] injected hang" in lines
                and output.index(b"[boot] ready") < output.index(b"[boot] injected hang")
                and not re.search(rb"panic|panicked|fatal", output, re.IGNORECASE))
    if timed_out or returncode not in (0, 1) or b"[boot] ready" in lines:
        return False
    if kind == "panic":
        return b"[boot] PANIC: panicked" in output and b"intentional boot-panic validation" in output
    match = re.search(rf"PANIC: exception arch={arch} cause=(0x[0-9a-f]+) "
                      r"pc=(0x[0-9a-f]+) addr=0x[0-9a-f]+ sp=0x[0-9a-f]+",
                      output.decode(errors="replace"))
    return bool(match and int(match[1], 16) == (2 if arch == "riscv64" else 13)
                and any(low <= int(match[2], 16) < high
                        for low, high in meta.get("executable_ranges", [])))


def build_step(command, log):
    started = time.monotonic()
    with Path(log).open("wb") as stream:
        process = subprocess.Popen(command, cwd=ROOT, stdout=stream, stderr=subprocess.STDOUT,
                                   start_new_session=True)
        try:
            # The host suite builds several clean offline copies with Cargo.
            code = process.wait(timeout=360)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            raise
    return {"command": command, "returncode": code, "passed": code == 0,
            "elapsed_seconds": round(time.monotonic() - started, 6), "log": Path(log).name}


def write_report(out, report):
    report["passed"] = (not report["errors"] and report["restored"]
                        and all(c["passed"] for c in report["cases"]))
    (out / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n")
    lines = ["# Local boot validation evidence", "", "**Not an official contest score.**", "",
             f"Result: {'PASS' if report['passed'] else 'FAIL'}", "",
             f"UTC time: {report['generated_at_utc']}",
             f"Commit: {report['source_before']['commit'] or 'not available (export/container)'}",
             f"Dirty working tree: {report['source_before']['dirty']}",
             f"Actual source SHA-256: `{report['source_before']['sha256']}`", "",
             "| Case | Result | Process exit | Seconds | Log |",
             "|---|---|---:|---:|---|"]
    for case in report["cases"]:
        lines.append(f"| {case['name']} | {'PASS' if case['passed'] else 'FAIL'} | "
                     f"{case['returncode']} | {case['elapsed_seconds']:.4f} | {case['log']} |")
    lines += ["", "## ELF artifacts", ""]
    for arch, artifact in report["artifacts"].items():
        lines.append(f"- {arch}: machine={artifact['machine']}, entry={artifact['entry']:#x}, "
                     f"bytes={artifact['size_bytes']}, SHA-256 `{artifact['sha256']}`")
    lines += ["", "## Limits", "", "RV: ch5 teaching user processes; LA: boot-only. No disk or official scores.",
              "Elapsed time is host/QEMU wall time, not kernel performance.",
              f"Normal artifacts restored: {report['restored']}"]
    lines += ["", *[f"- ERROR: {error}" for error in report["errors"]]]
    (out / "report.md").write_text("\n".join(lines) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "build/evidence")
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if not 1 <= args.repeat <= 20:
        parser.error("repeat must be between 1 and 20")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be finite and positive")
    os.chdir(ROOT)
    out = args.out.resolve()
    if out == ROOT or (out.is_relative_to(ROOT) and not out.is_relative_to(ROOT / "build")):
        parser.error("output must be under build/ or outside the source repository")
    out.mkdir(parents=True, exist_ok=True)
    report = {"schema_version": 1, "is_official_score": False,
              "generated_at_utc": datetime.now(timezone.utc).isoformat(),
              "source_before": source_identity(ROOT), "source_after": None,
              "cases": [], "builds": [], "artifacts": {}, "tool_versions": {},
              "errors": [], "restored": False}

    def build(command, name):
        result = build_step(command, out / f"{name}.log")
        report["builds"].append(result)
        if not result["passed"]:
            raise RuntimeError(f"build/check failed; see {result['log']}")

    def boot(arch, name, kind=None, meta=None):
        log = out / f"{name}.log"
        result = run_boot(root_boot(arch),
                          min(args.timeout, 2) if kind == "hang" else args.timeout, log, arch)
        passed = (expected_failure(kind, arch, result.output, result.timed_out,
                                   result.returncode, meta or {}) if kind else result.passed)
        report["cases"].append({"name": name, "architecture": arch, "expected": kind or "normal",
                                "passed": passed, "returncode": result.returncode,
                                "timed_out": result.timed_out, "reason": result.reason,
                                "elapsed_seconds": round(result.elapsed, 6), "log": log.name})
        print(f"{'PASS' if passed else 'FAIL'} {name}", flush=True)
        return passed

    try:
        build(root_make("all", "check", "FEATURES=", "CH5_INIT_APP=forkexec",
                        "SMOKE_PROFILE=ch5-forkexec"), "initial-check")
        for tool, command in (("rustc", ["rustc", "--version"]),
                              ("cargo", ["cargo", "--version"]),
                              ("qemu-rv", [*root_boot("riscv64"), "--version"]),
                              ("qemu-la", [*root_boot("loongarch64"), "--version"])):
            report["tool_versions"][tool] = subprocess.check_output(
                command, cwd=ROOT, text=True, stderr=subprocess.STDOUT, timeout=10).splitlines()[0]
        for arch, (_, binary, _) in ARCHES.items():
            report["artifacts"][arch] = inspect_elf(ROOT / binary, arch)
            for number in range(args.repeat):
                boot(arch, f"{arch}-normal-{number + 1}")
        for kind in ("panic", "fault", "hang"):
            for arch, (target, binary, _) in ARCHES.items():
                name = f"{arch}-{kind}"
                build(root_make(target, f"FEATURES=boot-{kind}", "CH5_INIT_APP=forkexec",
                                "SMOKE_PROFILE=ch5-forkexec"), f"build-{name}")
                meta = inspect_elf(ROOT / binary, arch)
                boot(arch, name, kind, meta)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
        report["errors"].append(f"{type(error).__name__}: {error}")
    finally:
        try:
            build(root_make("-k", "all", "FEATURES=", "CH5_INIT_APP=forkexec",
                            "SMOKE_PROFILE=ch5-forkexec"), "restore-normal")
            restored_boots = []
            for arch in ARCHES:
                restored = inspect_elf(ROOT / ARCHES[arch][1], arch)
                original = report["artifacts"].get(arch)
                if original and restored["sha256"] != original["sha256"]:
                    raise RuntimeError(f"restored ELF differs from initial normal artifact: {arch}")
                restored_boots.append(boot(arch, f"{arch}-restored"))
            report["restored"] = all(restored_boots)
            report["source_after"] = source_identity(ROOT)
            if report["source_before"]["sha256"] != report["source_after"]["sha256"]:
                report["errors"].append("source changed during verification")
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            report["errors"].append(f"restore failed: {type(error).__name__}: {error}")
        write_report(out, report)
    print(f"{'PASS' if report['passed'] else 'FAIL'}: {out / 'report.md'}")
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
