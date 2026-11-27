#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build and supervise isolated, digest-checked historical disk cases in QEMU."""
import argparse
import hashlib
import json
import os
import re
import selectors
import signal
import subprocess
import sys
import time
from pathlib import Path

from firstcase import disk_command
from test_inventory import JUDGE_COMMIT, SAFE_PATH, json_write

ROOT = Path(__file__).resolve().parents[1]
START = re.compile(rb"#### OS COMP TEST GROUP START ([a-zA-Z0-9-]+) ####")
BEGIN = re.compile(rb"\[c-suite\] begin (\d+) (/[^\s]+)")
END = re.compile(rb"\[c-suite\] end (\d+) (exit (-?\d+)|load (.+)|fault|timeout)")
OWNER = {
    17: ("C", "getcwd"), 23: ("C", "dup"), 24: ("C", "dup3"),
    25: ("C", "fcntl"), 29: ("C", "ioctl"), 34: ("C", "mkdirat"),
    35: ("C", "unlinkat"), 39: ("C", "umount2"), 40: ("C", "mount"),
    49: ("C", "chdir"), 56: ("C", "openat"), 57: ("C", "close"), 59: ("C/B", "pipe2"),
    61: ("C", "getdents64"), 62: ("C", "lseek"), 63: ("C", "read"),
    66: ("C", "writev"), 79: ("C", "fstatat"), 80: ("C", "fstat"),
    98: ("B", "futex"), 101: ("A/B", "nanosleep"), 153: ("B", "times"),
    160: ("B", "uname"), 169: ("B", "gettimeofday ABI"), 173: ("B", "getppid"),
    214: ("B", "brk"), 215: ("B", "munmap"), 220: ("B", "Linux clone"),
    221: ("B", "disk execve"), 222: ("B", "mmap"), 260: ("B", "Linux wait4"),
}


def manifest(cases):
    lines = []
    for sequence, (group, case) in enumerate(cases, 1):
        for value in (case["path"], case["cwd"]):
            if not SAFE_PATH.fullmatch(value) or ".." in value.split("/"):
                raise ValueError(f"invalid manifest path {value}")
        if not re.fullmatch(r"[a-z0-9]+-(musl|glibc)", group):
            raise ValueError(f"invalid group {group}")
        digest = bytes.fromhex(case["sha256"])
        if len(digest) != 32 or not 0 < case["bytes"] < 2**31:
            raise ValueError("invalid program identity")
        lines.append(f'Case {{ sequence: {sequence}, group: "{group}",'
                     f' path: "{case["path"]}", cwd: "{case["cwd"]}",'
                     f' bytes: {case["bytes"]}, digest: {list(digest)} }},')
    return "&[\n" + "\n".join(lines) + "\n]\n"


