"""A linker-only change must rebuild the ELF instead of copying stale output."""
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class BuildTests(unittest.TestCase):
    def test_loongarch_elf_and_linker_change(self):
        with tempfile.TemporaryDirectory(prefix="nailong-la-linker-test-") as directory:
            root = Path(directory)
            for name in ("kernel", ".cargo"):
                shutil.copytree(ROOT / name, root / name)
            for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "Makefile"):
                shutil.copyfile(ROOT / name, root / name)

            def build_entry():
                result = subprocess.run(["make", "build-la"], cwd=root, capture_output=True,
                                        text=True, timeout=30)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                data = (root / "kernel-la").read_bytes()
                self.assertEqual(data[:6], b"\x7fELF\x02\x01")
                self.assertEqual(int.from_bytes(data[18:20], "little"), 258)
                return int.from_bytes(data[24:32], "little")

            self.assertEqual(build_entry(), 0x200000)
            linker = root / "kernel/linker-loongarch64.ld"
            linker.write_text(linker.read_text().replace("0x200000", "0x400000"))
            self.assertEqual(build_entry(), 0x400000)

    def test_cargo_environment_cannot_redirect_published_artifact(self):
        with tempfile.TemporaryDirectory(prefix="nailong-cargo-env-test-") as directory:
            root = Path(directory)
            for name in ("kernel", ".cargo"):
                shutil.copytree(ROOT / name, root / name)
            for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "Makefile"):
                shutil.copyfile(ROOT / name, root / name)
            first = subprocess.run(["make", "all"], cwd=root, capture_output=True,
                                   text=True, timeout=30)
            self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
            source = root / "kernel/src/main.rs"
            original = source.read_text()
            for index, override in enumerate((
                {"CARGO_TARGET_DIR": str(root / "alternate-target")},
                {"CARGO_BUILD_TARGET": "x86_64-unknown-linux-gnu"},
            )):
                with self.subTest(override=override):
                    marker = f"[boot] ready rebuilt-{index}"
                    source.write_text(original.replace("[boot] ready", marker))
                    env = os.environ.copy()
                    env.update(override)
                    result = subprocess.run(["make", "all"], cwd=root, env=env,
                                            capture_output=True, text=True, timeout=30)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertTrue(marker.encode() in (root / "kernel-rv").read_bytes(),
                                    "Published kernel-rv does not contain the rebuilt marker")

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
