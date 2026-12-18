#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build the supplementary LP64D musl interpreter from pinned sources offline."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "third_party/musl-rv64"
VERSION = "musl-b76f37fd5625d038141b52184956fb4b7838e9a5"
ARCHIVE = SOURCE / (VERSION + ".tar.gz")
SHA256 = "b65870590770e068c41d6f19d04f65588d52c546360bba78a72d67ac17e62903"


def install(destination):
    local = ROOT / ".tools/bin/riscv64-linux-gnu-gcc"
    cc = os.environ.get("RV_GLIBC_CC") or (
        str(local) if local.is_file() else "riscv64-linux-gnu-gcc"
    )
    compiler = shutil.which(cc)
    if not compiler:
        raise SystemExit(f"RV musl needs a Linux cross compiler, set RV_GLIBC_CC (tried {cc})")
    if hashlib.sha256(ARCHIVE.read_bytes()).hexdigest() != SHA256:
        raise SystemExit("RV musl source checksum mismatch")
    with tempfile.TemporaryDirectory(dir=destination.parent, prefix="rv-musl-") as tmp:
        with tarfile.open(ARCHIVE) as archive:
            archive.extractall(tmp, filter="data")
        work = Path(tmp) / VERSION
        for name in (
            "clone-arguments.patch",
            "epoll-size.patch",
            "nice-errno.patch",
            "../musl-message.patch",
        ):
            with (SOURCE / name).open("rb") as patch:
                subprocess.run(["patch", "-p1", "--fuzz=0"], cwd=work, stdin=patch, check=True)
        # Forward Linux thread queries only. Keep musl's policy setters unchanged.
        subprocess.run(["patch", "-p1", "--fuzz=0", "-i", SOURCE / "sched-queries.patch"],
                       cwd=work, check=True)
        env = {**os.environ, "CC": str(Path(compiler).absolute()), "LC_ALL": "C",
               "CFLAGS": "-Os -march=rv64gc -mabi=lp64d",
               "LDFLAGS": "-Wl,-s,-z,max-page-size=4096"}
        subprocess.run(["./configure", "--target=riscv64-linux-musl",
                        "--disable-static", "--disable-gcc-wrapper"],
                       cwd=work, env=env, check=True)
        jobs = min(os.cpu_count() or 1, 6)
        subprocess.run(["make", "-s", f"-j{jobs}", "lib/libc.so"],
                       cwd=work, env=env, check=True)
        os.replace(work / "lib/libc.so", destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="output ELF in an existing directory")
    install(parser.parse_args().destination.resolve())
