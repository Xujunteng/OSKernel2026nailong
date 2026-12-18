#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build the LP64D musl interpreter for a split LoongArch root, entirely offline."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile


SOURCE = Path(__file__).resolve().parents[1] / "third_party/la-musl"
ARCHIVE = SOURCE / "musl-1.2.5.tar.gz"
SHA256 = "a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4"


def build(cc, output):
    compiler = shutil.which(cc)
    if not compiler:
        sys.exit(f"LoongArch cross compiler not found: {cc}")
    if hashlib.sha256(ARCHIVE.read_bytes()).hexdigest() != SHA256:
        sys.exit("LA musl source checksum mismatch")
    with tempfile.TemporaryDirectory(dir=output.parent, prefix="la-musl-") as tmp:
        with tarfile.open(ARCHIVE) as archive:
            archive.extractall(tmp, filter="data")
        work = Path(tmp) / "musl-1.2.5"
        for name in (
            "linux-scheduler.patch", "linux-clone.patch",
            "main-textrel.patch", "../musl-message.patch",
        ):
            with (SOURCE / name).open("rb") as patch:
                subprocess.run(["patch", "-p1", "--fuzz=0"], cwd=work, stdin=patch, check=True)
        # The judge provides both GNU and musl cross compilers. musl builds
        # freestanding from its own headers. Its shared ELF needs only libgcc.a.
        env = {**os.environ, "LC_ALL": "C", "CC": str(Path(compiler).absolute()),
               "CFLAGS": "-Os -march=loongarch64 -mabi=lp64d",
               "LDFLAGS": "-Wl,-s,-z,max-page-size=16384"}
        subprocess.run(["./configure", "--target=loongarch64-linux-musl",
                        "--disable-static", "--disable-gcc-wrapper"],
                       cwd=work, env=env, check=True)
        jobs = min(os.cpu_count() or 1, 6)
        subprocess.run(["make", "-s", f"-j{jobs}", "lib/libc.so"], cwd=work, env=env, check=True)
        os.replace(work / "lib/libc.so", output)


if __name__ == "__main__":
    build(sys.argv[1], Path(sys.argv[2]).resolve())
