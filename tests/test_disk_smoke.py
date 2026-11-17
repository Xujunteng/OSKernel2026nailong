"""Serial reconstruction must fail closed on truncated or reordered data."""
import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "disk_smoke", Path(__file__).resolve().parents[1] / "scripts/disk_smoke.py")
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


class DiskExportTests(unittest.TestCase):
    def test_binary_bytes_survive_serial_framing(self):
        log = (b"firmware\r\n[disk] file begin len=4\r\n"
               b"[disk] file hex offset=00000000 000afffe\r\n[disk] file end\r\n")
        self.assertEqual(MODULE.decode_export(log, "file"), b"\0\n\xff\xfe")

    def test_rejects_truncation_duplicate_frames_and_wrong_offsets(self):
        valid = (b"[disk] file begin len=2\n[disk] file hex offset=00000000 00ff\n"
                 b"[disk] file end\n")
        for log in [valid.replace(b"len=2", b"len=3"), valid + valid,
                    valid.replace(b"offset=00000000", b"offset=00000001"),
                    valid.replace(b"[disk] file end\n", b""),
                    valid.replace(b"00ff", b"00fg"), valid.replace(b"00ff", b"00f")]:
            with self.subTest(log=log), self.assertRaises(ValueError):
                MODULE.decode_export(log, "file")
