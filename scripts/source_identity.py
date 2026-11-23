"""Source identity shared by checkout and archive validation."""
import hashlib
import os
from pathlib import Path
import subprocess

IGNORED = {".git", ".tools", ".superpowers", "target", "build", "__pycache__"}


def source_identity(root):
    """Hash source files and record Git metadata when a checkout has it."""
    root = Path(root)
    digest = hashlib.sha256()
    paths = []
    for directory, folders, files in os.walk(root):
        folders[:] = sorted(f for f in folders if f not in IGNORED)
        for name in sorted(files):
            if name in IGNORED:
                continue
            path = Path(directory) / name
            if name in ("kernel-rv", "kernel-la") or name.endswith((".pyc", ".img")):
                continue
            paths.append(path)
    for path in sorted(paths):
        digest.update(path.relative_to(root).as_posix().encode() + b"\0")
        if path.is_symlink():
            digest.update(os.readlink(path).encode())
        else:
            with path.open("rb") as stream:
                for block in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(block)
        digest.update(b"\0")
    commit, dirty = None, None
    if (root / ".git").exists():
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
        dirty = bool(subprocess.check_output(["git", "status", "--porcelain"], cwd=root))
    return {"commit": commit, "dirty": dirty, "sha256": digest.hexdigest(),
            "file_count": len(paths)}
