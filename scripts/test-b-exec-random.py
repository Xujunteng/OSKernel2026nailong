#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check Linux AT_RANDOM on initial entry and after execve."""
import argparse
import os
import re
from pathlib import Path

from run_disk_suite import capture, observe
from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image, run_probe
from test_inventory import json_write


MARKER = b"fresh 16-byte AT_RANDOM and argv/envp verified across execve"


def fingerprints(log):
    pattern = re.compile(rb"probe AT_RANDOM sha256 ([0-9a-f]{64})")
    return [matched[1].decode() for line in Path(log).read_bytes().splitlines()
            if (matched := pattern.fullmatch(line))]


def second_cold_boot(out, first):
    kernel = out / "boot/kernel-la"
    boot = first["boot"]
    source_hash = digest(kernel)
    if source_hash != boot["kernel_sha256"]:
        raise ValueError("probe kernel differs from the first boot")
    directory = out / "second-boot"
    directory.mkdir()
    log = directory / "serial.log"
    records, status, timeout, elapsed = capture(
        boot["command"], {**os.environ, "KERNEL_LA": str(kernel)}, log, 45)
    case = {"path": first["case"]["path"]}
    _, completed = observe([("basic-musl", case)], records, directory, timeout is not None, elapsed)
    raw = case.get("raw_output")
    passed = (completed and case.get("elf_verified") and case.get("status") == "exit_ok"
              and status == 0 and timeout is None and raw and MARKER in Path(raw).read_bytes().splitlines())
    return {"command": boot["command"], "kernel_sha256": source_hash, "log": str(log),
            "case": case, "qemu_exit_code": status, "host_timeout": timeout is not None,
            "elapsed_seconds": round(elapsed, 6), "passed": bool(passed)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", choices=("rv", "la"), default="rv")
    parser.add_argument("--no-la-rng", action="store_true",
                        help="omit the LA VirtIO RNG and compare two cold boots of the same probe")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.no_la_rng and args.arch != "la":
        parser.error("--no-la-rng requires --arch la")
    out = args.output.resolve()
    disk = out / "root"
    disk.mkdir(parents=True, exist_ok=False)
    elf = disk / "exec-random"
    flags = ["-Clink-arg=--no-relax"]
    if args.no_la_rng:
        flags += ["--cfg", "probe_fingerprints"]
    build_probe(args.arch, "b_exec_random_probe.rs", elf, flags)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    attach_rng = args.arch == "la" and not args.no_la_rng
    result = run_probe(args.arch, elf, media, out / "boot", la_entropy=attach_rng)
    result["la_virtio_rng"] = attach_rng
    result.update(arch=args.arch, source=source_identity(ROOT), image=media)
    raw = result["case"].get("raw_output")
    result["passed"] = bool(result["passed"] and raw and MARKER in Path(raw).read_bytes().splitlines())
    if args.no_la_rng:
        replay = second_cold_boot(out, result)
        first = fingerprints(result["boot"]["log"])
        second = fingerprints(replay["log"])
        result["second_boot"] = replay
        result["sample_sha256"] = [first, second]
        result["passed"] &= (replay["passed"] and len(first) == len(second) == 2
                             and len(set(first + second)) == 4 and digest(image) == media["sha256"])
    json_write(out / "result.json", result)
    print(f"{args.arch.upper()} exec AT_RANDOM:", "PASS" if result["passed"] else "FAIL")
    return not result["passed"]


if __name__ == "__main__":
    raise SystemExit(main())
