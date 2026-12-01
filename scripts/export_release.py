#!/usr/bin/env python3
"""Export two reproducible source archives from a clean Git commit."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
DEVELOPMENT = "development-source.tar.gz"
HISTORICAL = "historical-judge-source.tar.gz"


def export_release(root: Path, output: Path) -> Path:
    def git(*args):
        return subprocess.check_output(["git", "-C", str(root), *args], stderr=subprocess.PIPE)

    if git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("release export requires a clean Git working tree")
    commit = git("rev-parse", "HEAD").decode().strip()
    tree = git("rev-parse", f"{commit}^{{tree}}").decode().strip()
    timestamp = int(git("show", "-s", "--format=%ct", commit))
    source = git("archive", "--format=tar", commit)
    output.mkdir(parents=True, exist_ok=True)
    destination = output / commit

    with tempfile.TemporaryDirectory(dir=output, prefix=".release-") as directory:
        staged = Path(directory)
        with tarfile.open(fileobj=io.BytesIO(source)) as archive:
            if "GNUmakefile" in archive.getnames():
                raise ValueError("Git already includes a GNUmakefile")
            if not archive.getmember("Makefile").isfile():
                raise ValueError("source archive requires a root Makefile")
            for name, profile in ((DEVELOPMENT, "development"), (HISTORICAL, "historical-disk")):
                selector_body = f"NAILONG_BUILD_PROFILE ?= {profile}\ninclude Makefile\n".encode()
                with (staged / name).open("wb") as stream:
                    with gzip.GzipFile(filename="", fileobj=stream, mode="wb", mtime=0) as compressed:
                        with tarfile.open(fileobj=compressed, mode="w", pax_headers=archive.pax_headers) as release:
                            for member in archive:
                                release.addfile(member, archive.extractfile(member) if member.isfile() else None)
                            selector = tarfile.TarInfo("GNUmakefile")
                            selector.size = len(selector_body)
                            selector.mtime = timestamp
                            release.addfile(selector, io.BytesIO(selector_body))
        archives = {name: hashlib.sha256((staged / name).read_bytes()).hexdigest()
                    for name in (DEVELOPMENT, HISTORICAL)}
        manifest = {"commit": commit, "tree": tree, "archives": archives}
        (staged / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
        try:
            staged.rename(destination)
        except OSError:
            if not destination.is_dir():
                raise
            if any(not (destination / name).is_file()
                   or (destination / name).read_bytes() != (staged / name).read_bytes()
                   for name in (*archives, "manifest.json")):
                raise ValueError(f"existing release differs from clean export: {destination}")
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "build" / "release")
    args = parser.parse_args()
    try:
        print(export_release(ROOT, args.output.resolve()))
    except subprocess.CalledProcessError as error:
        parser.error(error.stderr.decode(errors="replace").strip())
    except (OSError, ValueError, KeyError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
