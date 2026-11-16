#!/usr/bin/env python3
"""Extract pinned Ubuntu 24.04 amd64 QEMU/debug packages without sudo."""
import hashlib
from pathlib import Path
import platform
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    release = Path("/etc/os-release").read_text()
    if 'ID=ubuntu\n' not in release or 'VERSION_ID="24.04"' not in release:
        raise SystemExit("This helper supports Ubuntu 24.04 only; see docs/environment.md")
    if platform.machine() != "x86_64":
        raise SystemExit("This package lock is for amd64 hosts only")
    tools = ROOT / ".tools"
    cache = tools / "debs"
    cache.mkdir(parents=True, exist_ok=True)
    for line in (ROOT / "tools/ubuntu-packages.lock").read_text().splitlines():
        package, digest = line.split()
        archive = cache / f"{digest}.deb"
        if not archive.exists():
            with tempfile.TemporaryDirectory(dir=tools) as directory:
                subprocess.run(["apt-get", "download", package], cwd=directory, check=True)
                downloads = list(Path(directory).glob("*.deb"))
                if len(downloads) != 1:
                    raise SystemExit(f"Expected one Ubuntu archive for {package}")
                if hashlib.sha256(downloads[0].read_bytes()).hexdigest() != digest:
                    raise SystemExit(f"Checksum mismatch: {package}")
                downloads[0].replace(archive)
        if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
            raise SystemExit(f"Checksum mismatch: {archive}; remove this cached archive and retry")
        subprocess.run(["dpkg-deb", "-x", str(archive), str(tools)], check=True)
        print(f"Verified and extracted {package}")
    print("Local tools ready in .tools/; run make smoke")


if __name__ == "__main__":
    main()
