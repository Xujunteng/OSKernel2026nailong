#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Replay the same fd/cwd/VM and execve probe against two disk-suite checkouts."""
import argparse
import hashlib
from pathlib import Path
import subprocess
import sys

ARCH = {
    "rv": ("riscv64gc-unknown-none-elf", "/lib/ld-linux-riscv64-lp64d.so.1", 4096),
    "la": ("loongarch64-unknown-none", "/lib64/ld-linux-loongarch-lp64d.so.1", 16384),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--expect-execve", action="store_true")
    parser.add_argument("--record-locks", action="store_true")
    parser.add_argument("--file-leases", action="store_true")
    parser.add_argument("--hard-links", action="store_true")
    args = parser.parse_args()
    root = args.checkout.resolve(strict=True)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/c_process_vfs_probe.rs"
    sys.path.insert(0, str(root / "scripts"))
    from run_disk_suite import run
    from test_inventory import json_write
    from source_identity import source_identity

    results = {"source": source_identity(root), "arches": {}}
    for arch, (target, interp, align) in ARCH.items():
        output = out / arch
        disk_root = output / "root"
        for name in ("parent", "child"):
            (disk_root / name).mkdir(parents=True, exist_ok=True)
        cases = []
        for name, mode in (("vfs-review", None), ("exec-parent", "exec_parent"), ("exec-child", "exec_child")):
            elf = disk_root / name
            script = root / "tests/fixtures/c_vfs_probe.ld"
            flags = ["-pie", "-z", f"max-page-size={align}", "--hash-style=gnu", f"--dynamic-linker={interp}", f"-T{script}"]
            if arch == "rv":
                flags.extend(("-z", "now"))
            subprocess.run(["rustc", "--edition=2024", "--target", target, "-C", "panic=abort",
                            "-C", "opt-level=2", "-C", "relocation-model=pic",
                            *(f"-Clink-arg={flag}" for flag in flags),
                            *(["--cfg", mode] if mode else []),
                            *(["--cfg", "record_locks"] if args.record_locks else []),
                            *(["--cfg", "file_leases"] if args.file_leases and not mode else []),
                            *(["--cfg", "hard_links"] if args.hard_links else []),
                            str(fixture), "-o", str(elf)], check=True)
            if mode != "exec_child":
                data = elf.read_bytes()
                cases.append({"path": "/" + name, "name": name, "cwd": "/", "status": "not_run",
                              "order": len(cases) + 1, "argv": [], "bytes": len(data),
                              "sha256": hashlib.sha256(data).hexdigest()})
        image = output / "probe.img"
        with image.open("wb") as stream:
            stream.truncate(16 * 1024 * 1024)
        subprocess.run(["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-d", str(disk_root), str(image)], check=True)
        media = {"path": str(image), "sha256": hashlib.sha256(image.read_bytes()).hexdigest()}
        boot = run(arch, [({"arch": arch, "group": "basic", "libc": "musl", "cases": cases}, cases)], media, output / "boot", 30, None)
        results["arches"][arch] = {"boot": boot, "cases": cases}
        json_write(out / "result.json", results)

    expected = (b"VFS review execve retained cwd and ordinary fd and closed CLOEXEC"
                if args.expect_execve else b"VFS review execve unavailable at this commit")
    for arch, record in results["arches"].items():
        boot = record["boot"]
        checks = [b"VFS review shared offsets cwd mappings and exit verified", expected]
        record["passed"] = bool(boot["completed"] and boot["qemu_exit_code"] == 0 and
            all(case.get("elf_verified") and case["status"] == "exit_ok"
                and marker in Path(case["raw_output"]).read_bytes()
                for case, marker in zip(record["cases"], checks)))
        if record["passed"] and args.file_leases:
            raw = Path(record["cases"][0]["raw_output"]).read_bytes().splitlines()
            record["passed"] = b"VFS file lease break delivered SIGIO to twelve holders" in raw
        print(f"{arch} {'PASS' if record['passed'] else 'FAIL'}")
    json_write(out / "result.json", results)
    return not all(record["passed"] for record in results["arches"].values())


if __name__ == "__main__":
    raise SystemExit(main())
