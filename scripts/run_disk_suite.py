#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build and supervise isolated, digest-checked historical disk cases in QEMU."""
import argparse
import fcntl
import hashlib
import json
import math
import os
import re
import selectors
import shlex
import signal
import subprocess
import sys
import time
from pathlib import Path

from firstcase import disk_command
from source_identity import source_identity
from test_inventory import GROUPS, SAFE_PATH, json_write, score, verify_judge

ROOT = Path(__file__).resolve().parents[1]
LA_RNG_ARGS = (
    "-object", "rng-random,id=entropy,filename=/dev/urandom",
    "-device", "virtio-rng-pci,rng=entropy,disable-legacy=on",
)
RV_RNG_ARGS = (
    "-object", "rng-random,id=entropy,filename=/dev/urandom",
    "-device", "virtio-rng-device,rng=entropy",
)
START = re.compile(rb"#### OS COMP TEST GROUP START ([a-zA-Z0-9-]+) ####")
BEGIN = re.compile(rb"\[c-suite\] begin (\d+) (/[^\s]+)")
END = re.compile(rb"\[c-suite\] end (\d+) (exit (-?\d+)|load (.+)|fault|timeout)")
MISSING = re.compile(rb"\[c-suite\] (?:first )?enosys (\d+)")
OWNER = {
    17: ("C", "getcwd"), 23: ("C", "dup"), 24: ("C", "dup3"),
    25: ("C", "fcntl"), 29: ("C", "ioctl"), 34: ("C", "mkdirat"),
    35: ("C", "unlinkat"), 36: ("C", "symlinkat"), 38: ("C", "renameat"), 39: ("C", "umount2"), 40: ("C", "mount"),
    43: ("C", "statfs"), 46: ("C", "ftruncate"), 48: ("C", "faccessat"), 49: ("C", "chdir"),
    56: ("C", "openat"), 57: ("C", "close"), 59: ("C/B", "pipe2"),
    61: ("C", "getdents64"), 62: ("C", "lseek"), 63: ("C", "read"),
    73: ("C/B", "ppoll"), 66: ("C", "writev"), 69: ("C", "preadv"), 70: ("C", "pwritev"), 71: ("C", "sendfile"),
    79: ("C", "fstatat"), 80: ("C", "fstat"), 82: ("C", "fsync"), 83: ("C", "fdatasync"),
    88: ("A/C", "utimensat and realtime source"), 96: ("B", "set_tid_address"),
    98: ("B", "futex"), 113: ("A/B", "clock_gettime"), 101: ("A/B", "nanosleep"),
    116: ("B", "syslog"), 119: ("A/B", "sched_setscheduler"),
    122: ("A/B", "sched_setaffinity"), 123: ("A/B", "sched_getaffinity"),
    129: ("B", "kill"), 134: ("B", "rt_sigaction"), 135: ("B", "rt_sigprocmask"),
    137: ("B", "rt_sigtimedwait"), 153: ("B", "times"), 163: ("B", "getrlimit"),
    144: ("B", "setgid"), 146: ("B", "setuid"),
    160: ("B", "uname"), 169: ("B", "gettimeofday ABI"), 173: ("B", "getppid"),
    174: ("B", "getuid"), 176: ("B", "getgid"), 178: ("B", "gettid"),
    198: ("B/C", "socket"), 200: ("B/C", "bind"), 201: ("B/C", "listen"),
    202: ("B/C", "accept"), 203: ("B/C", "connect"),
    214: ("B", "brk"), 215: ("B", "munmap"), 220: ("B", "Linux clone"),
    221: ("B", "disk execve"), 222: ("B", "mmap"), 260: ("B", "Linux wait4"), 261: ("B", "prlimit64"),
    276: ("C", "renameat2"), 291: ("C", "statx"),
}





ORCHESTRATION = {
    "cyclictest": ("A/B", "timer, scheduling policy, process groups and signals"),
    "iperf": ("A/B", "loopback TCP/UDP, server process and signal handling"),
    "netperf": ("A/B", "loopback TCP/UDP, server process and signal handling"),
    "lmbench": ("C/B", "script-driven file setup, process and mmap support"),
}


