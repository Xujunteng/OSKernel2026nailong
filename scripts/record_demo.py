#!/usr/bin/env python3
"""Capture actual commands as asciicast v2, then render their output as MP4.

The movie is a terminal-output replay, not a desktop screen recording or score.
Pillow and FFmpeg are optional host dependencies; the cast uses only stdlib.
"""
import argparse
import codecs
import hashlib
import json
import math
import os
from pathlib import Path
import re
import selectors
import shlex
import shutil
import signal
import subprocess
import sys
import time

from elfcheck import inspect_elf
from smoke import run_boot
from validate import ARCHES, ROOT, expected_failure, root_boot, root_make, source_identity


def record(out, hold):
    start = time.monotonic()
    header = {"version": 2, "width": 120, "height": 33, "timestamp": int(time.time()),
              "title": "Nailong: actual dual-architecture boot output replay",
              "source": source_identity(ROOT)}
    events = []
    cast = out / "session.cast"
    with cast.open("w") as stream:
        stream.write(json.dumps(header) + "\n")

        def emit(text):
            event = [round(time.monotonic() - start, 6), "o", text]
            events.append(event)
            stream.write(json.dumps(event, ensure_ascii=False) + "\n")
            stream.flush()
            sys.stdout.write(text)
            sys.stdout.flush()

        def command(args):
            emit("\n$ " + shlex.join(args) + "\n")
            process = subprocess.Popen(args, cwd=ROOT, stdout=subprocess.PIPE,
                                       stderr=subprocess.STDOUT, start_new_session=True)
            captured = bytearray()
            deadline = time.monotonic() + 60
            decoder = codecs.getincrementaldecoder("utf-8")("replace")
            selector = selectors.DefaultSelector()
            selector.register(process.stdout, selectors.EVENT_READ)
            try:
                while selector.get_map():
                    if time.monotonic() >= deadline:
                        raise TimeoutError("demo command timeout")
                    for key, _ in selector.select(timeout=.1):
                        data = os.read(key.fileobj.fileno(), 4096)
                        if not data:
                            selector.unregister(key.fileobj)
                            continue
                        captured.extend(data)
                        emit(decoder.decode(data))
                emit(decoder.decode(b"", final=True))
                code = process.wait(timeout=5)
            finally:
                selector.close()
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                process.stdout.close()
            emit(f"[demo] exit={code}; command completed\n")
            if code != 0:
                raise RuntimeError("demo command did not produce the required actual result")
            time.sleep(hold)

        def fault(arch):
            target, binary, _ = ARCHES[arch]
            command(root_make(target, "FEATURES=boot-fault", "CH5_INIT_APP=forkexec",
                              "SMOKE_PROFILE=ch5-forkexec"))
            args = root_boot(arch)
            emit("\n$ " + shlex.join(args) + "\n")
            result = run_boot(args, 15, out / f"fault-{arch}.log", arch)
            emit(result.output.decode(errors="replace"))
            valid = expected_failure("fault", arch, result.output, result.timed_out,
                                     result.returncode, inspect_elf(ROOT / binary, arch))
            emit(f"[demo] QEMU exit={result.returncode}; expected illegal instruction: {valid}\n")
            if not valid:
                raise RuntimeError(f"unexpected fault result: {arch}")
            time.sleep(hold)

        emit("[demo] Actual command output replay. Local boot self-tests, not official scores.\n")
        emit(f"[demo] source commit={header['source']['commit']} dirty={header['source']['dirty']}\n")
        time.sleep(hold)
        try:
            command(root_make("smoke", "FEATURES=", "CH5_INIT_APP=forkexec", "SMOKE_PROFILE=ch5-forkexec"))
            command(root_make("smoke-la", "FEATURES="))
            fault("riscv64")
            fault("loongarch64")
        finally:
            # Do not leave fault binaries as the developer's default artifacts.
            command(root_make("-k", "smoke", "smoke-la", "FEATURES=", "CH5_INIT_APP=forkexec",
                              "SMOKE_PROFILE=ch5-forkexec"))
        emit("[demo] Normal artifacts restored. Team review and official tests still required.\n")
        time.sleep(hold)
    return header, events, time.monotonic() - start


