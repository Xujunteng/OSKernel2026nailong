"""Keep the selected ch5 baseline executable, not just a README claim."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class Ch5Tests(unittest.TestCase):
    def test_ch5_smoke_requires_ordered_child_wait_and_clean_init_exit(self):
        good = ("[boot] rust_main\n[boot] arch=riscv64\n"
                "[boot] baseline=rcore-ch5@test\n[boot] ready\n"
                "pid 2: Hello world from user mode program!\n"
                "pid 1: got child info:: pid 2, exit code: 0\n"
                "[ch5] init exited code=0\n")
        for output, want in [(good, 0),
                             (good.replace("got child info::", "not waited"), 1),
                             (good.replace("init exited code=0", "init exited code=7"), 1),
                             (good.replace("init exited code=0", "init exited code=01"), 1),
                             (good.replace("[boot] ready\n", "") + "[boot] ready\n", 1)]:
            with self.subTest(output=output), tempfile.TemporaryDirectory() as directory:
                result = subprocess.run([
                    sys.executable, str(ROOT / "scripts/smoke.py"), "--arch", "riscv64",
                    "--log", str(Path(directory) / "boot.log"), "--", sys.executable,
                    "-c", f"print({output!r})"], capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, want, result.stdout + result.stderr)

    def test_riscv_boot_only_log_cannot_pass_ch5_smoke(self):
        output = "[boot] rust_main\n[boot] arch=riscv64\n[boot] ready\n"
        with tempfile.TemporaryDirectory() as directory:
            result = subprocess.run([
                sys.executable, str(ROOT / "scripts/smoke.py"), "--arch", "riscv64",
                "--log", str(Path(directory) / "boot.log"), "--", sys.executable,
                "-c", f"print({output!r})"], capture_output=True, text=True, timeout=5)
            self.assertNotEqual(result.returncode, 0,
                                "RV smoke accepted a ch1-style boot without any user execution")

    def test_default_kernel_executes_ch5_user_processes(self):
        qemu = shutil.which("qemu-system-riscv64") or str(
            ROOT / ".tools/usr/bin/qemu-system-riscv64")
        if not Path(qemu).is_file():
            self.skipTest("actual RV QEMU required")
        with tempfile.TemporaryDirectory(prefix="nailong-ch5-regression-") as directory:
            root = Path(directory)
            for name in ("kernel", ".cargo", "os", "user", "vendor", "scripts"):
                if (ROOT / name).is_dir():
                    shutil.copytree(ROOT / name, root / name,
                                    ignore=shutil.ignore_patterns("target", "__pycache__"))
            for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "Makefile"):
                shutil.copyfile(ROOT / name, root / name)
            built = subprocess.run(["make", "build", "FEATURES="], cwd=root,
                                   capture_output=True, text=True, timeout=120)
            self.assertEqual(built.returncode, 0, built.stdout + built.stderr)
            env = os.environ.copy()
            env["QEMU"] = qemu
            env["LD_LIBRARY_PATH"] = str(ROOT / ".tools/usr/lib/x86_64-linux-gnu")
            firmware = ROOT / ".tools/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin"
            if firmware.is_file():
                env["SBI"] = str(firmware)
            boot = subprocess.run(["sh", "scripts/qemu.sh"], cwd=root, env=env,
                                  capture_output=True, text=True, timeout=15)
            self.assertEqual(boot.returncode, 0, boot.stdout + boot.stderr)
            self.assertIn("Hello world from user mode program!", boot.stdout)
            self.assertIn("got child info::", boot.stdout)
            self.assertIn("[ch5] init exited code=0", boot.stdout)


if __name__ == "__main__":
    unittest.main()