def stand_alone(group, case, explicit, builtin_redirections=False):
    if case["kind"] != "elf" or case["background"] or group in ORCHESTRATION:
        return False
    if group == "busybox":
        # Run a selected literal echo under the real BusyBox shell so the guest
        # handles its file redirection. This probes the shell builtin without
        # attempting the original script's exec of the separate echo applet.
        shell = case["shell_command"]
        if not explicit or not shell:
            return False
        if re.search(r"[|&;<>$()`]", shell):
            if not builtin_redirections:
                return False
            tokens = shlex.split(shell)
            if not (len(tokens) == 5 and tokens[:2] == ["./busybox", "echo"]
                    and tokens[3] in {">", ">>"} and re.fullmatch(r"[-\w.]+", tokens[4])
                    and not re.search(r"[|&;<>$()`\\]", tokens[2]) and not tokens[2].startswith("-")):
                return False
            _, echo, argument, operator, target = tokens
            case["argv"] = ["sh", "-c", f"{shlex.join([echo, argument])} {operator} {shlex.quote(target)}"]
            case["invocation_mode"] = "busybox-shell-builtin-redirection"
        else:
            case["argv"] = shlex.split(shell)[1:]
    if group == "ltp" and not explicit:
        return False
    return True


def installed_busybox_argv(case, prepare_tmp=False, *, install_applets=True, link_interpreter=False):
    # The contest disk supplies its multi-call ELF outside of /bin. Build the
    # links in the guest's RAM overlay using the current libc's real BusyBox.
    setup = ""
    if install_applets:
        # BusyBox may report individual link errors but still return success.
        setup = ('export PATH=/bin:/sbin:/usr/bin:/usr/sbin; '
                 '"$0" mkdir -p /bin /sbin /usr/bin /usr/sbin || exit 1; '
                 'messages=$("$0" --install -s 2>&1) && [ -z "$messages" ] '
                 '|| { echo "$messages" >&2; exit 1; }; ')
    if link_interpreter:
        setup += ('"$0" mkdir -p /bin || exit 1; '
                  '[ -x /bin/busybox ] || "$0" ln -s "$0" /bin/busybox || exit 1; ')
    if prepare_tmp:
        setup += '"$0" mkdir -p /tmp || exit 1; '
    return ["sh", "-c", setup + 'exec "$0" "$@"', case["path"], *case["argv"]]


def original_script_probe(group, shell):
    script = group["scripts"][0]
    name = f'{group["group"]}_testcode.sh'
    cwd = Path(script["path"]).parent.as_posix()
    if script["path"] != f'/{group["libc"]}/{name}' or shell["cwd"] != cwd:
        raise ValueError(f"unexpected script path or shell cwd for {name}")
    # LA musl's executable run-*.sh files have no shebang. Its BusyBox ash
    # follows ENOEXEC through /proc/self/exe and interprets those files.
    applet = "ash" if (group.get("arch"), group["libc"], group["group"]) == ("la", "musl", "libctest") else "sh"
    return {
        **{key: shell[key] for key in ("path", "bytes", "sha256", "kind")},
        "cwd": cwd, "name": name, "script_probe": True, "original_script": script,
        "owner": group["cases"][0]["owner"], "argv": [applet, script["path"]],
        "status": "not_run", "exit_code": None, "judge_result": None,
        "first_failure": None, "required_interface": None,
    }


def rust_string(value):
    if any(ord(char) < 32 or ord(char) == 127 for char in value):
        raise ValueError("control character in manifest argument")
    return json.dumps(value, ensure_ascii=False)


# A Case deadline is a 64-bit millisecond value on both disk kernels.
MAX_GUEST_TIMEOUT_MS = (1 << 64) - 1


def manifest(cases):
    lines = []
    for sequence, (group, case) in enumerate(cases, 1):
        for field in ("path", "cwd"):
            value = case[field]
            if field == "cwd" and value == "/":
                continue
            if not SAFE_PATH.fullmatch(value) or ".." in value.split("/"):
                raise ValueError(f"invalid manifest path {value}")
        if not re.fullmatch(r"(?:probe-)?[a-z0-9]+-(musl|glibc)", group):
            raise ValueError(f"invalid group {group}")
        digest = bytes.fromhex(case["sha256"])
        if len(digest) != 32 or not 0 < case["bytes"] < 2**31:
            raise ValueError("invalid program identity")
        argv = case.get("launch_argv", case["argv"])
        arguments = ", ".join(rust_string(arg) for arg in argv)
        workspace = f'Some("{group}")' if case.get("shared_workspace") else "None"
        rv_timeout = case.get("rv_user_timeout_ms", 3000)
        if type(rv_timeout) is not int or not 0 < rv_timeout <= MAX_GUEST_TIMEOUT_MS:
            raise ValueError("invalid RV user timeout in manifest")
        guest_timeout = case.get("user_timeout_ms", rv_timeout)
        if type(guest_timeout) is not int or not 0 < guest_timeout <= MAX_GUEST_TIMEOUT_MS:
            raise ValueError("invalid user timeout in manifest")
        lines.append(f'Case {{ sequence: {sequence}, group: "{group}",'
                     f' path: "{case["path"]}", cwd: "{case["cwd"]}",'
                     f' bytes: {case["bytes"]}, digest: {list(digest)}, args: &[{arguments}],'
                     f' workspace: {workspace},'
                     f' user_timeout_ms: {guest_timeout} }},')
    return "&[\n" + "\n".join(lines) + "\n]\n"


