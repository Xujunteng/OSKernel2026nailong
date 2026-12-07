#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Boot a synthetic VFS probe on RV and LA with independently built EXT4 images."""
import argparse
import hashlib
from pathlib import Path
import subprocess

from run_disk_suite import LA_RNG_ARGS, ROOT, RV_RNG_ARGS, run
from source_identity import source_identity
from test_inventory import json_write

CONFIG = {
    "rv": ("riscv64gc-unknown-none-elf", "/lib/ld-linux-riscv64-lp64d.so.1", 4096, ["-z", "now"]),
    "la": ("loongarch64-unknown-none", "/lib64/ld-linux-loongarch-lp64d.so.1", 16384, []),
}


def probe(arch, output, *, name="c_vfs_probe", marker=b"C VFS probe verified bytes and offset",
          la_entropy=False, la_qemu_args=(), rv_qemu_args=()):
    target, interp, align, extra = CONFIG[arch]
    fixture = ROOT / "tests" / "fixtures"
    disk_root = output / "root"
    disk_root.mkdir(parents=True)
    path = "/" + name.replace("_", "-")
    elf = disk_root / path[1:]
    flags = ["-pie", "-z", f"max-page-size={align}", "--hash-style=gnu",
             f"--dynamic-linker={interp}", f"-T{fixture / 'c_vfs_probe.ld'}", *extra]
    subprocess.run(["rustc", "--edition=2024", "--target", target, "-C", "panic=abort",
                    "-C", "opt-level=2", "-C", "relocation-model=pic",
                    *(f"-Clink-arg={flag}" for flag in flags),
                    str(fixture / f"{name}.rs"), "-o", str(elf)], cwd=ROOT, check=True)
    if name == "c_file_mapping_probe":
        (disk_root / "immutable-mapping-data").write_bytes(bytes(
            (37 * (i // 4096) + i % 4096) % 251 for i in range(128 * 4096 + 2)))
    image = output / "probe.img"
    with image.open("wb") as stream:
        stream.truncate(16 * 1024 * 1024)
    subprocess.run(["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-d", str(disk_root),
                    str(image)], cwd=ROOT, check=True)
    with image.open("rb") as stream:
        media = {"path": str(image), "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}
    binary = elf.read_bytes()
    case = {"path": path, "cwd": "/", "status": "not_run", "order": 1,
            "argv": [], "bytes": len(binary), "sha256": hashlib.sha256(binary).hexdigest()}
    group = {"group": "basic", "libc": "musl", "cases": [case]}
    boot = run(arch, [(group, [case])], media, output / "boot", 30, None,
               la_entropy=la_entropy, la_qemu_args=la_qemu_args, rv_qemu_args=rv_qemu_args)
    passed = (boot["completed"] and boot["qemu_exit_code"] == 0 and case.get("elf_verified")
              and case["status"] == "exit_ok" and
              marker in Path(case["raw_output"]).read_bytes())
    return {"boot": boot, "case": case, "passed": bool(passed)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    entropy = parser.add_mutually_exclusive_group()
    entropy.add_argument("--la-entropy", action="store_true",
                         help="verify LA urandom with missing, real and rate-limited RNGs")
    entropy.add_argument("--rv-entropy", action="store_true",
                         help="verify RV urandom with a boot seed, real and rate-limited RNGs")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    report = {"scope": "synthetic VFS probe", "source": source_identity(ROOT), "runs": {}}
    probes = [(arch, arch, {}) for arch in CONFIG]
    probes.append(("rv-pipe", "rv", {"name": "c_rv_pipe_probe",
                                     "marker": b"C RV pipe verified wake, timeout, and EOF"}))
    for arch in CONFIG:
        probes.append((f"{arch}-unix", arch, {
            "name": "c_unix_socket_probe",
            "marker": b"C Unix socketpair verified I/O, readiness and capacity",
        }))
    for arch in CONFIG:
        probes.append((f"{arch}-file-mapping", arch, {
            "name": "c_file_mapping_probe",
            "marker": b"C file-backed faults, copyout, EOF and alias lifetime verified",
        }))
    if args.la_entropy or args.rv_entropy:
        arch = "la" if args.la_entropy else "rv"
        device_args = LA_RNG_ARGS if args.la_entropy else RV_RNG_ARGS
        limited = (*device_args[:-1], device_args[-1] + ",max-bytes=16,period=10000")
        bare = ("boot-seed", "full", ()) if arch == "rv" else ("missing", "missing", ())
        probes = [
            (f"{arch}-entropy-{label}", arch, {
                "name": "c_entropy_probe", "marker": f"C entropy {expected}".encode(),
                "la_entropy": args.la_entropy, f"{arch}_qemu_args": options,
            })
            for label, expected, options in (bare, ("full", "full", device_args),
                                             ("short", "short", limited))
        ]
    for label, arch, options in probes:
        try:
            result = probe(arch, output / label, **options)
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            result = {"passed": False, "error": str(exc)}
        report["runs"][label] = result
        print(f"{label} {'PASS' if result['passed'] else 'FAIL'}: {output / label}", flush=True)
        json_write(output / "result.json", report)
    return 0 if all(result["passed"] for result in report["runs"].values()) else 1


if __name__ == "__main__":
    raise SystemExit(main())
