"""Exercise platform timers and saved user contexts on the real emulator."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from support import copy_build_tree, qemu_environment, qemu_tool


class PlatformTests(unittest.TestCase):
    @unittest.skipUnless(Path(qemu_tool("loongarch64")).is_file(), "real LA QEMU required")
    def test_loongarch_preempts_and_resumes_two_user_contexts(self):
        with tempfile.TemporaryDirectory(prefix="nailong-la-timer-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            result = subprocess.run(
                ["make", "smoke-la", "FEATURES=la-platform"], cwd=root,
                capture_output=True, text=True, env=qemu_environment(), timeout=120,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            serial = (root / "build/boot-la.log").read_text()
            self.assertRegex(serial, r"\[la-timer\] plv=3 frequency=[1-9]\d* slices=4 contexts=2")
            self.assertIn("[la-mmu] protection-and-unmap verified", serial)

    @unittest.skipUnless(Path(qemu_tool("riscv64")).is_file(), "real RV QEMU required")
    def test_rv_sleep_resumes_after_deadline(self):
        with tempfile.TemporaryDirectory(prefix="nailong-rv-timer-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            result = subprocess.run(
                ["make", "smoke", "FEATURES=timer-platform"], cwd=root,
                capture_output=True, text=True, env=qemu_environment(), timeout=120,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            serial = (root / "build/boot.log").read_text()
            self.assertRegex(serial, r"\[rv-timer\] slept_ticks=[1-9]\d* frequency=[1-9]\d*")
            self.assertRegex(serial, r"\[rv-wait\] parent=1 child=[1-9]\d* resumed=1")
