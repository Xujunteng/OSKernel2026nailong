"""Compile the no_std-compatible EXT4 parser against a synthetic host reader."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Ext4Tests(unittest.TestCase):
    def test_host_parser(self):
        with tempfile.TemporaryDirectory(prefix="nailong-ext4-test-") as directory:
            executable = str(Path(directory) / "ext4-tests")
            for command in [["rustc", "--edition=2024", "--test", "tests/ext4_host.rs", "-o", executable],
                            [executable, "--nocapture"]]:
                result = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