def build(arch, cases, directory, *, la_entropy=False, rv_musl_lp64d=False):
    directory.mkdir(parents=True, exist_ok=True)
    source = directory / "cases.rs"
    cases = list(cases)
    source.write_text(manifest(cases))
    target = ROOT / "target" / f"c-suite-{arch}"
    kernel = directory / f"kernel-{arch}"
    if arch == "rv":
        features = "disk-suite,rv-entropy"
        if any(group.endswith("-glibc") for group, _ in cases):
            features += ",rv-glibc-runtime"
        if rv_musl_lp64d:
            features += ",rv-musl-lp64d"
        args = ["build", f"FEATURES={features}", f"RV_TARGET_DIR={target}", f"RV_KERNEL={kernel}"]
    else:
        features = "la-suite,la-entropy" if la_entropy else "la-suite"
        if any(group.endswith("-glibc") for group, _ in cases):
            features += ",la-glibc-runtime"
        args = ["build-la", f"FEATURES={features}", f"LA_TARGET_DIR={target}", f"LA_KERNEL={kernel}"]
    env = {**os.environ, "NAILONG_CASES_RS": str(source)}
    target.parent.mkdir(parents=True, exist_ok=True)
    with (target.with_suffix(".lock").open("a") as lock,
          (directory / "build.log").open("wb") as log):
        fcntl.flock(lock, fcntl.LOCK_EX)
        subprocess.run(["make", *args], cwd=ROOT, env=env,
                       stdout=log, stderr=subprocess.STDOUT, check=True)
    return kernel


def capture(command, env, log, timeout, case_timeout=None):
    start = time.monotonic()
    limit = start + timeout
    case_limit = None
    active_sequence = None
    timeout_reason = None
    deadline_kind = "boot"
    with (subprocess.Popen(command, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           start_new_session=True) as process,
          selectors.DefaultSelector() as selector, log.open("wb") as raw):
        selector.register(process.stdout, selectors.EVENT_READ)
        records = []
        # 串口一次读取可能截断标记行。保留最后一段，下一批字节到达后再解析，
        # 避免把读取边界当成用例边界。
        pending = b""
        try:
            while selector.get_map():
                if case_limit is not None and case_limit < limit:
                    deadline, deadline_kind = case_limit, "case"
                else:
                    deadline, deadline_kind = limit, "boot"
                events = selector.select(max(0, deadline - time.monotonic()))
                if not events:
                    raise subprocess.TimeoutExpired(command, deadline - start)
                data = os.read(process.stdout.fileno(), 65536)
                if not data:
                    break
                raw.write(data)
                lines = (pending + data).split(b"\n")
                pending = lines.pop()
                now = time.monotonic() - start
                for line in lines:
                    line = line.rstrip(b"\r")
                    records.append((now, line))
                    if case_timeout is not None:
                        if active_sequence is None and (match := BEGIN.fullmatch(line)):
                            active_sequence = match[1]
                            case_limit = start + now + case_timeout
                        elif (match := END.fullmatch(line)) and match[1] == active_sequence:
                            active_sequence = case_limit = None
                if time.monotonic() > deadline:
                    raise subprocess.TimeoutExpired(command, deadline - start)
            returncode = process.wait(timeout=max(0.01, deadline - time.monotonic()))
        except subprocess.TimeoutExpired:
            timeout_reason = deadline_kind
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            returncode = process.wait()
        if pending:
            records.append((time.monotonic() - start, pending))
    return records, returncode, timeout_reason, time.monotonic() - start


def script_frame(lines, name):
    """返回唯一且顺序正确的盘内测试组正文区间，不含标记本身。"""
    start = f"#### OS COMP TEST GROUP START {name} ####".encode()
    end = f"#### OS COMP TEST GROUP END {name} ####".encode()
    if lines.count(start) != 1 or lines.count(end) != 1:
        return None
    first, stop = lines.index(start) + 1, lines.index(end)
    return slice(first, stop) if first <= stop else None


