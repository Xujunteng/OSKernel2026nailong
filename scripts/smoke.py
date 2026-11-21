#!/usr/bin/env python3
"""Run a boot process to completion; validate output and preserve its log."""
import argparse
from dataclasses import dataclass
import math
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time

MARKERS = (b"[boot] rust_main", b"[boot] ready")
B_BUFFER_RESULTS = b"[b-child] buffers null_read=-14 null_write=-14 empty_read=0 empty_write=0 readonly_read=-14"
CH5_PROFILES = {
    "b-user": (b"[b-child] first write", b"[b-child] second write",
               B_BUFFER_RESULTS, b"[b-user] reaped hello_b", b"[b-child] exiting with 7",
               b"[b-user] reaped exit_b", b"[b-user] all cases passed",
               b"[ch5] init exited code=0"),
    "ch5-forkexec": (b"[boot] baseline=rcore-ch5@", b"[boot] ready",
                     b"Hello world from user mode program!", b"got child info::",
                     b"[ch5] init exited code=0"),
    "ch5-usertests": (b"[boot] baseline=rcore-ch5@", b"[boot] ready",
                      b"Hello world from user mode program!", b"Usertests passed!",
                      b"[ch5] init exited code=0"),
}


def ch5_reason(output, profile):
    """Require one coherent user lifecycle; do not combine conflicting lines."""
    lines = output.splitlines()
    headers = [i for i, line in enumerate(lines) if line.startswith(b"[boot] baseline=rcore-ch5@")]
    ready = [i for i, line in enumerate(lines) if line == b"[boot] ready"]
    exits = [(i, line) for i, line in enumerate(lines)
             if line.startswith(b"[ch5] init exited code=")]
    if len(headers) != 1 or len(ready) != 1 or len(exits) != 1:
        return "ch5 needs unique baseline, ready and init-exit records"
    if exits[0][1] != b"[ch5] init exited code=0":
        return "ch5 init did not exit with exact code 0"
    if profile == "b-user":
        return b_user_reason(lines, headers[0], ready[0], exits[0][0])
    hellos = [(i, re.fullmatch(rb"pid ([0-9]+): Hello world from user mode program!", line))
              for i, line in enumerate(lines) if b"Hello world from user mode program!" in line]
    if len(hellos) != 1 or hellos[0][1] is None:
        return "missing or ambiguous ch5 user Hello record"
    child_pid = int(hellos[0][1][1])
    if child_pid <= 1:
        return "ch5 Hello must execute in a child process"
    if profile == "ch5-forkexec":
        waits = [(i, re.fullmatch(rb"pid ([0-9]+): got child info:: pid ([0-9]+), exit code: (-?[0-9]+)", line))
                 for i, line in enumerate(lines) if b"got child info::" in line]
        if len(waits) != 1 or waits[0][1] is None:
            return "missing or ambiguous ch5 child-wait record"
        match = waits[0][1]
        if int(match[1]) != 1 or int(match[2]) != child_pid or match[3] != b"0":
            return "ch5 wait did not confirm the actual child's successful exit"
        middle = waits[0][0]
    else:
        passed = [i for i, line in enumerate(lines) if line == b"Usertests passed!"]
        if len(passed) != 1 or b"Usertests failed!" in output:
            return "ch5 teaching suite did not pass uniquely"
        middle = passed[0]
    if not headers[0] < ready[0] < hellos[0][0] < middle < exits[0][0]:
        return "ch5 user lifecycle order is invalid"
    return None


