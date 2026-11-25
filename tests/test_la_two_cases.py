"""Acceptance parser regressions. These traces exercise sequencing, not guest execution."""
import hashlib
import io
import json
import os
import sys
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts import la_firstcase
from scripts.la_firstcase import validate
from scripts.smoke import BootResult


WRITE = {"path": "/musl/basic/write", "bytes": 60224, "sha256": "a" * 64}
GETPID = {"path": "/musl/basic/getpid", "bytes": 60064, "sha256": "b" * 64}
FIXTURE = {"image_bytes": 4096, "program": WRITE}
BOOT = [
    "[boot] arch=loongarch64",
    "[boot] ready",
    "[la-disk] virtio-blk-pci readonly=true sectors=8",
]
EXIT = "[la-firstcase] syscall=exit from_plv=3 code=0"
GROUP_START = "#### OS COMP TEST GROUP START basic-musl ####"
GROUP_END = "#### OS COMP TEST GROUP END basic-musl ####"
END = "[la-batch] shutdown after 2 cases"


def program_trace(program, output):
    name = program["path"].split("/")[-1]
    return [
        "[la-firstcase] loaded path={path} bytes={bytes} sha256={sha256}".format(**program),
        "[la-firstcase] user entry=0x11000 sp=0x23ef0",
        "[la-firstcase] syscall=write from_plv=3",
        f"========== START test_{name} ==========",
        *output,
        f"========== END test_{name} ==========",
        EXIT,
    ]


FIRST = program_trace(WRITE, ["Hello operating system contest."])
GETPID_TRAP = "[la-firstcase] syscall=getpid from_plv=3 pid=2"
SECOND = program_trace(GETPID, ["getpid success.", "pid = 2"]) + [GETPID_TRAP]
REAP1 = "[la-batch] reaped pid=1 path=/musl/basic/write code=0"
REAP2 = "[la-batch] reaped pid=2 path=/musl/basic/getpid code=0"
BATCH_BOOT = BOOT + [GROUP_START]
BATCH_END = [REAP2, GROUP_END, END]
TRACE = BATCH_BOOT + FIRST + [REAP1] + SECOND + BATCH_END


def serial(lines):
    return ("\n".join(lines) + "\n").encode()


class LaTwoCasesTests(unittest.TestCase):
    def test_runs_from_a_source_export(self):
        with TemporaryDirectory() as directory:
            work = Path(directory)
            source = work / "export"
            (source / "tools").mkdir(parents=True)
            image = work / "sdcard-la.img"
            image.write_bytes(b"\0" * FIXTURE["image_bytes"])
            fixture = {**FIXTURE, "image_sha256": hashlib.sha256(image.read_bytes()).hexdigest()}
            (source / "tools/loongarch-firstcase-fixture.json").write_text(json.dumps(fixture))
            (source / "tools/loongarch-secondcase-fixture.json").write_text(json.dumps(GETPID))
            kernel = work / "kernel-la"
            kernel.write_bytes(b"test kernel")
            output = serial(TRACE)
            args = ["la_firstcase.py", "--image", str(image), "--two-cases"]
            with (
                patch.object(la_firstcase, "ROOT", source),
                patch.object(la_firstcase, "run_boot", return_value=BootResult(output, 0, False, 0.01, None)),
                patch.dict(os.environ, KERNEL_LA=str(kernel)),
                patch.object(sys, "argv", args),
                redirect_stdout(io.TextIOWrapper(io.BytesIO(), encoding="utf-8")),
                redirect_stderr(io.StringIO()),
            ):
                self.assertEqual(la_firstcase.main(), 0)
            report_path, = (source / "build").glob("la-two-cases-*/result.json")
            report = json.loads(report_path.read_text())
            self.assertTrue(report["pass"])
            self.assertIsNone(report["source_revision"])
            self.assertIsNone(report["source_dirty"])
            self.assertRegex(report["source_sha256"], r"^[0-9a-f]{64}$")

    def test_each_status_is_bound_to_the_process_that_just_ran(self):
        cases = validate(serial(TRACE), FIXTURE, GETPID)
        self.assertEqual([(c["path"], c["pid"], c["exit_code"]) for c in cases],
                         [(WRITE["path"], 1, 0), (GETPID["path"], 2, 0)])

    def test_writable_device_trace_requires_explicit_expectation(self):
        writable = serial(TRACE).replace(b"readonly=true", b"readonly=false")
        with self.assertRaisesRegex(ValueError, "readonly=true"):
            validate(writable, FIXTURE, GETPID)
        cases = validate(writable, FIXTURE, GETPID, backend_readonly=False)
        self.assertEqual([(case["pid"], case["exit_code"]) for case in cases], [(1, 0), (2, 0)])

    def test_truncated_overlapping_and_rebooted_runs_fail(self):
        invalid = [
            BATCH_BOOT + FIRST + [REAP1, END],
            BATCH_BOOT + FIRST[:-1] + SECOND + [EXIT, REAP1] + BATCH_END,
            BATCH_BOOT + SECOND + [REAP2] + FIRST + [REAP1, GROUP_END, END],
            BATCH_BOOT + FIRST + [REAP1] + BATCH_BOOT + SECOND + BATCH_END,
            TRACE + [END],
            [record for record in TRACE if record != GROUP_START],
            [record for record in TRACE if record != GROUP_END],
        ]
        for trace in invalid:
            with self.subTest(trace=trace), self.assertRaises(ValueError):
                validate(serial(trace), FIXTURE, GETPID)

    def test_wrong_or_conflicting_evidence_fails(self):
        for old, new in [
            (EXIT, EXIT.replace("code=0", "code=7")),
            (EXIT, EXIT + "\n" + EXIT),
            (REAP2, REAP2.replace("pid=2", "pid=1")),
            (REAP2, REAP2.replace("code=0", "code=3")),
            ("pid = 2", "pid = 1"),
            ("syscall=getpid from_plv=3", "syscall=getpid from_plv=0"),
            ("getpid success.", GETPID_TRAP + "\ngetpid success."),
            (GETPID["sha256"], WRITE["sha256"]),
        ]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                validate(serial(TRACE).replace(old.encode(), new.encode()), FIXTURE, GETPID)

    def test_single_case_keeps_its_own_acceptance(self):
        self.assertEqual(validate(serial(BOOT + FIRST), FIXTURE)[0]["exit_code"], 0)
        with self.assertRaises(ValueError):
            validate(serial(TRACE), FIXTURE)
