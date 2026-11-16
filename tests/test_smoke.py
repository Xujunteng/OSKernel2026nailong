"""Exercise the real smoke CLI with short-lived child processes."""
import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
GOOD = "[boot] rust_main\n[boot] ready\n"


class SmokeTests(unittest.TestCase):
    def run_child(self, code, timeout="2", command=None, arch=None):
        with tempfile.TemporaryDirectory() as directory:
            log = pathlib.Path(directory) / "nested/boot.log"
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/smoke.py"),
                 "--timeout", timeout, "--log", str(log)]
                + (["--arch", arch] if arch else []) + ["--"]
                + (command if command is not None else [sys.executable, "-c", code]),
                capture_output=True, text=True, timeout=5,
            )
            data = log.read_text() if log.exists() else ""
            return result, data

    def test_accepts_complete_boot_and_zero_exit(self):
        result, log = self.run_child(f"print({GOOD!r})")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS", result.stdout)
        self.assertIn(GOOD, log)

    def test_requires_the_requested_architecture(self):
        result, _ = self.run_child(
            f"print({GOOD!r}); print('[boot] arch=riscv64')", arch="loongarch64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("architecture", result.stderr)

    def test_accepts_the_matching_architecture(self):
        result, _ = self.run_child(
            f"print({GOOD!r}); print('[boot] arch=loongarch64')", arch="loongarch64")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_rejects_missing_kernel_output(self):
        result, log = self.run_child("print('OpenSBI firmware only')")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("missing", result.stderr)
        self.assertIn("OpenSBI", log)

    def test_rejects_panic_even_after_ready(self):
        result, log = self.run_child(f"print({GOOD!r}); print('[kernel] Panicked')")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("panic", result.stderr.lower())
        self.assertIn("Panicked", log)

    def test_rejects_nonzero_exit_even_after_ready(self):
        result, _ = self.run_child(f"print({GOOD!r}); raise SystemExit(7)")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("exit 7", result.stderr)

    def test_rejects_timeout_even_after_ready_and_preserves_output(self):
        result, log = self.run_child(
            f"import time; print({GOOD!r}, flush=True); time.sleep(30)", "0.2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("timeout", result.stderr)
        self.assertIn(GOOD, log)

    def test_reports_missing_executable(self):
        result, _ = self.run_child("", command=["/nonexistent/qemu-week1"])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("start", result.stderr)

    def test_timeout_kills_launcher_descendants(self):
        child = "import time; time.sleep(30)"
        code = (
            "import subprocess, sys, time; "
            f"p = subprocess.Popen([sys.executable, '-c', {child!r}]); "
            "print(p.pid, flush=True); time.sleep(30)"
        )
        result, log = self.run_child(code, "0.2")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("timeout", result.stderr)
        pid = int(log.strip())
        stat = pathlib.Path(f"/proc/{pid}/stat")
        # A killed child can briefly remain a zombie until init reaps it.
        if stat.exists():
            self.assertEqual(stat.read_text().split(") ")[1][0], "Z")

    def test_reports_unwritable_log_without_starting_child(self):
        result = subprocess.run(
            [sys.executable, str(ROOT / "scripts/smoke.py"),
             "--log", "/proc/os-week1-impossible/boot.log", "--",
             sys.executable, "-c", "raise SystemExit(99)"],
            capture_output=True, text=True, timeout=5,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("cannot write boot log", result.stderr)

    def test_rejects_invalid_timeout(self):
        for value in ("0", "-1", "nan", "inf"):
            with self.subTest(value=value):
                result, _ = self.run_child("print('unused')", value)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("timeout", result.stderr)

    def test_requires_boot_markers_in_order(self):
        result, _ = self.run_child("print('[boot] ready\\n[boot] rust_main')")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("order", result.stderr)


if __name__ == "__main__":
    unittest.main()
