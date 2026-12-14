#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Exercise official group discovery with read-only fixtures and disposable media."""
import argparse
import os
from pathlib import Path
import re
import subprocess
import time

from static_disk_probe import ARCH, digest
from test_inventory import Image, json_write

ROOT = Path(__file__).resolve().parents[1]
LIBCS = ("musl", "glibc")
NAMES = ("close_range01", "close_range02")


def fixture(image, out, original):
    # Copy only from debugfs in read-only mode. Never write to the source disk.
    root = out / "root"
    probe = b'echo "ENV $PWD LTP_DEV=[$LTP_DEV]"\n'
    probe += b'echo "SEARCH $PATH"\n'
    for libc in LIBCS:
        base = root / libc
        base.mkdir(parents=True)
        paths = ["busybox", *("lib/" + f for f in image.files(f"/{libc}/lib"))]
        if original:
            paths.extend(["ltp_testcode.sh", *("ltp/testcases/bin/" + n for n in NAMES)])
        else:
            # No original testcase is modified. Probe nested #!/bin/sh,
            # absolute helper lookup after chdir, arguments and libc isolation.
            helpers = base / "ltp/testcases/bin"
            helpers.mkdir(parents=True)
            (helpers / "shell-lib.sh").write_text(
                f'where() # comment before the body\n{{ echo "SOURCE {libc} $1"; }}\n'
            )
            nested = base / "nested.sh"
            nested.write_text('#!/bin/sh\ncd /tmp || exit 1\n. shell-lib.sh\nwhere "$1"\n')
            nested.chmod(0o755)
            (base / "ltp_testcode.sh").write_bytes(probe + b'./nested.sh "one argument"\n')
        (base / "after_testcode.sh").write_bytes(probe)
        for path in paths:
            dest = base / path
            dest.parent.mkdir(exist_ok=True, parents=True)
            src = f"/{libc}/{path}"
            data = image.debugfs("-R", f"cat {src}")
            if not data:
                raise ValueError(src)
            dest.write_bytes(data)
            stat = image.debugfs("-R", f"stat {src}")
            mode = re.search(rb"Mode:\s+([0-7]+)", stat)
            if not mode:
                raise ValueError(f"missing mode for {src}")
            dest.chmod(int(mode[1], 8) & 0o777)
    primary = out / "fixture.img"
    with primary.open("xb") as file:
        file.truncate(96 * 1024 * 1024)
    subprocess.run(["mke2fs", "-q", "-t", "ext4", "-b", "4096", "-d", root, primary],
                   check=True)
    return primary


def boot(arch, out, primary, mode):
    launcher = "qemu.sh" if arch == "rv" else "qemu-la.sh"
    cmd = ["sh", str(ROOT / "scripts" / launcher)]
    if arch == "rv":
        cmd.extend(["-m", "1G", "-nic", "none", "-global", "virtio-mmio.force-legacy=true"])

    def attach(disk, index, readonly):
        opts = "readonly=on" if readonly else "cache=writeback"
        spec = f"file={str(disk).replace(',', ',,')},format=raw,if=none,id=d{index},{opts}"
        dev = (f"virtio-blk-device,drive=d{index},bus=virtio-mmio-bus.{index}" if arch == "rv"
               else f"virtio-blk-pci,drive=d{index},disable-legacy=on")
        cmd.extend(["-drive", spec, "-device", dev])

    attach(primary, 0, True)
    aux = out / f"{mode}.img"
    before = after = None
    if mode != "single":
        with aux.open("xb") as file:
            file.truncate(512 * 1024 * 1024)
            if mode == "data":
                file.seek(512 * 1024 * 1024 - 1)
                file.write(b"X")
        before = digest(aux)
        attach(aux, 1, mode == "readonly")
    log = out / f"{mode}.log"
    start = time.monotonic()
    env = {**os.environ, "KERNEL" if arch == "rv" else "KERNEL_LA": str(ROOT / f"kernel-{arch}")}
    with log.open("wb") as stream:
        run = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, stdout=stream,
                             stderr=subprocess.STDOUT, timeout=120)
    elapsed = round(time.monotonic() - start, 3)
    if before:
        after = digest(aux)
    text = log.read_text(errors="replace")
    passed = (run.returncode == 0 and "[contest] finished all 4 scripts" in text
              and "panicked at" not in text)
    result = {}
    for libc in LIBCS:
        for group in ("ltp", "after"):
            path = f"/{libc}/{group}_testcode.sh"
            body = text.partition(f"[contest] running {path}\n")[2]
            body, end, _ = body.partition(f"[contest] finished {path}: exit 0")
            passed &= bool(end)
            if mode == "original" and group == "ltp":
                counts = [int(n) for n in re.findall(r"^passed\s+(\d+)$", body, re.M)]
                systems = re.findall(r"=== Testing on (\w+) ===", body)
                result[libc] = dict(passed=counts, filesystems=systems)
                passed &= ("Using test device LTP_DEV='/dev/vdb'" in body
                           and all(f"FAIL LTP CASE {n} : 0" in body for n in NAMES)
                           and bool(systems) and counts == [4 * len(systems), 11]
                           and not re.search(r"^(failed|broken|skipped|warnings)\s+[1-9]", body, re.M))
            else:
                value = "/dev/vdb" if group == "ltp" and mode == "blank" else ""
                passed &= f"ENV /{libc} LTP_DEV=[{value}]\n" in body
                search = "/bin:/sbin:/usr/bin:/usr/sbin"
                if group == "ltp":
                    search += f":/{libc}/ltp/testcases/bin"
                    passed &= f"SOURCE {libc} one argument" in body.splitlines()
                passed &= f"SEARCH {search}" in body.splitlines()
    if mode != "original":
        passed &= before == after
    print(arch, mode, elapsed, result, "PASS" if passed else "FAIL", flush=True)
    return dict(mode=mode, passed=passed, log=str(log), command=cmd, elapsed=elapsed,
                exit_code=run.returncode, aux_before=before, aux_after=after, results=result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=ARCH, required=True)
    parser.add_argument("--image", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--close-range", action="store_true",
                        help="requires high fd, CLONE_FILES and tmpfs size support")
    args = parser.parse_args()
    arch, out = args.arch, args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    src = Image(args.image, arch)
    primary = fixture(src, out, args.close_range)
    initial = digest(primary)
    modes = ("original",) if args.close_range else ("single", "readonly", "data", "blank")
    report = dict(arch=arch, source=digest(src.path), primary=initial,
                  kernel=digest(ROOT / f"kernel-{arch}"), runs=[])
    for mode in modes:
        entry = boot(arch, out, primary, mode)
        report["runs"].append(entry)
        json_write(out / "result.json", report)
        if not entry["passed"] or digest(primary) != initial:
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