def record_disk_runs(out, rv_run, la_run):
    """Replay excerpts from independently validated, same-source RV/LA boots."""
    reports = []
    for run, arch, batch, exited in (
        (rv_run, "riscv64", "rv-batch", "exited"),
        (la_run, "loongarch64", "la-batch", "reaped"),
    ):
        report = json.loads((run / "result.json").read_text(encoding="utf-8"))
        source = report.get("source_revision", "")
        cases = report.get("cases", [])
        if (report.get("pass") is not True or report.get("qemu_returncode") != 0
                or report.get("timed_out") is not False or report.get("source_dirty") is not False
                or not re.fullmatch("[0-9a-f]{40}", source)
                or [(case["path"], case["pid"], case["exit_code"]) for case in cases]
                != [("/musl/basic/write", 1, 0), ("/musl/basic/getpid", 2, 0)]):
            raise ValueError(f"{arch} requires two successful cases from a clean source revision")
        raw = (run / "serial.log").read_bytes()
        lines = raw.decode("utf-8", errors="replace").splitlines()
        expected = (
            f"[boot] arch={arch}",
            "========== START test_write ==========",
            "Hello operating system contest.",
            "========== END test_write ==========",
            f"[{batch}] {exited} pid=1 path=/musl/basic/write code=0",
            "========== START test_getpid ==========",
            "getpid success.", "pid = 2",
            "========== END test_getpid ==========",
            f"[{batch}] {exited} pid=2 path=/musl/basic/getpid code=0",
            f"[{batch}] shutdown after 2 cases",
        )
        if any(lines.count(line) != 1 for line in expected):
            raise ValueError(f"{arch} is missing unique serial evidence")
        indexes = [lines.index(line) for line in expected]
        if indexes != sorted(indexes):
            raise ValueError(f"{arch} serial evidence is out of order")
        command = report["command"].copy()
        command[1] = "scripts/" + Path(command[1]).name
        image = report["image"]
        command = [arg.replace(image.replace(",", ",,"), Path(image).name.replace(",", ",,"))
                   for arg in command]
        reports.append((arch, source, tuple(lines[i] for i in indexes), command, {
            "serial_sha256": hashlib.sha256(raw).hexdigest(),
            "qemu_returncode": report["qemu_returncode"],
            "cases": cases,
        }))
    if reports[0][1] != reports[1][1]:
        raise ValueError("RV and LA results must use the same source revision")

    header = {"version": 2, "width": 120, "height": 33, "timestamp": int(time.time()),
              "title": "Nailong | dual-architecture disk tests",
              "subtitle": "Local QEMU disk tests | selected serial lines | replay time",
              "source": {"commit": reports[0][1], "dirty": False},
              "evidence": {arch: evidence for arch, _, _, _, evidence in reports}}
    events = [[0.0, "o", f"NAILONG | Historical disk tests | source {reports[0][1][:12]}\n"]]
    elapsed = 2.0
    for arch, _, lines, command, evidence in reports:
        events.append([elapsed, "o", f"\n{arch} | captured QEMU command (local paths shortened)\n"])
        elapsed += 1
        events.append([elapsed, "o", "$ " + shlex.join(command) + "\n"])
        elapsed += 1
        for line in lines:
            events.append([elapsed, "o", line + "\n"])
            elapsed += .65
        events.append([elapsed, "o", f"[demo] QEMU process exit={evidence['qemu_returncode']}\n"])
        elapsed += 3
    out.mkdir(parents=True, exist_ok=True)
    with (out / "session.cast").open("w", encoding="utf-8") as stream:
        for row in (header, *events):
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
    (out / "metadata.json").write_text(json.dumps(
        {"source": header["source"], "evidence": header["evidence"], "is_official_score": False,
         "kind": "actual-disk-test-output-replay", "duration_seconds": elapsed}, indent=2
    ) + "\n", encoding="utf-8")
    return header, events, elapsed


