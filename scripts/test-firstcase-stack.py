#!/usr/bin/env python3
"""Exercise the disk ELF loader with an explicitly synthetic argc/argv probe.

This loader regression builds a dedicated kernel with FEATURES=disk-firstcase
and boots it against a local synthetic disk. No mounts or external images
are needed.
"""

from __future__ import annotations

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys


def run(args: list[str], root: Path) -> None:
    subprocess.run(args, cwd=root, check=True)


def main() -> int:
    root = Path(__file__).resolve().parents[1]
    work = root / "build" / "stack-probe"
    source = root / "tests" / "fixtures" / "firstcase_stack.rs"
    firmware = Path(os.environ.get("SBI", "/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin"))
    for tool in ["rustc", "mke2fs", "make"]:
        if shutil.which(tool) is None:
            raise RuntimeError(f"required tool not found: {tool}")
    if not firmware.is_file():
        raise RuntimeError(f"set SBI to a real OpenSBI firmware file: {firmware}")
    work.mkdir(parents=True, exist_ok=True)
    filesystem = work / "root"
    basic = filesystem / "musl" / "basic"
    basic.mkdir(parents=True, exist_ok=True)
    elf = work / "stack-probe.elf"
    run(["rustc", "--edition=2024", "--target", "riscv64gc-unknown-none-elf",
         "-C", "panic=abort", "-C", "opt-level=2", "-C", "relocation-model=static",
         "-C", "link-arg=--entry=_start", str(source), "-o", str(elf)], root)
    shutil.copyfile(elf, basic / "write")
    # C's sample API requires 154 bytes. These deliberately synthetic bytes are
    # solely for this local fixture; the official-image smoke uses its real hash.
    sample = b"SYNTHETIC STACK PROBE FIXTURE; NOT AN OFFICIAL TEST SCRIPT.\n"
    (filesystem / "musl" / "basic_testcode.sh").write_bytes(sample.ljust(154, b"#"))
    image = work / "stack-probe.img"
    with image.open("wb") as output:
        output.truncate(16 * 1024 * 1024)
    run(["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-O",
         "^metadata_csum,^64bit", "-d", str(filesystem), str(image)], root)
    kernel = root / "build" / "kernels" / "stack-probe.elf"
    target_dir = root / "target" / "stack-probe"
    run(["make", "build", "FEATURES=disk-firstcase", "CH5_INIT_APP=forkexec",
         f"RV_TARGET_DIR={target_dir}", f"RV_KERNEL={kernel}"], root)
    command = ["sh", "scripts/qemu.sh", "-global", "virtio-mmio.force-legacy=true",
               "-drive", f"file={image},if=none,format=raw,id=x0,readonly=on",
               "-device", "virtio-blk-device,drive=x0"]
    env = dict(os.environ, SBI=str(firmware), KERNEL=str(kernel))
    result = subprocess.run(command, cwd=root, env=env, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, timeout=20)
    log = work / "stack-probe.log"
    log.write_bytes(result.stdout)
    text = result.stdout.decode("utf-8", errors="replace").replace("\r", "")
    # This probe has different bytes from the contest ELF at the same disk path.
    # Hash the local compiled binary independently of the kernel implementation.
    probe_bytes = elf.read_bytes()
    digest = hashlib.sha256(probe_bytes).hexdigest()
    load_records = [line for line in text.splitlines() if line.startswith("[firstcase] loaded ")]
    expected_load = f"[firstcase] loaded path=/musl/basic/write bytes={len(probe_bytes)} sha256={digest}"
    if load_records != [expected_load]:
        raise RuntimeError(f"stack probe ELF length or digest differs from its build; inspect {log}")
    required = ["STACK PROBE PASS\n", "[firstcase] user exited code=0\n",
                "#### OS COMP TEST GROUP END basic-musl ####\n",
                "[ch5] init exited code=0\n"]
    if result.returncode != 0 or any(text.count(marker) != 1 for marker in required):
        raise RuntimeError(f"stack probe failed (QEMU={result.returncode}); inspect {log}")
    diagnostics = text.replace("[disk] missing path rejected: NotFound", "")
    if any(bad in diagnostics.lower() for bad in ["panic", "rejected", "failed:"]):
        raise RuntimeError(f"stack probe emitted a failure diagnostic; inspect {log}")
    print(f"PASS: synthetic U-mode argc/argv/stack + write/exit probe; log: {log}")
    print(f"Probe kernel: {kernel}")
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        raise SystemExit(1)
