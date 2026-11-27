"""Verify manifest data and strict run boundaries without claiming guest results."""
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from run_disk_suite import manifest, observe


class DiskSuiteTests(unittest.TestCase):
    def test_manifest_escapes_argument_and_rejects_unsafe_path(self):
        case = {"path": "/musl/basic/write", "cwd": "/musl/basic", "bytes": 16,
                "sha256": "12" * 32, "argv": ['quote"', r"back\slash"]}
        source = manifest([("basic-musl", case)])
        self.assertIn(r'args: &["quote\"", "back\\slash"]', source)
        case["path"] = "/musl/../write"
        with self.assertRaises(ValueError):
            manifest([("basic-musl", case)])

    def test_report_distinguishes_rejection_nonzero_exit_and_missing_end(self):
        start = b"#### OS COMP TEST GROUP START basic-musl ####"
        fixtures = [("basic-musl", {"path": f"/musl/basic/{name}"})
                    for name in ["first", "second", "third"]]
        transcript = [
            start, b"[c-suite] begin 1 /musl/basic/first", b"[c-suite] end 1 load invalid ELF",
            b"[c-suite] begin 2 /musl/basic/second", b"[c-suite] verified 2",
            b"[c-suite] first enosys 56", b"[c-suite] end 2 exit 1",
            b"[c-suite] begin 3 /musl/basic/third", b"[c-suite] verified 3",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            _, completed = observe(fixtures, list(enumerate(transcript)), output, True, 10)
            self.assertFalse(completed)
            first, second, third = [case for _, case in fixtures]
            self.assertEqual(first["status"], "load_error")
            self.assertIsNone(first["exit_code"])
            self.assertEqual(second["status"], "exit_failure")
            self.assertEqual(second["required_interface"], "openat")
            self.assertEqual(third["status"], "host_timeout")
            self.assertTrue(third["timed_out"])
            self.assertEqual(Path(second["raw_output"]).parent, output)

    def test_exit_requires_verified_identity(self):
        transcript = [b"#### OS COMP TEST GROUP START basic-musl ####",
                      b"[c-suite] begin 1 /musl/basic/write",
                      b"[c-suite] end 1 exit 0"]
        fixtures = [("basic-musl", {"path": "/musl/basic/write"})]
        with self.assertRaisesRegex(ValueError, "unverified"):
            observe(fixtures, list(enumerate(transcript)), Path("."), False, 3)