def build(arch, cases, directory):
    directory.mkdir(parents=True, exist_ok=True)
    source = directory / "cases.rs"
    source.write_text(manifest(cases))
    target = ROOT / "target" / f"c-suite-{arch}"
    kernel = directory / f"kernel-{arch}"
    if arch == "rv":
        args = ["build", "FEATURES=disk-suite", f"RV_TARGET_DIR={target}", f"RV_KERNEL={kernel}"]
    else:
        args = ["build-la", "FEATURES=la-suite", f"LA_TARGET_DIR={target}", f"LA_KERNEL={kernel}"]
    env = {**os.environ, "NAILONG_CASES_RS": str(source)}
    with (directory / "build.log").open("wb") as log:
        subprocess.run(["make", *args], cwd=ROOT, env=env,
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    return kernel


def capture(command, env, log, timeout):
    start = time.monotonic()
    limit = start + timeout
    with (subprocess.Popen(command, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           start_new_session=True) as process,
          selectors.DefaultSelector() as selector, log.open("wb") as raw):
        selector.register(process.stdout, selectors.EVENT_READ)
        records = []
        pending = b""
        try:
            while selector.get_map():
                events = selector.select(max(0, limit - time.monotonic()))
                if not events:
                    raise subprocess.TimeoutExpired(command, timeout)
                data = os.read(process.stdout.fileno(), 65536)
                if not data:
                    break
                raw.write(data)
                lines = (pending + data).split(b"\n")
                pending = lines.pop()
                now = time.monotonic() - start
                records.extend((now, line.rstrip(b"\r")) for line in lines)
                if time.monotonic() > limit:
                    raise subprocess.TimeoutExpired(command, timeout)
            returncode = process.wait(timeout=max(0.01, limit - time.monotonic()))
            timed_out = False
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            returncode = process.wait()
            timed_out = True
        if pending:
            records.append((time.monotonic() - start, pending))
    return records, returncode, timed_out, time.monotonic() - start


def observe(cases, records, out, qemu_timed_out, total):
    active = None
    stream = []
    groups = {}
    verified = False
    completed = False
    current_group = None
    last_sequence = 0

    def finish(case, status, elapsed, exit_code=None, failure=None):
        path = out / f"{active:04d}.serial"
        path.write_bytes(b"\n".join(stream) + b"\n")
        case.update(status=status, elapsed_seconds=round(elapsed, 6),
                    exit_code=exit_code, timed_out=status in {"timeout", "host_timeout"},
                    raw_output=str(path), first_failure=failure)
        for line in stream:
            missing = re.fullmatch(rb"\[c-suite\] first enosys (\d+)", line)
            if missing:
                number = int(missing[1])
                owner, interface = OWNER.get(number, ("A/B/C", f"Linux syscall {number}"))
                case.update(first_enosys=number)
                if status != "exit_ok":
                    case.update(owner=owner, required_interface=interface)
                    if case["first_failure"] is None:
                        case["first_failure"] = f"ENOSYS {number} ({interface})"
                break
        if status != "exit_ok" and case["first_failure"] is None:
            case["first_failure"] = f"guest exit {exit_code}"

    for now, line in records:
        if match := START.fullmatch(line):
            if active is not None or current_group is not None:
                raise ValueError("overlapping group markers")
            current_group = match[1].decode()
            if current_group in groups:
                raise ValueError("repeated group marker")
            groups[current_group] = []
        elif line.startswith(b"#### OS COMP TEST GROUP END "):
            if active is not None or current_group is None or line != (
                    f"#### OS COMP TEST GROUP END {current_group} ####".encode()):
                raise ValueError("unbalanced group end")
            current_group = None
        elif current_group is not None:
            groups[current_group].append(line)
        if match := BEGIN.fullmatch(line):
            sequence = int(match[1])
            if active is not None or sequence != last_sequence + 1 or sequence > len(cases):
                raise ValueError("invalid case sequence")
            active = sequence
            group, case = cases[active - 1]
            if group != current_group or case["path"].encode() != match[2]:
                raise ValueError("guest case does not match manifest")
            started = now
            stream = []
            verified = False
        elif match := END.fullmatch(line):
            if active != int(match[1]):
                raise ValueError("case exit without matching start")
            if not verified and not match[4]:
                raise ValueError("unverified ELF was dispatched")
            if match[3]:
                code = int(match[3])
                finish(case, "exit_failure" if code else "exit_ok", now - started, code)
            else:
                status = "load_error" if match[4] else match[2].decode()
                failure = match[4].decode() if match[4] else status
                if status in {"load_error", "fault"}:
                    diagnostic = next((item.decode(errors="replace") for item in stream
                                       if item.startswith((b"[c-suite] disk error ",
                                                           b"[la-firstcase] user fault ",
                                                           b"[kernel] IllegalInstruction",
                                                           b"[kernel] Exception"))), None)
                    failure = diagnostic or failure
                finish(case, status, now - started, failure=failure)
            last_sequence = active
            active = None
        elif active is not None:
            if line == f"[c-suite] verified {active}".encode():
                verified = True
            stream.append(line)
        elif line == f"[c-suite] complete {len(cases)}".encode():
            if last_sequence != len(cases) or current_group is not None or completed:
                raise ValueError("invalid completion marker")
            completed = True
    if active is not None:
        reason = "host_timeout" if qemu_timed_out else "interrupted"
        finish(case, reason, total - started, failure=reason)
    return groups, completed


def run(arch, combinations, image_meta, output, timeout, judge):
    image = Path(image_meta["path"]).resolve(strict=True)
    with image.open("rb") as raw:
        if hashlib.file_digest(raw, "sha256").hexdigest() != image_meta["sha256"]:
            raise ValueError(f"image changed after inventory: {image}")
    cases = [(f'{group["group"]}-{group["libc"]}', case)
             for group, selection in combinations for case in selection]
    kernel = build(arch, cases, output)
    env = dict(os.environ)
    if arch == "rv":
        env["KERNEL"] = str(kernel)
        command = disk_command(image) + ["-nic", "none"]
    else:
        env["KERNEL_LA"] = str(kernel)
        drive = str(image).replace(",", ",,")
        command = ["sh", str(ROOT / "scripts/qemu-la.sh"), "-drive",
                   f"file={drive},format=raw,if=none,id=suite,readonly=on",
                   "-device", "virtio-blk-pci,drive=suite,disable-legacy=on"]
    log = output / "serial.log"
    records, returncode, timed_out, elapsed = capture(command, env, log, timeout)
    groups, completed = observe(cases, records, output, timed_out, elapsed)
    for group, selection in combinations:
        name = f'{group["group"]}-{group["libc"]}'
        observed = [case for case in selection if case["status"] != "not_run"]
        if observed:
            group["status"] = "executed" if len(observed) == len(group["cases"]) else "partial"
        if judge is None or name not in groups:
            continue
        result = subprocess.run([sys.executable, str(judge / "kernel" / "judge" / f"judge_{name}.py")],
                                input=b"\n".join(groups[name]) + b"\n", capture_output=True,
                                check=True, timeout=30)
        outcome = json.loads(result.stdout)
        group["judge_result"] = outcome
        if group["group"] == "basic":
            by_name = {item["name"]: item for item in outcome}
            for case in observed:
                body = Path(case["raw_output"]).read_bytes()
                frame = re.search(rb"========== START (\w+) ==========", body)
                if frame:
                    case["judge_result"] = by_name.get(frame[1].decode())
                    score = case["judge_result"]
                    if (score is not None and score["pass"] < score["all"]
                            and case["first_failure"] is None):
                        case["first_failure"] = "public judge did not award all assertions"
    return {"command": command, "log": str(log), "host_timeout": timed_out,
            "qemu_exit_code": returncode, "completed": completed,
            "elapsed_seconds": round(elapsed, 6),
            "kernel_sha256": hashlib.sha256(kernel.read_bytes()).hexdigest()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--judge", type=Path)
    parser.add_argument("--timeout", type=float, default=90)
    parser.add_argument("--arch", choices=("rv", "la"), action="append")
    parser.add_argument("--libc", choices=("musl", "glibc"), action="append")
    parser.add_argument("--group", choices=("basic", "libcbench"), action="append")
    parser.add_argument("--case", action="append")
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    if args.judge:
        args.judge = args.judge.resolve(strict=True)
        pinned = subprocess.check_output(["git", "-C", args.judge, "rev-parse", "HEAD"], text=True).strip()
        if pinned != JUDGE_COMMIT or subprocess.check_output(
                ["git", "-C", args.judge, "status", "--porcelain", "--untracked-files=no"]):
            parser.error("--judge must be a clean checkout of " + JUDGE_COMMIT)
    report = json.loads(args.inventory.read_text())
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    report["runs"] = {}
    report["run_mode"] = "isolated direct ELF, read-only historical disk"
    for arch in args.arch or ("rv", "la"):
        selected = [(group, [case for case in group["cases"]
                             if not args.case or case["name"] in args.case])
                    for group in report["combinations"] if group["arch"] == arch
                    and group["libc"] in (args.libc or ("musl", "glibc"))
                    and group["group"] in (args.group or ("basic",))]
        selected = [(group, cases) for group, cases in selected if cases]
        if not selected:
            parser.error(f"no selected {arch} cases")
        try:
            report["runs"][arch] = run(arch, selected, report["images"][arch],
                                       root / arch, args.timeout, args.judge)
        except (OSError, subprocess.SubprocessError, ValueError) as exc:
            report["runs"][arch] = {"completed": False, "error": str(exc)}
            print(f"{arch}: {exc}", file=sys.stderr)
        json_write(root / "result.json", report)
    return 0 if all(run["completed"] for run in report["runs"].values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