def render(out, header, events, duration):
    from PIL import Image, ImageDraw, ImageFont
    ffmpeg = shutil.which("ffmpeg")
    if not ffmpeg:
        raise RuntimeError("FFmpeg missing; the actual session.cast is still available")
    font_info = subprocess.check_output(
        ["fc-match", "-f", "%{file}\n%{index}\n", "Noto Sans Mono CJK SC"], text=True).splitlines()
    font_index = int(font_info[1].split(",")[0])
    font = ImageFont.truetype(font_info[0], 17, index=font_index)
    title_font = ImageFont.truetype(font_info[0], 21, index=font_index)
    movie = out / "demo.mp4"
    fps = 12
    args = [ffmpeg, "-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo",
            "-pixel_format", "rgb24", "-video_size", "1280x720", "-framerate", str(fps),
            "-i", "pipe:0", "-an", "-c:v", "libx264", "-preset", "fast", "-crf", "22",
            "-pix_fmt", "yuv420p", "-movflags", "+faststart", str(movie)]
    ansi = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")
    terminal, index = "", 0
    with (out / "render.log").open("wb") as log:
        process = subprocess.Popen(args, stdin=subprocess.PIPE, stderr=log)
        try:
            for frame in range(math.ceil(duration * fps)):
                now = frame / fps
                while index < len(events) and events[index][0] <= now:
                    terminal += events[index][2]
                    index += 1
                visible = ansi.sub("", terminal).replace("\r\n", "\n").replace("\r", "\n")
                wrapped = []
                for line in visible.splitlines():
                    wrapped.extend([line[n:n + 120] for n in range(0, len(line), 120)] or [""])
                image = Image.new("RGB", (1280, 720), "#101722")
                draw = ImageDraw.Draw(image)
                draw.rectangle((0, 0, 1280, 66), fill="#1c293b")
                draw.text((24, 12), "NAILONG | REAL QEMU OUTPUT REPLAY", font=title_font, fill="#e7edf5")
                subtitle = header.get("subtitle", "Local boot self-tests; no official score")
                draw.text((24, 42), f"{now:5.1f}s  |  {subtitle}", font=font,
                          fill="#a6b6cc")
                for row, line in enumerate(wrapped[-33:]):
                    color = "#e7edf5"
                    if "PANIC:" in line or line.startswith("FAIL:"):
                        color = "#ffb3a7"
                    elif "PASS:" in line or line.startswith("[demo]"):
                        color = "#9de7bf"
                    draw.text((24, 78 + 19 * row), line, font=font, fill=color)
                if frame == int(fps * (duration - 1)):
                    image.save(out / "preview.png")
                process.stdin.write(image.tobytes())
            process.stdin.close()
            if process.wait(timeout=60) != 0:
                raise RuntimeError("FFmpeg failed; see render.log")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
    metadata = {"source": header["source"],
        "duration_seconds": duration, "frames_per_second": fps,
        "kind": "actual-command-output-replay", "is_official_score": False}
    if "evidence" in header:
        metadata.update(kind="actual-disk-test-output-replay", evidence=header["evidence"])
    (out / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    return movie


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--hold", type=float, default=2.5)
    parser.add_argument("--cast-only", action="store_true")
    parser.add_argument("--rv-run", type=Path, help="a successful RV two-case evidence directory")
    parser.add_argument("--la-run", type=Path, help="a successful LA two-case evidence directory")
    args = parser.parse_args()
    if not math.isfinite(args.hold) or not 0 <= args.hold <= 10:
        parser.error("hold must be between 0 and 10 seconds")
    if bool(args.rv_run) != bool(args.la_run):
        parser.error("--rv-run and --la-run must be used together")
    out = (args.out or (ROOT / ("build/disk-demo" if args.rv_run else "build/demo"))).resolve()
    if (args.rv_run and out.parent != ROOT / "build") or (not args.rv_run and out != ROOT / "build/demo"):
        parser.error("use build/demo for boot replay or a directory directly under build/ for disk replay")
    try:
        if args.rv_run:
            header, events, duration = record_disk_runs(out, args.rv_run, args.la_run)
        else:
            out.mkdir(parents=True, exist_ok=True)
            header, events, duration = record(out, args.hold)
        result = out / "session.cast" if args.cast_only else render(out, header, events, duration)
        print(f"Demo captured: {result}")
        return 0
    except (OSError, ValueError, KeyError, TypeError, RuntimeError, TimeoutError,
            subprocess.SubprocessError, ImportError) as error:
        print(f"Demo failed: {error}; any captured output remains in {out}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
