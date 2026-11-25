"""Validate evidence against independent ELF fixtures and source changes."""
import hashlib
import importlib
from pathlib import Path
import struct
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))


def elf_fixture(machine=243, entry=0x80200000, flags=5):
    ident = b"\x7fELF\x02\x01\x01" + bytes(9)
    header = struct.pack("<16sHHIQQQIHHHHHH", ident, 2, machine, 1, entry, 64, 0,
                         0, 64, 56, 1, 0, 0, 0)
    program = struct.pack("<IIQQQQQQ", 1, flags, 0, 0x80200000, 0x80200000,
                          120, 4096, 4096)
    return header + program


class EvidenceTests(unittest.TestCase):
    def module(self, name):
        self.assertTrue((ROOT / "scripts" / f"{name}.py").is_file(),
                        f"Missing evidence implementation: {name}")
        return importlib.import_module(name)

    def inspect(self, data, arch="riscv64"):
        module = self.module("elfcheck")
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "kernel.elf"
            path.write_bytes(data)
            return module.inspect_elf(path, arch)

    def test_reads_real_elf_fields_and_hash(self):
        data = elf_fixture()
        result = self.inspect(data)
        self.assertEqual(result["machine"], 243)
        self.assertEqual(result["entry"], 0x80200000)
        self.assertEqual(result["sha256"], hashlib.sha256(data).hexdigest())
        self.assertTrue(result["executable_ranges"])

    def test_rejects_wrong_architecture(self):
        self.module("elfcheck")
        with self.assertRaisesRegex(ValueError, "architecture"):
            self.inspect(elf_fixture(machine=258))

    def test_rejects_entry_outside_executable_load(self):
        self.module("elfcheck")
        with self.assertRaisesRegex(ValueError, "entry"):
            self.inspect(elf_fixture(entry=0x90000000))

    def test_rejects_writable_executable_load(self):
        self.module("elfcheck")
        with self.assertRaisesRegex(ValueError, "writable"):
            self.inspect(elf_fixture(flags=7))

    def test_rejects_truncated_elf(self):
        self.module("elfcheck")
        with self.assertRaisesRegex(ValueError, "truncated"):
            self.inspect(elf_fixture()[:80])

    def test_rejects_invalid_header_size(self):
        data = bytearray(elf_fixture())
        struct.pack_into("<H", data, 52, 0)
        with self.assertRaisesRegex(ValueError, "header size"):
            self.inspect(data)

    def test_rejects_invalid_load_alignment(self):
        data = bytearray(elf_fixture())
        struct.pack_into("<Q", data, 112, 3)
        with self.assertRaisesRegex(ValueError, "alignment"):
            self.inspect(data)

    def test_rejects_load_address_overflow(self):
        data = bytearray(elf_fixture(entry=2**64 - 8))
        struct.pack_into("<Q", data, 80, 2**64 - 8)
        with self.assertRaisesRegex(ValueError, "overflow"):
            self.inspect(data)

    def test_fingerprint_tracks_actual_source_bytes(self):
        module = self.module("validate")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text("old")
            before = module.source_identity(root)["sha256"]
            (root / "build").mkdir()
            (root / "build/log").write_text("generated")
            (root / "sdcard-rv.img").write_bytes(b"downloaded disk")
            self.assertEqual(before, module.source_identity(root)["sha256"])
            (root / ".git").write_text("gitdir: /some/managed/worktree")
            with patch.object(module.subprocess, "check_output", side_effect=["fixture\n", b""]):
                self.assertEqual(before, module.source_identity(root)["sha256"],
                                 "A linked worktree pointer is metadata, not source")
            (root / ".git").unlink()
            (root / "Cargo.toml").write_text("new")
            self.assertNotEqual(before, module.source_identity(root)["sha256"])

    def test_expected_fault_requires_actual_cause_and_executable_pc(self):
        module = self.module("validate")
        meta = {"executable_ranges": [[0x80200000, 0x80201000]]}
        output = (b"[boot] rust_main\n[boot] arch=riscv64\n"
                  b"[boot] PANIC: exception arch=riscv64 cause=0x2 "
                  b"pc=0x80200020 addr=0x0 sp=0x80210000\n")
        self.assertTrue(module.expected_failure("fault", "riscv64", output, False, 0, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64", b"PANIC", False, 1, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64",
                                                output.replace(b"cause=0x2", b"cause=0x5"),
                                                False, 1, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64",
                                                output.replace(b"0x80200020", b"0x123"),
                                                False, 1, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64", output, True, -9, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64", output, False, -9, meta))
        self.assertFalse(module.expected_failure("fault", "riscv64", output, False, 2, meta))

    def test_expected_hang_requires_ready_and_timeout(self):
        module = self.module("validate")
        ready = (b"[boot] rust_main\n[boot] arch=loongarch64\n[boot] ready\n"
                 b"[boot] injected hang\n")
        self.assertTrue(module.expected_failure("hang", "loongarch64", ready, True, -9, {}))
        self.assertFalse(module.expected_failure("hang", "loongarch64", b"", True, -9, {}))
        self.assertFalse(module.expected_failure("hang", "loongarch64", ready, False, 0, {}))
        self.assertFalse(module.expected_failure("hang", "loongarch64", ready, True, 0, {}))
        self.assertFalse(module.expected_failure("hang", "loongarch64",
                                                ready.replace(b"[boot] injected hang\n", b""),
                                                True, -9, {}))
        self.assertFalse(module.expected_failure("hang", "loongarch64",
                                                ready + b"[kernel] Panicked\n", True, -9, {}))

    def test_failed_restore_boot_is_not_reported_as_restored(self):
        module = self.module("validate")
        smoke = self.module("smoke")
        failed = smoke.BootResult(b"", 1, False, 0.01, "no boot output")
        identity = {"commit": None, "dirty": None, "sha256": "test", "file_count": 0}
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            with patch.object(sys, "argv", ["validate.py", "--out", directory]), \
                 patch.object(module, "source_identity", return_value=identity), \
                 patch.object(module, "build_step", side_effect=[RuntimeError("initial failure"),
                              {"passed": True, "log": "restore.log"}]), \
                 patch.object(module, "inspect_elf", return_value={"sha256": "test"}), \
                 patch.object(module, "run_boot", return_value=failed):
                self.assertEqual(module.main(), 1)
            import json
            report = json.loads((out / "report.json").read_text())
            self.assertFalse(report["restored"])
            self.assertFalse(report["passed"])


if __name__ == "__main__":
    unittest.main()
