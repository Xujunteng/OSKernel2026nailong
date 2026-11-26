#!/usr/bin/env python3
"""Restore Cargo files stripped from the regional judge's source checkout."""

import argparse
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SNAPSHOT = ROOT / "tools/judge-cargo-files.json"
CONFIGS = (".cargo/config.toml", "os/.cargo/config.toml", "user/.cargo/config.toml")


def capture():
    paths = sorted((ROOT / "vendor").glob("*/.cargo-checksum.json"))
    data = {
        "configs": {name: (ROOT / name).read_text() for name in CONFIGS},
        "vendor": {path.parent.name: json.loads(path.read_text()) for path in paths},
    }
    SNAPSHOT.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")


def restore():
    data = json.loads(SNAPSHOT.read_text())
    for name in CONFIGS:
        destination = ROOT / name
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_text(data["configs"][name])

    for crate, metadata in data["vendor"].items():
        directory = ROOT / "vendor" / crate
        # The judge removes hidden source files too. Preserve every visible
        # file's checksum and the package digest pinned by Cargo.lock.
        metadata["files"] = {
            name: digest
            for name, digest in metadata["files"].items()
            if not any(part.startswith(".") for part in Path(name).parts)
            or (directory / name).is_file()
        }
        (directory / ".cargo-checksum.json").write_text(json.dumps(metadata) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--capture", action="store_true",
                        help="refresh the recovery data from a full developer checkout")
    args = parser.parse_args()
    if args.capture:
        if not (ROOT / ".gitignore").is_file():
            parser.error("--capture requires the original, unfiltered sources")
        capture()
    else:
        restore()
