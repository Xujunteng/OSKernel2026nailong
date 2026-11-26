"""Exercise clean and repeatable source exports with temporary Git repositories."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import unittest

from scripts.export_release import export_release


class ReleaseExportTests(unittest.TestCase):
    def setUp(self):
        self.temp = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.repo = self.temp / "repo"
        self.repo.mkdir()
        self.out = self.temp / "out"
        self.git("init", "--quiet")
        (self.repo / ".gitignore").write_text("/build/\n")
        (self.repo / "Makefile").write_text(
            "NAILONG_BUILD_PROFILE ?= development\nall:\n\t@echo $(NAILONG_BUILD_PROFILE)\n"
        )
        self.commit()
        (self.repo / "build").mkdir()
        (self.repo / "build/kernel-rv").write_text("generated artifact")

    def git(self, *args):
        return subprocess.check_output(["git", "-C", str(self.repo), *args], text=True).strip()

    def commit(self):
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=test@localhost",
                 "commit", "--quiet", "-m", "Fixture")

    def test_two_exports_from_one_commit_build_in_the_expected_modes(self):
        output = export_release(self.repo, self.out)
        manifest = json.loads((output / "manifest.json").read_text())
        self.assertEqual(manifest["commit"], self.git("rev-parse", "HEAD"))
        self.assertEqual(manifest["tree"], self.git("rev-parse", "HEAD^{tree}"))
        for name, expected in (("development-source.tar.gz", "development"),
                               ("historical-judge-source.tar.gz", "historical-disk")):
            path = output / name
            self.assertEqual(manifest["archives"][name], hashlib.sha256(path.read_bytes()).hexdigest())
            extracted = self.temp / expected
            with tarfile.open(path) as archive:
                expected_names = [".gitignore", "Makefile"]
                if expected == "historical-disk":
                    expected_names.append("GNUmakefile")
                self.assertCountEqual(archive.getnames(), expected_names)
                archive.extractall(extracted, filter="data")
            result = subprocess.check_output(["make", "-s", "all"], cwd=extracted, text=True,
                                             env={"PATH": os.environ["PATH"]})
            self.assertEqual(result.strip(), expected)
        repeated = export_release(self.repo, self.temp / "repeat")
        self.assertEqual({p.name: p.read_bytes() for p in output.iterdir()},
                         {p.name: p.read_bytes() for p in repeated.iterdir()})

    def test_dirty_source_is_rejected(self):
        (self.repo / "Makefile").write_text("uncommitted edits\n")
        with self.assertRaisesRegex(ValueError, "clean Git"):
            export_release(self.repo, self.out)
        self.assertFalse(self.out.exists())

    def test_export_conflict_preserves_existing_file(self):
        output = export_release(self.repo, self.out)
        path = output / "historical-judge-source.tar.gz"
        path.write_bytes(b"modified")
        with self.assertRaisesRegex(ValueError, "existing release differs"):
            export_release(self.repo, self.out)
        self.assertEqual(path.read_bytes(), b"modified")
