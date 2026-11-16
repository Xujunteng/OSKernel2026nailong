"""A linker-only change must rebuild the ELF instead of copying stale output."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class BuildTests(unittest.TestCase):
    def test_linker_change_rebuilds_kernel_entry(self):
        with tempfile.TemporaryDirectory(prefix="nailong-linker-test-") as directory:
            root = Path(directory)
            for name in ("kernel", ".cargo"):
                shutil.copytree(ROOT / name, root / name)
            for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "Makefile"):
                shutil.copyfile(ROOT / name, root / name)

            def build_entry():
                result = subprocess.run(["make", "all"], cwd=root, capture_output=True,
                                        text=True, timeout=30)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                # ELF64 little-endian e_entry; no host readelf dependency.
                data = (root / "kernel-rv").read_bytes()
                self.assertEqual(data[:6], b"\x7fELF\x02\x01")
                return int.from_bytes(data[24:32], "little")

            self.assertEqual(build_entry(), 0x80200000)
            linker = root / "kernel/linker.ld"
            linker.write_text(linker.read_text().replace("0x80200000", "0x80400000"))
            self.assertEqual(build_entry(), 0x80400000)


if __name__ == "__main__":
    unittest.main()
