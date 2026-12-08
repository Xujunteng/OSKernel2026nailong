#!/usr/bin/env python3
"""Install the historical RV LP64D musl interpreter into a build directory offline."""

import argparse
import hashlib
from pathlib import Path
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[1]
LIBC_SHA256 = "0e8d838333fb961d00f40ae687552640f69b98c7225f7d89d782982f4dcd4ac5"


def install(destination):
    source = ROOT / "third_party/musl-rv64/libc.so"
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
    except (OSError, ValueError) as error:
        sys.exit(f"RV LP64D musl loader: {error}")
