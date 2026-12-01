"""Exercise the LoongArch entropy adapter against QEMU's real PCI device."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from support import copy_build_tree, qemu_environment, qemu_tool


class EntropyTests(unittest.TestCase):
    @unittest.skipUnless(Path(qemu_tool("loongarch64")).is_file(), "real LA QEMU required")
    def test_loongarch_entropy_device(self):
        with tempfile.TemporaryDirectory(prefix="nailong-la-entropy-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            env = qemu_environment()
            build = subprocess.run(
                ["make", "build-la", "FEATURES=la-entropy"],
                cwd=root, env=env, capture_output=True, text=True, timeout=120,
            )
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            device = "virtio-rng-pci,rng=entropy,disable-legacy=on"
            backend = ["-object", "rng-random,id=entropy,filename=/dev/urandom"]
            cases = (
                ("without device", [], ["[la-entropy] unavailable"]),
                ("with device", [*backend, "-device", device],
                 ["[la-entropy] verified bytes=512 requests=2"]),
                ("rate limited", [*backend, "-device", f"{device},max-bytes=16,period=10000"],
                 ["[la-entropy] short-read bytes=16", "[la-entropy] timeout quarantined"]),
            )
            for label, options, markers in cases:
                with self.subTest(label=label):
                    result = subprocess.run(
                        ["sh", "scripts/qemu-la.sh", *options],
                        cwd=root, env=env, capture_output=True, text=True, timeout=15,
                    )
                    serial = result.stdout
                    self.assertEqual(result.returncode, 0, serial + result.stderr)
                    self.assertNotIn("PANIC", serial)
                    for marker in markers:
                        self.assertEqual(serial.count(marker), 1, serial)
                    self.assertIn("[boot] ready", serial)
