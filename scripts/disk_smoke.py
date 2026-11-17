#!/usr/bin/env python3
"""Boot the read-only disk probe and verify bytes exported by the kernel."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
EXPECTED_SIZE = 154
EXPECTED_SHA256 = "640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7"
MISSING = b"[ext4] error path=/musl/__nailong_missing_file__ error=NotFound expected=true"


def decode_export(log, label):
    """Reject incomplete, duplicate, reordered or malformed serial exports."""
    prefix = b"[disk] " + label.encode()
    lines = log.replace(b"\r\n", b"\n").splitlines()
    begins = [i for i, line in enumerate(lines) if line.startswith(prefix + b" begin")]
    ends = [i for i, line in enumerate(lines) if line == prefix + b" end"]
    if len(begins) != 1 or len(ends) != 1 or begins[0] >= ends[0]:
        raise ValueError(f"{label}: missing or duplicate export boundaries")
    begin, end = begins[0], ends[0]
    header = re.fullmatch(re.escape(prefix) + rb" begin len=([0-9]+)", lines[begin])
    if header is None:
        raise ValueError(f"{label}: invalid length header")
    data = bytearray()
    pattern = re.escape(prefix) + rb" hex offset=([0-9a-f]{8}) ([0-9a-f]+)"
    for line in lines[begin + 1:end]:
        match = re.fullmatch(pattern, line)
        if match is None or int(match[1], 16) != len(data):
            raise ValueError(f"{label}: malformed or noncontiguous hex record")
        chunk = bytes.fromhex(match[2].decode())
        if not 1 <= len(chunk) <= 32:
            raise ValueError(f"{label}: invalid chunk length")
        data.extend(chunk)
    if len(data) != int(header[1]):
        raise ValueError(f"{label}: incomplete exported bytes")
    return bytes(data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=Path("build/disk-readonly"))
    parser.add_argument("--sector-only", action="store_true")
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    out = args.output.resolve()
    image = args.image.expanduser().resolve(strict=True)
    out.mkdir(parents=True, exist_ok=True)
    result = {"pass": False, "image": str(image), "sector_lba": 2, "sector_offset": 1024}
    try:
        # Snapshot the reference before the guest runs. Never open the image
        # writable and never supply file bytes to the guest or to the kernel ELF.
        before = image.stat()
        with image.open("rb") as source:
            source.seek(1024)
            reference = source.read(512)
        if len(reference) != 512:
            raise ValueError("image does not contain LBA 2")
        (out / "host-sector.bin").write_bytes(reference)
        command = ["sh", "scripts/qemu.sh",
                   "-drive", f"file={image},format=raw,if=none,id=rvdisk0,readonly=on",
                   "-device", "virtio-blk-device,drive=rvdisk0,id=rvdisk"]
        supervised = [sys.executable, "scripts/smoke.py", "--arch", "riscv64",
                      "--timeout", str(args.timeout), "--log", str(out / "serial.log"),
                      "--", *command]
        (out / "command.txt").write_text("cd " + shlex.quote(str(ROOT)) + "\n" + shlex.join(command) + "\n")
        (out / "command.json").write_text(json.dumps({"cwd": str(ROOT), "boot": command,
            "supervised": supervised, "environment": {key: os.environ.get(key) for key in ["QEMU", "SBI", "KERNEL"]}}, indent=2) + "\n")
        boot = subprocess.run(supervised, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              timeout=args.timeout + 10)
        (out / "smoke.log").write_bytes(boot.stdout)
        sys.stdout.write(boot.stdout.decode(errors="replace"))
        result["boot_supervisor_exit_code"] = boot.returncode
        if boot.returncode != 0:
            raise ValueError("kernel boot failed; inspect serial.log and smoke.log")
        log = (out / "serial.log").read_bytes()
        if b"[disk] validation complete" not in log:
            raise ValueError("missing disk validation completion marker")
        sector = decode_export(log, "sector")
        (out / "kernel-sector.bin").write_bytes(sector)
        result.update(sector_length=len(sector), sector_equal=sector == reference,
                      sector_sha256=hashlib.sha256(sector).hexdigest())
        if sector != reference:
            raise ValueError("kernel sector differs from Ubuntu image bytes")
        if b"[disk] out-of-range read rejected: OutOfRange" not in log:
            raise ValueError("out-of-range block request was not rejected")
        print("PASS: LBA 2, all 512 bytes equal the host reference")
        if not args.sector_only:
            data = decode_export(log, "file")
            # Only the serial export supplies these bytes; host hashlib performs
            # the independent check against the user-provided expected digest.
            (out / "kernel-basic_testcode.sh").write_bytes(data)
            sha = hashlib.sha256(data).hexdigest()
            result.update(file_length=len(data), file_sha256=sha,
                          expected_file_length=EXPECTED_SIZE, expected_file_sha256=EXPECTED_SHA256,
                          missing_path_error=MISSING in log)
            if len(data) != EXPECTED_SIZE or sha != EXPECTED_SHA256:
                raise ValueError("kernel file length or SHA-256 does not match")
            if MISSING not in log:
                raise ValueError("missing-path probe did not return NotFound")
            print(f"PASS: file length={len(data)}, sha256={sha}; missing path=NotFound")
        after = image.stat()
        unchanged = all(getattr(before, key) == getattr(after, key)
                        for key in ["st_dev", "st_ino", "st_size", "st_mtime_ns"])
        result["image_stat_unchanged"] = unchanged
        if not unchanged:
            raise ValueError("image identity, size or modification time changed")
        result["pass"] = True
        return 0
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        result["error"] = str(error)
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    finally:
        (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    raise SystemExit(main())
