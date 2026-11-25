# SPDX-License-Identifier: GPL-3.0-only
import hashlib
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from la_disk_smoke import MISSING, main, verify_guest


class LoongArchDiskSmokeTests(unittest.TestCase):
    def test_requires_matching_guest_bytes_and_the_missing_file_error(self):
        with TemporaryDirectory() as directory:
            out = Path(directory)
            reference = b"raw sector"
            sample = b"disk file"
            fixture = {
                "image_bytes": 512,
                "sector": {"lba": 2, "bytes": len(reference),
                           "sha256": hashlib.sha256(reference).hexdigest()},
            }
            files = (("write", {"path": "/musl/basic/write", "bytes": len(sample),
                                "sha256": hashlib.sha256(sample).hexdigest()}),)
            (out / "host-sector").write_bytes(reference)
            (out / "host-write").write_bytes(sample)
            lines = [
                "[boot] ready",
                "[la-disk] virtio-blk-pci readonly=true sectors=1",
                f"[disk] sector begin len={len(reference)}",
                f"[disk] sector hex offset=00000000 {reference.hex()}",
                "[disk] sector end",
                f"[disk] write begin len={len(sample)}",
                f"[disk] write hex offset=00000000 {sample.hex()}",
                "[disk] write end",
                f"[disk] missing path rejected: NotFound path={MISSING}",
                "[disk] LA sample export complete",
            ]
            serial = "\n".join(lines).encode()
            records = {}
            verify_guest(serial, out, fixture, files, records)
            self.assertTrue(records["sector"]["byte_equal"])
            self.assertTrue(records["write"]["byte_equal"])
            with self.assertRaisesRegex(ValueError, "guest write differs"):
                verify_guest(serial.replace(sample.hex().encode(), b"00" * len(sample)),
                             out, fixture, files, {})
            with self.assertRaisesRegex(ValueError, "missing or duplicate serial record"):
                verify_guest(serial.replace(b"NotFound", b"Io"), out, fixture, files, {})

    def test_empty_and_missing_image_never_start_qemu(self):
        for image, error in (("", "set LA_IMAGE"), ("absent.img", "does not exist")):
            with self.subTest(image=image), TemporaryDirectory() as directory:
                root = Path(directory)
                image = str(root / image) if image else image
                with (patch("la_disk_smoke.ROOT", root), patch("la_disk_smoke.run_boot") as boot,
                      patch.object(sys, "argv", ["la_disk_smoke.py", "--image", image])):
                    self.assertEqual(main(), 1)
                boot.assert_not_called()
                [report] = (root / "build/la-disk").glob("run-*/result.json")
                result = json.loads(report.read_text())
                self.assertFalse(result["pass"])
                self.assertIn(error, result["error"])
                self.assertFalse(report.with_name("serial.log").exists())
