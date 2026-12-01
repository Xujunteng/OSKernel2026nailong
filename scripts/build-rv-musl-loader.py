#!/usr/bin/env python3
"""Install the historical RV LP64D musl interpreter into a build directory offline."""

import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
LIBC_SHA256 = "0e8d838333fb961d00f40ae687552640f69b98c7225f7d89d782982f4dcd4ac5"


def locate_libc():
    if path := os.environ.get("RV_MUSL_LIBC"):
        return Path(path)
    compiler = os.environ.get("RV_MUSL_CC")
    if not compiler and (prefix := os.environ.get("CROSS_COMPILE")):
        compiler = prefix + "gcc"
    if not compiler:
        local = ROOT / ".tools/rv-musl/ld-musl-riscv64.so.1"
        if local.is_file():
            return local
        compiler = shutil.which("riscv64-linux-musl-gcc")
        if not compiler:
            compiler = "/opt/riscv64-linux-musl-cross/bin/riscv64-linux-musl-gcc"
    result = subprocess.check_output([compiler, "-print-file-name=libc.so"], text=True)
    source = Path(result.strip())
    if not source.is_absolute():
        raise ValueError(f"{compiler} did not locate libc.so in its sysroot")
    return source


def install(destination):
    source = locate_libc().resolve(strict=True)
    data = source.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if digest != LIBC_SHA256:
        raise ValueError(f"{source}: expected SHA-256 {LIBC_SHA256}, got {digest}")
    with tempfile.TemporaryDirectory(dir=destination.parent) as staging:
        temp = Path(staging) / "libc.so"
        temp.write_bytes(data)
        temp.replace(destination)
    print(source)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path, help="output ELF in an existing directory")
    try:
        install(parser.parse_args().destination)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"RV LP64D musl loader: {error}. Set RV_MUSL_LIBC to the pinned SDK libc.so.")
