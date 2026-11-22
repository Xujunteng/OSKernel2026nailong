#!/usr/bin/env python3
"""Boot the LoongArch kernel with C's read-only disk and check the guest syscall trace."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import run_boot


def validate(serial, fixture):
    program = fixture["program"]
    lines = serial.splitlines()
    loaded = f"[la-firstcase] loaded path={program['path']} bytes={program['bytes']} sha256={program['sha256']}"
    markers = [
        b"[boot] arch=loongarch64",
        b"[boot] ready",
        f"[la-disk] virtio-blk-pci readonly=true sectors={fixture['image_bytes'] // 512}".encode(),
        loaded.encode(),
        b"[la-firstcase] syscall=write from_plv=3",
        b"========== START test_write ==========",
        b"Hello operating system contest.",
        b"========== END test_write ==========",
        b"[la-firstcase] syscall=exit from_plv=3 code=0",
    ]
    positions = []
    for record in markers:
        if lines.count(record) != 1:
            raise ValueError(f"missing or repeated serial record: {record.decode()}")
        positions.append(lines.index(record))
    if positions != sorted(positions):
        raise ValueError("guest disk load, PLV3 writes and exit are out of order")
    for prefix in (b"[la-firstcase] loaded ", b"[la-firstcase] syscall=exit "):
        if sum(line.startswith(prefix) for line in lines) != 1:
            raise ValueError(f"conflicting records: {prefix.decode()}")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    (ROOT / "build").mkdir(exist_ok=True)
    # Keep concurrent/retried runs independent, including early failure evidence.
    out = Path(tempfile.mkdtemp(prefix="la-firstcase-", dir=ROOT / "build"))
    print(f"Run evidence: {out}", flush=True)
    report = {"pass": False}
    try:
        fixture = json.loads((ROOT / "tools/loongarch-firstcase-fixture.json").read_text())
        if not args.image:
            raise ValueError("set LA_IMAGE to the pre-20250615 sdcard-la.img")
        image = Path(args.image).expanduser().resolve(strict=True)
        stat = image.stat()
        if stat.st_size != fixture["image_bytes"] or sha256(image) != fixture["image_sha256"]:
            raise ValueError("disk does not match C's LoongArch fixture")
        kernel = Path(os.environ["KERNEL_LA"]).resolve(strict=True)
        service = "file=" + str(image).replace(",", ",,") + ",if=none,format=raw,readonly=on,id=firstcase"
        command = ["sh", str(ROOT / "scripts/qemu-la.sh"), "-drive", service,
                   "-device", "virtio-blk-pci,drive=firstcase,disable-legacy=on"]
        report.update(image=str(image), image_sha256=fixture["image_sha256"],
                      kernel=str(kernel), kernel_sha256=sha256(kernel), command=command,
                      source_revision=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
                      source_dirty=bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT)))
        result = run_boot(command, args.timeout, out / "serial.log", arch="loongarch64")
        sys.stdout.buffer.write(result.output)
        sys.stdout.buffer.flush()
        report.update(qemu_returncode=result.returncode, timed_out=result.timed_out)
        if not result.passed:
            raise ValueError(result.reason)
        validate(result.output, fixture)
        end = image.stat()
        if (end.st_dev, end.st_ino, end.st_size, end.st_mtime_ns) != (stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns):
            raise ValueError("disk changed during the run")
        report.update({"pass": True, "guest_write_bytes": fixture["program"]["bytes"],
                       "guest_write_sha256": fixture["program"]["sha256"], "user_plv": 3, "user_exit": 0})
        print("PASS: verified the guest disk ELF, PLV3 write output, exit 0 and QEMU shutdown")
        return 0
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        report["error"] = str(error)
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    finally:
        (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    raise SystemExit(main())
