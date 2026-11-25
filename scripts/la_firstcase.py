#!/usr/bin/env python3
"""Boot the LoongArch kernel with C's read-only disk and check the guest syscall trace."""
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import run_boot
from scripts.source_identity import source_identity


def validate(serial, fixture, second=None, *, backend_readonly=True):
    """Consume one boot transcript in order, binding each exit to the ELF that ran."""
    lines = serial.decode("ascii", errors="backslashreplace").splitlines()
    records = iter(line for line in lines if line and line != "[boot] bss/data ok"
                   and not line.startswith(("[boot] rust_main ", "[ext4] ")))

    def expect(expected):
        actual = next(records, None)
        if actual != expected:
            raise ValueError(f"expected {expected!r}, got {actual!r}")

    def capture(pattern):
        actual = next(records, "")
        match = re.fullmatch(pattern, actual)
        if not match:
            raise ValueError(f"expected {pattern!r}, got {actual!r}")
        return match.groups()

    expect("[boot] arch=loongarch64")
    expect("[boot] ready")
    readonly = "true" if backend_readonly else "false"
    expect(f"[la-disk] virtio-blk-pci readonly={readonly} sectors={fixture['image_bytes'] // 512}")
    if second is not None:
        expect("#### OS COMP TEST GROUP START basic-musl ####")
    cases = []
    programs = [fixture["program"]] if second is None else [fixture["program"], second]
    for pid, program in enumerate(programs, start=1):
        path, length, digest = capture(r"\[la-firstcase\] loaded path=(\S+) bytes=(\d+) sha256=([a-f0-9]{64})")
        if (path, int(length), digest) != (program["path"], program["bytes"], program["sha256"]):
            raise ValueError(f"guest disk ELF differs from {program['path']}")
        entry, sp = capture(r"\[la-firstcase\] user entry=(0x[0-9a-f]+) sp=(0x[0-9a-f]+)")
        if int(entry, 16) == 0 or int(sp, 16) == 0 or int(sp, 16) % 16:
            raise ValueError(f"invalid user entry or stack for {path}")
        expect("[la-firstcase] syscall=write from_plv=3")
        name = Path(path).name
        expect(f"========== START test_{name} ==========")
        if name == "write":
            expect("Hello operating system contest.")
        elif name == "getpid":
            expect("getpid success.")
            expect(f"pid = {pid}")
        else:
            raise ValueError(f"unexpected test {name}")
        expect(f"========== END test_{name} ==========")
        plv, code = capture(r"\[la-firstcase\] syscall=exit from_plv=(\d+) code=(-?\d+)")
        if (int(plv), int(code)) != (3, 0):
            raise ValueError(f"{path} exited from PLV {plv} with code {code}")
        if name == "getpid":
            expect(f"[la-firstcase] syscall=getpid from_plv=3 pid={pid}")
        case = {"path": path, "elf_bytes": int(length), "sha256": digest,
                "entry": entry, "sp": sp, "user_plv": int(plv), "exit_code": int(code)}
        if second is not None:
            child, reaped_path, status = capture(r"\[la-batch\] reaped pid=(\d+) path=(\S+) code=(-?\d+)")
            if (int(child), reaped_path, int(status)) != (pid, path, int(code)):
                raise ValueError(f"kernel exit record disagrees with {path} process {pid}")
            case["pid"] = int(child)
        cases.append(case)
    if second is not None:
        expect("#### OS COMP TEST GROUP END basic-musl ####")
        expect("[la-batch] shutdown after 2 cases")
    if (extra := next(records, None)) is not None:
        raise ValueError(f"unexpected serial record after completion: {extra!r}")
    return cases


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--timeout", type=float, default=15)
    parser.add_argument("--two-cases", action="store_true", help="run write then getpid in one boot")
    args = parser.parse_args()
    (ROOT / "build").mkdir(exist_ok=True)
    # Keep concurrent/retried runs independent, including early failure evidence.
    out = Path(tempfile.mkdtemp(prefix="la-two-cases-" if args.two_cases else "la-firstcase-", dir=ROOT / "build"))
    print(f"Run evidence: {out}", flush=True)
    report = {"pass": False}
    try:
        fixture = json.loads((ROOT / "tools/loongarch-firstcase-fixture.json").read_text())
        second = None
        if args.two_cases:
            second = json.loads((ROOT / "tools/loongarch-secondcase-fixture.json").read_text())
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
        source = source_identity(ROOT)
        report.update(image=str(image), image_sha256=fixture["image_sha256"],
                      kernel=str(kernel), kernel_sha256=sha256(kernel), command=command,
                      source_revision=source["commit"], source_dirty=source["dirty"],
                      source_sha256=source["sha256"])
        result = run_boot(command, args.timeout, out / "serial.log", arch="loongarch64")
        sys.stdout.buffer.write(result.output)
        sys.stdout.buffer.flush()
        report.update(qemu_returncode=result.returncode, timed_out=result.timed_out)
        if not result.passed:
            raise ValueError(result.reason)
        cases = validate(result.output, fixture, second)
        end = image.stat()
        if (end.st_dev, end.st_ino, end.st_size, end.st_mtime_ns) != (stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns):
            raise ValueError("disk changed during the run")
        report["pass"] = True
        if args.two_cases:
            report["cases"] = cases
            print("PASS: write exited 0, getpid ran as PID 2 and exited 0, then QEMU shut down")
        else:
            case = cases[0]
            report.update(guest_write_bytes=case["elf_bytes"], guest_write_sha256=case["sha256"],
                          user_plv=case["user_plv"], user_exit=case["exit_code"])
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
