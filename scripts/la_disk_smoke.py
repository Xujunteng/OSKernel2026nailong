#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Compare bytes from the LA VirtIO PCI/EXT4 probe with read-only host exports."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from la_platform import disk_args
from scripts.firstcase import decode_hex_export
from scripts.la_firstcase import sha256
from scripts.smoke import run_boot
from scripts.source_identity import source_identity

MISSING = "/musl/__nailong_missing_file__"


def fixture_json(name):
    return json.loads((ROOT / "tools" / name).read_text())


def export_host(image, out, fixture, files):
    """Read the original raw sector and export EXT4 files using debugfs read-only."""
    sector = fixture["sector"]
    with image.open("rb") as stream:
        stream.seek(sector["offset_bytes"])
        (out / "host-sector").write_bytes(stream.read(sector["bytes"]))
    with (out / "debugfs.log").open("wb") as log:
        for label, item in files:
            subprocess.run(
                ["debugfs", "-R", f"dump {item['path']} host-{label}", str(image)],
                cwd=out, stdout=log, stderr=subprocess.STDOUT, check=True, timeout=30,
            )


def verify_guest(serial, out, fixture, files, records):
    lines = serial.splitlines()
    readonly = f"[la-disk] virtio-blk-pci readonly=true sectors={fixture['image_bytes'] // 512}"
    markers = ["[boot] ready", readonly]

    for label, item in [("sector", fixture["sector"]), *files]:
        markers.extend((f"[disk] {label} begin len={item['bytes']}", f"[disk] {label} end"))
        host = (out / f"host-{label}").read_bytes()
        guest = decode_hex_export(serial, label, item["bytes"])
        (out / f"guest-{label}").write_bytes(guest)
        record = {
            "bytes": len(guest), "host_bytes": len(host),
            "host_sha256": hashlib.sha256(host).hexdigest(),
            "guest_sha256": hashlib.sha256(guest).hexdigest(),
            "byte_equal": guest == host,
        }
        if label == "sector":
            record["lba"] = item["lba"]
        else:
            record["path"] = item["path"]
        records[label] = record
        if record["host_bytes"] != item["bytes"] or record["host_sha256"] != item["sha256"]:
            raise ValueError(f"host {label} differs from the pinned fixture")
        if not record["byte_equal"]:
            raise ValueError(f"guest {label} differs from the independent host export")

    markers.extend((f"[disk] missing path rejected: NotFound path={MISSING}",
                    "[disk] LA sample export complete"))
    positions = []
    for marker in markers:
        encoded = marker.encode()
        if lines.count(encoded) != 1:
            raise ValueError(f"missing or duplicate serial record: {marker}")
        positions.append(lines.index(encoded))
    if positions != sorted(positions):
        raise ValueError("LA disk probe records are out of order")


def image_identity(image):
    stat = image.stat()
    return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--timeout", type=float, default=15)
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be finite and positive")

    evidence = ROOT / "build/la-disk"
    evidence.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="run-", dir=evidence))
    print(f"Run evidence: {out}", flush=True)
    report = {"pass": False, "image": args.image, "exports": {}}
    try:
        if not args.image:
            raise ValueError("set LA_IMAGE to the pre-20250615 sdcard-la.img path")
        image = Path(args.image).expanduser().resolve()
        if not image.is_file():
            raise ValueError(f"disk image does not exist or is not a regular file: {image}")
        report["image"] = str(image)
        fixture = fixture_json("loongarch-firstcase-fixture.json")
        files = (
            ("script", fixture["sample"]),
            ("write", fixture["program"]),
            ("getpid", fixture_json("loongarch-secondcase-fixture.json")),
        )
        before = image_identity(image)
        if before[2] != fixture["image_bytes"]:
            raise ValueError("disk size does not match the pinned LoongArch fixture")
        report["image_sha256_before"] = sha256(image)
        if report["image_sha256_before"] != fixture["image_sha256"]:
            raise ValueError("disk SHA-256 does not match the pinned LoongArch fixture")
        try:
            export_host(image, out, fixture, files)
            kernel = Path(os.environ["KERNEL_LA"]).resolve(strict=True)
            command = ["env", f"KERNEL_LA={kernel}", "sh", str(ROOT / "scripts/qemu-la.sh"), *disk_args(image)]
            report.update(source=source_identity(ROOT), kernel=str(kernel),
                          kernel_sha256=sha256(kernel), command=command)
            boot = run_boot(command, args.timeout, out / "serial.log", arch="loongarch64")
            report.update(qemu_returncode=boot.returncode, timed_out=boot.timed_out)
            if not boot.passed:
                raise ValueError(boot.reason)
            verify_guest(boot.output, out, fixture, files, report["exports"])
            report.update(missing_path=MISSING, missing_path_error="NotFound")
        finally:
            report["image_sha256_after"] = sha256(image)
            report["image_stat_unchanged"] = image_identity(image) == before
            if (report["image_sha256_after"] != report["image_sha256_before"]
                    or not report["image_stat_unchanged"]):
                raise ValueError("original disk changed during the test")

        report["pass"] = True
        print("PASS: LA LBA 2 and three files match host bytes and fixture SHA-256. "
              "NotFound, QEMU shutdown and unchanged image verified.")
        return 0
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        report["error"] = str(error)
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    finally:
        (out / "result.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    raise SystemExit(main())
