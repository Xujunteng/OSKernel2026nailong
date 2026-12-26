# SPDX-License-Identifier: GPL-3.0-only
"""lmbench 计时与子进程执行证据分别记录。"""
import hashlib
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import run_disk_suite as suite


FORK = b"Process fork+exit: 100 microseconds"
EXEC = b"Process fork+execve: 250.50 microseconds"
SHELL = b"Process fork+/bin/sh -c: 300 microseconds"
MISSING = b"/tmp/hello: line 1: /code/lmbench_src/bin/build/lmbench_all: not found"
FORMAT = b"sh: can't execute '/tmp/hello': Exec format error"
COPY = b"cp: can't create '/tmp/hello': Permission denied"
ROWS = [{"name": "lmbench Process fork+execve:(microseconds)", "score": 1.5, "res": 250.5},
        {"name": "lmbench Process fork+/bin/sh -c:(microseconds)", "score": 1.75, "res": 300},
        *({"name": f"other {i}", "score": 1, "res": 10} for i in range(34))]


class LmbenchStatusTests(unittest.TestCase):
    def test_positive_timings_do_not_prove_execution(self):
        evidence = suite.lmbench_execution([FORK, EXEC, SHELL], ROWS)
        self.assertEqual(evidence["exec"]["status"], "unverified")
        self.assertEqual(evidence["shell"]["status"], "unverified")
        self.assertEqual(evidence["errors"], [])
        self.assertEqual(evidence["other_score"], 34)

    def test_errors_are_scoped_to_the_observed_phase_without_a_judge(self):
        denied = b"execve /tmp/hello: Permission denied"
        evidence = suite.lmbench_execution([FORK, denied, EXEC, FORMAT, SHELL], None)
        self.assertEqual(evidence["exec"]["status"], "failed")
        self.assertEqual(evidence["shell"]["status"], "failed")
        self.assertIsNone(evidence["exec"]["raw_score"])
        self.assertIsNone(evidence["other_score"])
        self.assertEqual([row["stage"] for row in evidence["errors"]], ["exec", "shell"])

    def test_incomplete_or_ambiguous_sequence_does_not_guess(self):
        for lines in ([FORK, MISSING, SHELL], [FORK, EXEC, MISSING, EXEC, SHELL],
                      [FORK, SHELL, MISSING, EXEC], [FORK, EXEC, SHELL, MISSING]):
            with self.subTest(lines=lines):
                evidence = suite.lmbench_execution(lines, ROWS[:-1])
                self.assertEqual(evidence["exec"]["status"], "unverified")
                self.assertEqual(evidence["shell"]["status"], "unverified")
                self.assertIsNone(evidence["errors"][0]["stage"])
                self.assertIsNone(evidence["other_score"])

    def test_missing_measurement_and_partial_frame_do_not_form_subtotal(self):
        rows = [*ROWS[:-1], dict(ROWS[-1], res=0, score=0)]
        self.assertIsNone(suite.lmbench_execution([FORK, EXEC, SHELL], rows)["other_score"])
        evidence = suite.lmbench_execution([FORK, EXEC, FORMAT, SHELL], ROWS, complete=False)
        self.assertEqual(evidence["shell"]["status"], "unverified")
        self.assertIsNone(evidence["errors"][0]["stage"])
        self.assertIsNone(evidence["other_score"])

    def run_probe(self, body, *, before=(), after=(), end=True):
        case = {"script_probe": True, "path": "/musl/busybox"}
        group = {"group": "lmbench", "libc": "musl", "script_probe": case}
        close = [b"#### OS COMP TEST GROUP END lmbench-musl ####"] if end else []
        lines = [
            b"#### OS COMP TEST GROUP START probe-lmbench-musl ####",
            b"[c-suite] begin 1 /musl/busybox", b"[c-suite] verified 1", *before,
            b"#### OS COMP TEST GROUP START lmbench-musl ####", *body,
            *close, *after, b"[c-suite] end 1 exit 0",
            b"#### OS COMP TEST GROUP END probe-lmbench-musl ####", b"[c-suite] complete 1",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            image = path / "fixture"
            image.write_bytes(b"unused")
            meta = {"path": image, "sha256": hashlib.sha256(image.read_bytes()).hexdigest()}
            with (patch.object(suite, "build", return_value=image),
                  patch.object(suite, "capture", return_value=(list(enumerate(lines)), 0, None, 1)),
                  patch.object(suite, "score", return_value=ROWS) as judge):
                suite.run("rv", [(group, [case])], meta, path, 1, path)
            if end:
                judge.assert_called_once_with(path, "lmbench-musl", b"\n".join(body) + b"\n")
            else:
                judge.assert_not_called()
            self.assertEqual(Path(case["raw_output"]).read_bytes().splitlines(), lines[2:-3])
        return case

    def test_runner_preserves_score_errors_and_original_output_on_shell_failure(self):
        case = self.run_probe([FORK, EXEC, MISSING, MISSING, SHELL])
        self.assertEqual(case["exit_code"], 0)
        self.assertEqual(case["first_failure"], MISSING.decode())
        self.assertEqual(case["judge_result"], ROWS)
        execution = case["lmbench_execution"]
        self.assertEqual(execution["exec"]["status"], "unverified")
        self.assertEqual(execution["shell"]["status"], "failed")
        self.assertEqual(execution["shell"]["error_count"], 2)
        self.assertEqual(execution["shell"]["raw_score"], 1.75)
        self.assertEqual(execution["other_score"], 34)

    def test_copy_failure_is_not_a_shell_failure(self):
        for message in (COPY, b"cp: /tmp/hello: not found",
                        b"cp: cannot create regular file '/tmp/hello': Permission denied",
                        b"cp: can't stat 'hello': No such file or directory"):
            with self.subTest(message=message):
                case = self.run_probe([FORK, EXEC, message, SHELL])
                result = case["lmbench_execution"]
                self.assertEqual(result["shell"]["status"], "unverified")
                self.assertEqual(result["copy"]["status"], "failed")
                self.assertEqual(result["copy"]["error_count"], 1)
                self.assertEqual(result["errors"], [{"line": 5, "stage": "copy", "text": message.decode()}])
                self.assertEqual(case["first_failure"], message.decode())

    def test_copy_and_shell_errors_can_coexist(self):
        case = self.run_probe([FORK, EXEC, COPY, FORMAT, SHELL])
        result = case["lmbench_execution"]
        self.assertEqual([e["stage"] for e in result["errors"]], ["copy", "shell"])
        self.assertEqual(result["shell"]["error_count"], 1)
        self.assertEqual(case["first_failure"], COPY.decode())

    def test_ignore_timings_and_errors_outside_group(self):
        noise = [FORK, EXEC, FORMAT, SHELL]
        for before, after in ((noise, []), ([], noise)):
            with self.subTest(before=before):
                case = self.run_probe([b"no process samples"], before=before, after=after)
                self.assertIsNone(case["first_failure"])
                result = case["lmbench_execution"]
                self.assertEqual(result["errors"], [])
                self.assertEqual(result["shell"]["status"], "unverified")

    def test_outside_duplicate_timing_does_not_hide_inside_failure(self):
        case = self.run_probe([FORK, EXEC, MISSING, SHELL], before=[FORK, EXEC, FORMAT, SHELL])
        result = case["lmbench_execution"]
        self.assertEqual(result["shell"]["status"], "failed")
        self.assertEqual(result["errors"], [{"line": 9, "stage": "shell", "text": MISSING.decode()}])
        self.assertEqual(case["first_failure"], MISSING.decode())

    def test_missing_end_does_not_attribute_errors_to_group(self):
        case = self.run_probe([FORK, EXEC, COPY, MISSING, SHELL], end=False)
        self.assertFalse(case["script_frame_complete"])
        result = case["lmbench_execution"]
        self.assertEqual(result["errors"], [])
        self.assertIsNone(result["other_score"])

    def test_repeated_or_reversed_boundaries_are_not_valid(self):
        start = b"#### OS COMP TEST GROUP START lmbench-glibc ####"
        end = b"#### OS COMP TEST GROUP END lmbench-glibc ####"
        for lines in ([start, start, end], [start, end, end], [end, start], [end]):
            with self.subTest(lines=lines):
                self.assertIsNone(suite.script_frame(lines, "lmbench-glibc"))
