"""Keep the selected ch5 baseline executable, not just a README claim."""
import os
from pathlib import Path
import re
import selectors
import signal
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from support import copy_build_tree, qemu_environment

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
                             (good + "[ch5] init exited code=9\n", 1),
                             (good.replace("exit code: 0", "exit code: 7"), 1),
                             (good.replace("info:: pid 2", "info:: pid 3"), 1),
                             (good.replace("[ch5] init exited code=0\n", "")
                              .replace("pid 1: got", "[ch5] init exited code=0\npid 1: got")
                              + "[ch5] init exited code=01\n", 1),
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
            build_env = qemu_environment()
            build_env.update(CH5_INIT_APP="invalid", SMOKE_PROFILE="ch5-usertests")
            built = subprocess.run(["make", "smoke", "FEATURES="], cwd=root, env=build_env,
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

    def test_idle_shell_accepts_input_without_spurious_bytes_or_panic(self):
        if not Path(qemu_environment()["QEMU"]).is_file():
            self.skipTest("actual QEMU required")
        with tempfile.TemporaryDirectory(prefix="nailong-shell-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            built = subprocess.run(["make", "build", "CH5_INIT_APP=initproc"], cwd=root,
                                   capture_output=True, text=True, timeout=120)
            self.assertEqual(built.returncode, 0, built.stdout + built.stderr)
            process = subprocess.Popen(["sh", "scripts/qemu.sh"], cwd=root,
                                       env=qemu_environment(), stdin=subprocess.PIPE,
                                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                       start_new_session=True)
            selector = selectors.DefaultSelector()
            selector.register(process.stdout, selectors.EVENT_READ)
            output = bytearray()

            def collect_until(marker, seconds):
                deadline = time.monotonic() + seconds
                while marker not in output and time.monotonic() < deadline:
                    for key, _ in selector.select(.05):
                        data = os.read(key.fileobj.fileno(), 16384)
                        if not data:
                            return
                        output.extend(data)

            try:
                collect_until(b">> ", 5)
                self.assertIn(b">> ", output)
                time.sleep(.25)
                try:
                    process.stdin.write(b"hello_world\r")
                    process.stdin.flush()
                except BrokenPipeError:
                    pass
                collect_until(b"exited with code 0", 5)
                self.assertIn(b"Hello world from user mode program!", output)
                self.assertIn(b"exited with code 0", output)
                self.assertNotIn(b"\xff", output)
                self.assertIsNone(re.search(rb"panic|fatal", output, re.IGNORECASE))
            finally:
                selector.close()
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                process.wait()
                process.stdin.close()
                process.stdout.close()

    def test_mixed_parallel_profiles_do_not_overwrite_running_kernel(self):
        env = qemu_environment()
        if not Path(env["QEMU"]).is_file():
            self.skipTest("actual QEMU required")
        with tempfile.TemporaryDirectory(prefix="nailong-mixed-profiles-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            wrapper = root / "qemu-delay.py"
            wrapper.write_text(
                "#!/usr/bin/env python3\nimport fcntl,os,sys,time\nfrom pathlib import Path\n"
                f"counter=Path({str(root / 'starts')!r})\n"
                "with counter.open('a+') as stream:\n"
                " fcntl.flock(stream,fcntl.LOCK_EX);stream.write('start\\n');stream.flush()\n"
                "deadline=time.monotonic()+5\n"
                "while counter.read_text().count('start')<2 and time.monotonic()<deadline:time.sleep(.02)\n"
                f"os.execv({env['QEMU']!r}, ['qemu-system-riscv64', *sys.argv[1:]])\n")
            wrapper.chmod(0o755)
            env["QEMU"] = str(wrapper)
            # The launcher can deliberately wait for up to five seconds,
            # which must not eat into the teaching suite's usual boot window.
            result = subprocess.run(["make", "-j4", "build", "smoke-ch5-tests", "smoke", "TIMEOUT=30"],
                                    cwd=root, env=env, capture_output=True, text=True, timeout=150)
            self.assertEqual(result.returncode, 0, result.stdout[-3000:] + result.stderr[-1000:])
            self.assertIn("got child info::", result.stdout)
            self.assertIn("Usertests passed!", result.stdout)
            self.assertNotEqual((root / "kernel-rv").read_bytes(),
                                (root / "build/kernels/ch5-usertests.elf").read_bytes())


if __name__ == "__main__":
    unittest.main()