def b_user_reason(lines, baseline, ready, init_exit):
    """Require both actual child outputs and their checked exit records."""
    if any(b"[b-user] FAIL" in line for line in lines):
        return "B parent reported a failed child"
    markers = (b"[b-child] first write", b"[b-child] second write",
               b"[b-child] exiting with 7", b"[b-user] all cases passed")
    positions = []
    for marker in markers:
        found = [i for i, line in enumerate(lines) if line == marker]
        if len(found) != 1:
            return "B needs unique child-output and completion records"
        positions.append(found[0])
    buffer_results = [(i, line) for i, line in enumerate(lines) if line.startswith(b"[b-child] buffers ")]
    if len(buffer_results) != 1 or buffer_results[0][1] != B_BUFFER_RESULTS:
        return "B needs the observed read/write results for null and empty buffers"
    buffer_index = buffer_results[0][0]
    waits = []
    for name, status in ((b"hello_b", b"0"), (b"exit_b", b"7")):
        prefix = b"[b-user] reaped " + name + b" "
        records = [(i, line) for i, line in enumerate(lines) if line.startswith(prefix)]
        if len(records) != 1:
            return "B needs one wait record for each child"
        index, line = records[0]
        match = re.fullmatch(rb"\[b-user\] reaped " + name + rb" pid=([0-9]+) exit=(-?[0-9]+)", line)
        if match is None or int(match[1]) <= 1 or match[2] != status:
            return "B child PID or exit status is invalid"
        waits.append(index)
    first, second, explicit_exit, completed = positions
    if not baseline < ready < first < second < buffer_index < waits[0] < explicit_exit < waits[1] < completed < init_exit:
        return "B user lifecycle order is invalid"
    return None


@dataclass
class BootResult:
    output: bytes
    returncode: int | None
    timed_out: bool
    elapsed: float
    reason: str | None

    @property
    def passed(self):
        return self.reason is None


def run_boot(command, timeout, log_path, arch=None, profile=None):
    """Supervise one actual process group; never infer success from compilation."""
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("timeout must be finite and positive")
    if profile is not None and profile not in CH5_PROFILES:
        raise ValueError("unknown ch5 validation profile")
    if profile is None and arch == "riscv64":
        profile = "ch5-forkexec"
    started = time.monotonic()
    output, code, timed_out, interrupted = b"", None, False, False
    try:
        log_path = Path(log_path)
        log_path.parent.mkdir(parents=True, exist_ok=True)
        # Open before starting the child so an unwritable log cannot leave it running.
        with log_path.open("wb") as log:
            try:
                process = subprocess.Popen(command, stdout=subprocess.PIPE,
                                           stderr=subprocess.STDOUT, start_new_session=True)
            except OSError as error:
                return BootResult(output, code, False, time.monotonic() - started,
                                  f"cannot start boot command: {error}")
            try:
                output, _ = process.communicate(timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
                timed_out = isinstance(error, subprocess.TimeoutExpired)
                interrupted = not timed_out
                # Kill the whole group, including a launcher shell's child QEMU.
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                output, _ = process.communicate()
            code = process.returncode
            log.write(output)
    except OSError as error:
        return BootResult(output, code, timed_out, time.monotonic() - started,
                          f"cannot write boot log: {error}")
    reason = None
    if interrupted:
        reason = "interrupted"
    elif timed_out:
        reason = f"timeout after {timeout:g}s"
    elif re.search(rb"panic|panicked|fatal", output, re.IGNORECASE):
        reason = "panic/fatal output"
    elif code != 0:
        reason = f"boot command exit {code}"
    elif any(marker not in output for marker in MARKERS):
        reason = "missing kernel boot markers"
    elif output.index(MARKERS[0]) >= output.index(MARKERS[1]):
        reason = "boot marker order is invalid"
    elif arch and f"[boot] arch={arch}".encode() not in output.splitlines():
        reason = f"missing or mismatched architecture marker: {arch}"
    elif profile:
        reason = ch5_reason(output, profile)
    return BootResult(output, code, timed_out, time.monotonic() - started, reason)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=15)
    parser.add_argument("--log", type=Path, default=Path("build/boot.log"))
    parser.add_argument("--arch", choices=("riscv64", "loongarch64"))
    parser.add_argument("--profile", choices=tuple(CH5_PROFILES))
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be finite and positive")
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a boot command is required after --")
    result = run_boot(command, args.timeout, args.log, args.arch, args.profile)
    sys.stdout.write(result.output.decode("utf-8", errors="replace"))
    if not result.passed:
        print(f"FAIL: {result.reason}; log: {args.log}", file=sys.stderr)
        return 130 if result.reason == "interrupted" else 1
    print(f"PASS: kernel booted and shut down; log: {args.log}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
