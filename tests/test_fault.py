"""Execute real illegal instructions; a panic or timeout alone is insufficient."""
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def qemu_tool(arch):
    name = f"qemu-system-{arch}"
    return shutil.which(name) or str(ROOT / ".tools/usr/bin" / name)


@unittest.skipUnless(all(Path(qemu_tool(a)).is_file() for a in ("riscv64", "loongarch64")),
                     "real two-architecture QEMU tools required")
class FaultTests(unittest.TestCase):
    def test_illegal_instruction_has_cause_pc_and_emergency_handler(self):
        with tempfile.TemporaryDirectory(prefix="nailong-fault-test-") as directory:
            root = Path(directory)
            for name in ("kernel", ".cargo", "scripts"):
                shutil.copytree(ROOT / name, root / name)
            for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "Makefile"):
                shutil.copyfile(ROOT / name, root / name)
            env = os.environ.copy()
            env["LD_LIBRARY_PATH"] = str(ROOT / ".tools/usr/lib/x86_64-linux-gnu") + (
                ":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else "")
            env["QEMU"] = qemu_tool("riscv64")
            env["QEMU_LA"] = qemu_tool("loongarch64")
            firmware = ROOT / ".tools/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin"
            if firmware.is_file():
                env["SBI"] = str(firmware)
            for arch, target, cause, base in (
                ("riscv64", "build", 2, 0x80200000),
                ("loongarch64", "build-la", 13, 0x200000),
            ):
                with self.subTest(arch=arch):
                    built = subprocess.run(["make", target, "FEATURES=boot-fault"], cwd=root,
                                           env=env, capture_output=True, text=True, timeout=30)
                    self.assertEqual(built.returncode, 0, built.stdout + built.stderr)
                    script = "qemu.sh" if arch == "riscv64" else "qemu-la.sh"
                    result = subprocess.run([
                        sys.executable, "scripts/smoke.py", "--arch", arch, "--timeout", "5",
                        "--log", f"fault-{arch}.log", "--", "sh", f"scripts/{script}",
                    ], cwd=root, env=env, capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(result.returncode, 0)
                    text = result.stdout + result.stderr
                    match = re.search(
                        rf"PANIC: exception arch={arch} cause=(0x[0-9a-f]+) "
                        r"pc=(0x[0-9a-f]+) addr=(0x[0-9a-f]+) sp=(0x[0-9a-f]+)", text)
                    self.assertIsNotNone(match, text)
                    self.assertEqual(int(match[1], 16), cause)
                    self.assertTrue(base <= int(match[2], 16) < base + 0x100000)
                    self.assertNotIn("[boot] ready", text)
                    self.assertNotIn("timeout after", text)


if __name__ == "__main__":
    unittest.main()