def lmbench_error_kind(line):
    # cp 的诊断可能点名源文件 hello 或目标 /tmp/hello。先认命令，避免
    # 将 not found、Permission denied 等共用错误文本当成 shell 执行失败。
    if re.match(rb"^\s*(?:\S*/)?cp:\s", line):
        return "copy" if re.search(rb"(?<![\w.-])hello(?![\w.-])", line) else None
    if (re.search(rb"/tmp/hello|lmbench_all|execve|/bin/sh", line, re.I)
            and re.search(rb"not found|no such file|exec format|permission denied|can't execute|failed",
                          line, re.I)):
        return "process"
    return None


# 同一段串口记录有两种用途。外层标记决定诊断用例的状态和耗时，
# 组内原始输出交给判分器。进程正常退出本身不能证明组内每一项都通过。
def observe(cases, records, out, qemu_timed_out, total):
    active = None
    stream = []
    groups = {}
    verified = False
    completed = False
    current_group = None
    last_sequence = 0

    def finish(case, status, elapsed, exit_code=None, failure=None):
        default_owner = case.get("owner")
        path = out / f"{active:04d}.serial"
        path.write_bytes(b"\n".join(stream) + b"\n")
        case.update(status=status, elapsed_seconds=round(elapsed, 6), elf_verified=verified,
                    exit_code=exit_code, timed_out=status in {"timeout", "host_timeout"},
                    raw_output=str(path), first_failure=failure)
        numbers = list(dict.fromkeys(int(match[1]) for line in stream
                                     if (match := MISSING.fullmatch(line))))
        case["missing_syscalls"] = [
            {"id": number, "owner": owner, "interface": interface}
            for number in numbers
            for owner, interface in [OWNER.get(number, ("A/B/C", f"Linux syscall {number}"))]
        ]
        case["missing_syscalls_truncated"] = b"[c-suite] enosys list truncated" in stream
        if numbers:
            missing = case["missing_syscalls"][0]
            case["first_enosys"] = missing["id"]
            if status != "exit_ok":
                case.update(owner=missing["owner"], required_interface=missing["interface"])
                if case["first_failure"] is None:
                    case["first_failure"] = f'ENOSYS {missing["id"]} ({missing["interface"]})'
        diagnostics = stream
        lmbench = case.get("script_probe") and group.startswith("probe-lmbench-")
        if lmbench:
            frame = script_frame(stream, group.removeprefix("probe-"))
            diagnostics = stream[frame] if frame is not None else []
        if case.get("script_probe") and status in {"exit_ok", "exit_failure"}:
            diagnostic = next((line.decode(errors="replace") for line in diagnostics
                               if b": Exec format error" in line or b": not found" in line
                               or b": can't execute " in line or b": can't open " in line
                               or (lmbench and lmbench_error_kind(line))), None)
            if diagnostic:
                case["first_failure"] = diagnostic
                if "Exec format error" in diagnostic:
                    case.update(owner="B", required_interface="guest execve and ELF or shebang loader")
        if status == "exit_failure":
            diagnostic = next((line.decode(errors="replace") for line in diagnostics
                               if any(marker in line for marker in (
                                   b": can't open ", b": can't create ", b": Function not implemented",
                                   b"not enough memory", b"cannot create state"))), None)
            if diagnostic:
                case.update(first_failure=diagnostic, owner=default_owner, required_interface=None)
                if "No such file or directory" in diagnostic:
                    case.update(owner="C", required_interface="guest file setup or lookup")
        if status != "exit_ok" and case["first_failure"] is None:
            case["first_failure"] = f"guest exit {exit_code}"
        if status == "load_error":
            if failure.startswith(("[la-disk] request timeout", "[la-disk] bad completion")):
                case.update(owner="C", required_interface="VirtIO block completion")
            elif failure.startswith("[c-suite] disk error") or failure == "cannot open case cwd":
                case.update(owner="C", required_interface="EXT4 lookup or read support")
            elif failure == "ELF exceeds suite input limit":
                case.update(owner="C", required_interface="bounded runner ELF capacity")
            elif failure == "identity mismatch":
                case.update(owner="C", required_interface="verify source image and regenerate manifest")
            else:
                case.update(owner="B/A" if "LoongArch" in failure else "B",
                            required_interface="Linux ELF loader, interpreter, TLS or segment mapping")
        elif status in {"timeout", "host_timeout", "interrupted"}:
            case.update(owner="A/B", required_interface="user deadline, recoverable trap and scheduler")
        elif status == "fault" and not case.get("required_interface"):
            case.update(owner="A/B", required_interface="user exception and Linux mappings")

    for now, line in records:
        # A shell probe can emit the real group markers inside the diagnostic
        # frame. Preserve them as guest output for the original judge.
        nested = active is not None and case.get("script_probe", False)
        if not nested and (match := START.fullmatch(line)):
            if active is not None or current_group is not None:
                raise ValueError("overlapping group markers")
            current_group = match[1].decode()
            if current_group in groups:
                raise ValueError("repeated group marker")
            groups[current_group] = []
        elif not nested and line.startswith(b"#### OS COMP TEST GROUP END "):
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
                                       if any(prefix in item for prefix in (b"[c-suite] disk error ",
                                                           b"[la-disk] request timeout ",
                                                           b"[la-disk] bad completion ",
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
    if current_group is not None:
        # The public driver also scores at EOF. Keep interrupted frames out of
        # this local replay's judge evidence so a resumed boot remains distinct.
        del groups[current_group]
    return groups, completed


def lmbench_execution(lines, rows, *, complete=True, line_offset=0):
    """只接收测试组正文。错误行号按原始 raw_output 计算，保留判分行。"""
    # 历史脚本依次执行 fork、exec、shell。每个计时行在其命令结束后输出。
    # 缺行、重复或乱序时无法确定错误归属，只记录原文及其在 raw_output 中的行号。
    stages = {"exec": "execve", "shell": "/bin/sh -c"}
    timing = re.compile(rb"Process fork\+(exit|execve|/bin/sh -c):\s+\d+(?:\.\d+)? microseconds")
    bounds = [(i, match[1].decode()) for i, line in enumerate(lines, 1)
              if (match := timing.fullmatch(line))]
    windows = {}
    if complete and [name for _, name in bounds] == ["exit", *stages.values()]:
        windows = {key: range(bounds[i][0] + 1, bounds[i + 1][0]) for i, key in enumerate(stages)}

    errors = []
    for i, line in enumerate(lines, 1):
        kind = lmbench_error_kind(line)
        if kind is None:
            continue
        stage = next((key for key, window in windows.items() if i in window), None)
        # cp 在 exec 计时之后、shell 计时之前运行。时序矛盾时保留原文，不猜测。
        if kind == "copy":
            stage = "copy" if stage == "shell" else None
        errors.append({"line": line_offset + i, "stage": stage, "text": line.decode(errors="replace")})

    # 即使组退出 0、计时为正，仍无证据证明每次 exec 和子进程退出均成功。
    result = {"errors": errors, "other_score": None}
    copies = sum(error["stage"] == "copy" for error in errors)
    result["copy"] = {"status": "failed" if copies else "unverified", "error_count": copies}
    scores = {row["name"]: row["score"] for row in rows or []}
    for key, suffix in stages.items():
        count = sum(error["stage"] == key for error in errors)
        result[key] = {"status": "failed" if count else "unverified", "error_count": count,
                       "raw_score": scores.pop(f"lmbench Process fork+{suffix}:(microseconds)", None)}
    # 公开脚本会为缺失项填 0。只有其余 34 项都有读数时才单列可比较的分项和。
    if (complete and len(rows or []) == 36 and len(scores) == 34
            and all(result[key]["raw_score"] is not None for key in stages)
            and all(math.isfinite(value) and value > 0 for value in scores.values())):
        result["other_score"] = math.fsum(scores.values())
    return result


def run(arch, combinations, image_meta, output, timeout, judge, case_timeout=None,
        *, writable_fixture=False, la_entropy=False, rv_musl_lp64d=False,
        la_qemu_args=(), rv_qemu_args=()):
    image = Path(image_meta["path"]).resolve(strict=True)
    before = image.stat()
    with image.open("rb") as raw:
        if hashlib.file_digest(raw, "sha256").hexdigest() != image_meta["sha256"]:
            raise ValueError(f"image changed after inventory: {image}")
    cases = [(f'probe-{group["group"]}-{group["libc"]}' if case.get("script_probe")
              else f'{group["group"]}-{group["libc"]}', case)
             for group, selection in combinations for case in selection]
    kernel = build(arch, cases, output, la_entropy=la_entropy, rv_musl_lp64d=rv_musl_lp64d)
    env = dict(os.environ)
    if arch == "rv":
        env["KERNEL"] = str(kernel)
        command = disk_command(image, writable=writable_fixture) + ["-nic", "none", *rv_qemu_args]
    else:
        env["KERNEL_LA"] = str(kernel)
        drive = str(image).replace(",", ",,")
        mode = "readonly=off,cache=writeback" if writable_fixture else "readonly=on"
        command = ["sh", str(ROOT / "scripts/qemu-la.sh"), "-drive",
                   f"file={drive},format=raw,if=none,id=suite,{mode}",
                   "-device", "virtio-blk-pci,drive=suite,disable-legacy=on", *la_qemu_args]
    log = output / "serial.log"
    records, returncode, timeout_reason, elapsed = capture(command, env, log, timeout, case_timeout)
    after = image.stat()
    fields = ("st_dev", "st_ino", "st_size")
    if not writable_fixture:
        fields += ("st_mtime_ns", "st_ctime_ns")
    if any(getattr(before, attr) != getattr(after, attr) for attr in fields):
        raise ValueError(f"image was modified during QEMU: {image}")
    groups, completed = observe(cases, records, output, timeout_reason is not None, elapsed)
    for group, selection in combinations:
        name = f'{group["group"]}-{group["libc"]}'
        observed = [case for case in selection if case.get("raw_output")]
        probes = [case for case in observed if case.get("script_probe")]
        for case in probes:
            content = Path(case["raw_output"]).read_bytes()
            lines = content.splitlines()
            frame = script_frame(lines, name)
            case["script_frame_complete"] = frame is not None
            body = lines[frame] if frame is not None else []
            if judge and frame is not None:
                framed = b"\n".join(body) + b"\n"
                try:
                    case["judge_result"] = score(judge, name, framed)
                except (OSError, ValueError, subprocess.SubprocessError) as exc:
                    case["judge_error"] = str(exc)
            if group["group"] == "lmbench":
                case["lmbench_execution"] = lmbench_execution(
                    body, case.get("judge_result"), complete=frame is not None,
                    line_offset=frame.start if frame is not None else 0)
        observed = [case for case in observed if not case.get("script_probe")]
        if probes and not observed:
            group["status"] = "script_attempted"
        if observed:
            finished = sum(bool(case.get("raw_output")) for case in group["cases"])
            group["status"] = "executed" if finished == len(group["cases"]) else "partial"
        if judge is None or name not in groups or group["group"] == "busybox":
            continue
        complete_selection = len(observed) == len(group["cases"])
        evidence = {"log": str(log), "orders": [case["order"] for case in observed],
                    "covers_inventory": complete_selection}
        group.setdefault("judge_attempts", []).append(evidence)
        try:
            outcome = score(judge, name, b"\n".join(groups[name]) + b"\n")
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            evidence["error"] = str(exc)
            continue
        evidence["result"] = outcome
        if complete_selection:
            group["judge_result"] = outcome
        if group["group"] == "basic":
            by_name = {item["name"]: item for item in outcome}
            for case in observed:
                body = Path(case["raw_output"]).read_bytes()
                frame = re.search(rb"========== START (\w+) ==========", body)
                if frame:
                    case["judge_result"] = by_name.get(frame[1].decode())
                    verdict = case["judge_result"]
                    if (verdict is not None and verdict["pass"] < verdict["all"]
                            and case["first_failure"] is None):
                        if "first_enosys" in case:
                            number = case["first_enosys"]
                            owner, interface = OWNER.get(number, ("A/B/C", f"Linux syscall {number}"))
                            case.update(first_failure=f"ENOSYS {number} ({interface})",
                                        owner=owner, required_interface=interface)
                        else:
                            case["first_failure"] = "public judge did not award all assertions"
        elif group["group"] == "libcbench" and len(observed) == 1:
            observed[0]["judge_result"] = outcome
    return {"command": command, "log": str(log), "host_timeout": timeout_reason is not None,
            "host_timeout_scope": timeout_reason,
            "qemu_exit_code": returncode, "completed": completed,
            "elapsed_seconds": round(elapsed, 6),
            "image": {"path": str(image), "sha256": image_meta["sha256"],
                      "writable": writable_fixture},
            "rv_musl_lp64d": arch == "rv" and rv_musl_lp64d,
            "qemu_environment": {key: env[key] for key in ("QEMU", "QEMU_LA", "SBI") if key in env},
            "kernel": str(kernel),
            "kernel_sha256": hashlib.sha256(kernel.read_bytes()).hexdigest()}


# 续跑只选尚未开始的用例。若同组已有用例使用过共享工作区，重启会
# 丢失它们留下的文件，依赖这些文件的后续用例只能标记为 blocked。
def remaining_cases(selection):
    remaining = []
    for group, cases in selection:
        interrupted_workspace = any(case.get("shared_workspace") and case["status"] != "not_run"
                                    for case in cases)
        pending = []
        for case in cases:
            if case["status"] != "not_run":
                continue
            if interrupted_workspace and case.get("shared_workspace"):
                case.update(status="blocked", first_failure="RAM workspace lost at host timeout",
                            required_interface="run stateful sequence within a single boot")
            else:
                pending.append(case)
        if pending:
            remaining.append((group, pending))
    return remaining


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--judge", type=Path)
    parser.add_argument("--rv-image", type=Path, help="optional verified copy of the inventoried RV disk")
    parser.add_argument("--la-image", type=Path, help="optional verified copy of the inventoried LA disk")
    parser.add_argument("--timeout", type=float, default=90)
    parser.add_argument("--case-timeout", type=float,
                        help="host wall-clock limit per case, including ELF load")
    parser.add_argument("--rv-user-timeout-ms", type=int, default=3000,
                        help="RV guest execution deadline per case (default: 3000 ms)")
    parser.add_argument("--la-user-timeout-ms", type=int,
                        help="LA guest execution deadline in ms (default: host case or boot timeout)")
    parser.add_argument("--resume-timeouts", action="store_true",
                        help="start a new boot for remaining cases after a host timeout")
    parser.add_argument("--arch", choices=("rv", "la"), action="append")
    parser.add_argument("--libc", choices=("musl", "glibc"), action="append")
    parser.add_argument("--group", choices=GROUPS, action="append")
    parser.add_argument("--case", action="append", metavar="[GROUP:]CASE")
    parser.add_argument("--la-entropy", action="store_true",
                        help="attach a VirtIO RNG to the isolated LoongArch guest")
    parser.add_argument("--rv-entropy", action="store_true",
                        help="attach a VirtIO RNG to the isolated RISC-V guest")
    parser.add_argument("--rv-musl-lp64d", action="store_true",
                        help="embed the pinned SDK musl loader for RV LP64D programs such as file LTP")
    parser.add_argument("--busybox-script", action="store_true",
                        help="also invoke the actual historical BusyBox script with BusyBox sh")
    parser.add_argument("--lua-script", action="store_true",
                        help="invoke the historical Lua test script with the disk's BusyBox sh")
    parser.add_argument("--original-script", choices=(*ORCHESTRATION, "iozone", "libctest", "libcbench"),
                        action="append", default=[],
                        help="run only the specified group's original shell entry for each selected architecture/libc")
    parser.add_argument("--install-busybox-applets", action="store_true",
                        help="install BusyBox applet symlinks in guest RAM before an RV BusyBox or Lua probe")
    parser.add_argument("--busybox-builtin-redirections", action="store_true",
                        help="probe explicitly selected literal echo redirections in BusyBox sh")
    parser.add_argument("--share-workspace", choices=("busybox", "lua"), action="append", default=[],
                        help="retain RAM files across selected direct cases in this group and boot")
    args = parser.parse_args()
    if not 0 < args.timeout < float("inf"):
        parser.error("--timeout must be positive and finite")
    if args.case_timeout is not None and not 0 < args.case_timeout < float("inf"):
        parser.error("--case-timeout must be positive and finite")
    if not 0 < args.rv_user_timeout_ms <= MAX_GUEST_TIMEOUT_MS:
        parser.error("--rv-user-timeout-ms must be a positive 64-bit millisecond count")
    if args.la_user_timeout_ms is None:
        # Preserve the budget previously available to LA workloads.
        seconds = min(args.timeout, args.case_timeout or args.timeout)
        args.la_user_timeout_ms = (MAX_GUEST_TIMEOUT_MS if seconds >= (1 << 64) // 1000
                                   else math.ceil(seconds * 1000))
    if not 0 < args.la_user_timeout_ms <= MAX_GUEST_TIMEOUT_MS:
        parser.error("--la-user-timeout-ms must be a positive 64-bit millisecond count")
    if args.judge:
        try:
            args.judge = verify_judge(args.judge)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            parser.error(str(exc))
    global_cases, group_cases = set(), {}
    for selector in args.case or ():
        prefix, colon, name = selector.partition(":")
        if colon and prefix in GROUPS:
            group_cases.setdefault(prefix, set()).add(name)
        else:
            global_cases.add(selector)
    report = json.loads(args.inventory.read_text())
    for arch, override in (("rv", args.rv_image), ("la", args.la_image)):
        if override is not None:
            image = report["images"][arch]
            image["inventory_path"] = image["path"]
            image["path"] = str(override.resolve(strict=True))
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    rng = LA_RNG_ARGS if args.la_entropy else ()
    rv_rng = RV_RNG_ARGS if args.rv_entropy else ()
    report["la_entropy"] = args.la_entropy
    report["rv_entropy"] = args.rv_entropy
    report["rv_musl_lp64d"] = args.rv_musl_lp64d
    report["runs"] = {}
    report["source"] = source_identity(ROOT)
    report["run_mode"] = "isolated direct ELF, read-only historical disk"
    report["shared_workspace_groups"] = args.share_workspace
    report["original_script_groups"] = args.original_script
    original_scripts = set(args.original_script) | {group for group, enabled in
                        (("busybox", args.busybox_script), ("lua", args.lua_script)) if enabled}
    requested_groups = set(args.group or ()) | original_scripts
    if not requested_groups:
        requested_groups.add("basic")
    shells = {(group["arch"], group["libc"]): group["cases"][0]
              for group in report["combinations"] if group["group"] == "busybox"}
    for arch in args.arch or ("rv", "la"):
        selected = []
        for group in report["combinations"]:
            if (group["arch"] != arch or group["libc"] not in (args.libc or ("musl", "glibc"))
                    or group["group"] not in requested_groups):
                continue
            names = global_cases | group_cases.get(group["group"], set())
            selection = [case for case in group["cases"] if (not names or case["name"] in names)
                         and group["group"] not in args.original_script
                         and stand_alone(group["group"], case, bool(names), args.busybox_builtin_redirections)]
            for case in selection:
                case["shared_workspace"] = group["group"] in args.share_workspace
            if group["group"] in original_scripts:
                group["script_probe"] = original_script_probe(group, shells[arch, group["libc"]])
                selection.append(group["script_probe"])
            if selection:
                for case in selection:
                    if arch == "rv":
                        case["rv_user_timeout_ms"] = args.rv_user_timeout_ms
                        case["user_timeout_ms"] = args.rv_user_timeout_ms
                    else:
                        case["user_timeout_ms"] = args.la_user_timeout_ms
                    install_applets = (arch == "la" or args.install_busybox_applets
                                       or group["group"] in args.original_script)
                    link_interpreter = group["group"] == "lua" and case.get("script_probe")
                    if ((install_applets or link_interpreter)
                            and (group["group"] == "busybox" or case.get("script_probe"))):
                        case["launch_argv"] = installed_busybox_argv(
                            case, prepare_tmp=bool(case.get("script_probe")),
                            install_applets=install_applets, link_interpreter=link_interpreter)
                selected.append((group, selection))
            elif group["group"] in ORCHESTRATION:
                owner, interface = ORCHESTRATION[group["group"]]
                group.update(status="blocked", owner=owner, required_interface=interface)
        if not selected:
            report["runs"][arch] = {"completed": False, "error": "no selected direct ELF cases"}
            json_write(root / "result.json", report)
            continue
        attempts = []
        requested = [case for _, cases in selected for case in cases]
        try:
            output = root / arch
            attempts.append(run(arch, selected, report["images"][arch], output,
                                args.timeout, args.judge, args.case_timeout,
                                la_entropy=args.la_entropy, rv_musl_lp64d=args.rv_musl_lp64d,
                                la_qemu_args=rng, rv_qemu_args=rv_rng))
            while args.resume_timeouts and attempts[-1]["host_timeout"]:
                remaining = remaining_cases(selected)
                count = sum(len(cases) for _, cases in remaining)
                if not remaining or count == sum(len(cases) for _, cases in selected):
                    break
                selected = remaining
                attempts.append(run(arch, selected, report["images"][arch],
                                    output / f"resume-{len(attempts) + 1}",
                                    args.timeout, args.judge, args.case_timeout,
                                    la_entropy=args.la_entropy, rv_musl_lp64d=args.rv_musl_lp64d,
                                    la_qemu_args=rng, rv_qemu_args=rv_rng))
            report["runs"][arch] = {**attempts[-1], "boots": attempts,
                                    "single_boot_completed": len(attempts) == 1 and attempts[0]["completed"],
                                    "all_selected_attempted": all(case.get("raw_output") for case in requested)}
        except (OSError, subprocess.SubprocessError, ValueError) as exc:
            report["runs"][arch] = {"completed": False, "boots": attempts, "error": str(exc)}
            print(f"{arch}: {exc}", file=sys.stderr)
        json_write(root / "result.json", report)
    return 0 if all(run["completed"] and run["all_selected_attempted"]
                    for run in report["runs"].values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
