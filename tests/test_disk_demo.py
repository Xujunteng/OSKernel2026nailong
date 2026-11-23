import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from record_demo import record_disk_runs


class DiskDemoTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.rv = self.run_dir("riscv64", "rv-batch", "exited")
        self.la = self.run_dir("loongarch64", "la-batch", "reaped")

    def run_dir(self, arch, prefix, event):
        directory = self.root / arch
        directory.mkdir()
        cases = [
            {"path": f"/musl/basic/{name}", "pid": pid, "exit_code": 0}
            for pid, name in enumerate(("write", "getpid"), 1)
        ]
        command = ["sh", "/private/tree/scripts/qemu.sh"]
        image = f"/private/fixtures/{arch}.img"
        command.extend(("-drive", f"file={image},format=raw,readonly=on"))
        report = {
            "pass": True,
            "qemu_returncode": 0,
            "timed_out": False,
            "source_revision": "a" * 40,
            "source_dirty": False,
            "command": command,
            "image": image,
            "cases": cases,
        }
        (directory / "result.json").write_text(json.dumps(report), encoding="utf-8")
        record = [
            f"[boot] arch={arch}",
            "excluded noise",
            "========== START test_write ==========",
            "Hello operating system contest.",
            "========== END test_write ==========",
            f"[{prefix}] {event} pid=1 path=/musl/basic/write code=0",
            "========== START test_getpid ==========",
            "getpid success.",
            "pid = 2",
            "========== END test_getpid ==========",
            f"[{prefix}] {event} pid=2 path=/musl/basic/getpid code=0",
            f"[{prefix}] shutdown after 2 cases",
        ]
        (directory / "serial.log").write_text("\n".join(record) + "\n", encoding="utf-8")
        return directory

    def test_replays_serial_and_records_source_without_local_paths(self):
        out = self.root / "demo"
        _, _, _ = record_disk_runs(out, self.rv, self.la)
        rows = (out / "session.cast").read_text(encoding="utf-8").splitlines()
        events = "".join(json.loads(row)[2] for row in rows[1:])
        self.assertIn("[rv-batch] exited pid=2 path=/musl/basic/getpid code=0", events)
        self.assertIn("[la-batch] reaped pid=1 path=/musl/basic/write code=0", events)
        self.assertNotIn("excluded noise", events)
        self.assertNotIn("/private/", events)
        metadata = json.loads((out / "metadata.json").read_text(encoding="utf-8"))
        self.assertEqual(metadata["source"]["commit"], "a" * 40)
        self.assertEqual(set(metadata["evidence"]), {"riscv64", "loongarch64"})
        self.assertFalse(metadata["is_official_score"])

    def test_rejects_mismatched_source_and_single_case_reports(self):
        path = self.rv / "result.json"
        base = json.loads(path.read_text(encoding="utf-8"))
        for changes in (
            {"source_revision": "b" * 40},
            {"source_dirty": True},
            {"cases": base["cases"][:1]},
            {"timed_out": True},
        ):
            with self.subTest(changes=changes):
                path.write_text(json.dumps(base | changes), encoding="utf-8")
                out = self.root / "demo"
                with self.assertRaises(ValueError):
                    record_disk_runs(out, self.rv, self.la)
                self.assertFalse(out.exists())

    def test_rejects_exit_missing_from_serial(self):
        path = self.la / "serial.log"
        serial = path.read_text(encoding="utf-8")
        path.write_text(serial.replace("getpid code=0", "getpid code=1"), encoding="utf-8")
        with self.assertRaises(ValueError):
            record_disk_runs(self.root / "demo", self.rv, self.la)
