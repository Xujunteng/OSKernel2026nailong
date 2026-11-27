"""Exercise platform timers and saved user contexts on the real emulator."""
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

from support import copy_build_tree, qemu_environment, qemu_tool

ROOT = Path(__file__).resolve().parents[1]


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

    @unittest.skipUnless(Path(qemu_tool("riscv64")).is_file(), "real RV QEMU required")
    def test_rv_short_sleep_wakes_before_periodic_tick_with_busy_peer(self):
        with tempfile.TemporaryDirectory(prefix="nailong-rv-busy-timer-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            shutil.copyfile(
                ROOT / "tests/fixtures/rv_timer_busy.rs", root / "user/src/bin/rv_timer_busy.rs"
            )
            env = qemu_environment()
            build = subprocess.run(
                ["make", "build", "FEATURES=timer-platform", "CH5_INIT_APP=rv_timer_busy"],
                cwd=root, capture_output=True, text=True, env=env, timeout=120,
            )
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            result = subprocess.run(
                ["sh", "scripts/qemu.sh", "-icount", "shift=3,align=off,sleep=off"],
                cwd=root, capture_output=True, text=True, env=env, timeout=20,
            )
            serial = result.stdout
            self.assertEqual(result.returncode, 0, serial + result.stderr)
            self.assertNotIn("PANIC", serial)
            self.assertIn("[ch5] init exited code=0", serial)
            matches = list(re.finditer(
                r"\[rv-short-sleep\] elapsed=(\d+) requested=(\d+) frequency=(\d+)", serial
            ))
            self.assertEqual(len(matches), 1, serial)
            marker = matches[0]
            self.assertLess(serial.index("[rv-timer-test] busy-start"), marker.start(), serial)
            self.assertLess(marker.end(), serial.index("[rv-timer-test] busy-end"), serial)
            elapsed, requested, frequency = map(int, marker.groups())
            self.assertEqual(requested, frequency // 500)
            self.assertGreaterEqual(elapsed, requested)
            self.assertLess(elapsed, frequency * 8 // 1000, serial)
            print(f"RV busy-peer short sleep: {elapsed} ticks (requested {requested}, {frequency} Hz)")
