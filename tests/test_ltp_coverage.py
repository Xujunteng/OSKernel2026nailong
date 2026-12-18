# SPDX-License-Identifier: GPL-3.0-only
"""Synthetic log tests, never counted as guest evidence."""
import unittest

from scripts.ltp_coverage import compare, parse


def log(body, result="exit 0", libc="musl"):
    lines = [f"#### OS COMP TEST GROUP START ltp-{libc} ####", *body]
    if result == "exit 0":
        lines.append(f"#### OS COMP TEST GROUP END ltp-{libc} ####")
    lines.extend([f"[contest] finished /{libc}/ltp_testcode.sh: {result}",
                  "[contest] finished all 1 scripts"])
    return [f"{t/2:.4f} {line}" for t, line in enumerate(lines)]


CASE = ["RUN LTP CASE x", "x: TPASS: first", "passed 999", "Summary:",
        "passed 2", "skipped 1", "FAIL LTP CASE x : 0"]


class Coverage(unittest.TestCase):
    def test_count_summaries_once_and_only_on_completion(self):
        run = parse(log(CASE + ["RUN LTP CASE y", "Summary:", "passed 4"], "timeout"))
        self.assertEqual(run["unfinished"], "y")
        self.assertEqual(run["totals"]["completed"], 1)
        self.assertEqual(run["totals"]["summary_passed"], 2)
        self.assertEqual(run["cases"]["x"]["seconds"], 3)
        self.assertEqual(run["cases"]["x"]["skipped"], 1)
        self.assertIsNone(run["cases"]["y"]["exit"])

    def test_expirations_are_not_exit_codes(self):
        run = parse(log(["RUN LTP CASE z", "[ltp-budget] expired pid=4",
                         "[ltp-budget] expired pid=5", "FAIL LTP CASE z : 137",
                         "RUN LTP CASE w", "TCONF: skipped", "FAIL LTP CASE w : 137"]))
        self.assertEqual(run["totals"]["expired_cases"], 1)
        self.assertEqual(run["totals"]["tconf_lines"], 1)
        self.assertEqual(run["totals"]["exit_zero"], 0)
        diff = compare(run, parse(log(CASE)))
        self.assertEqual(diff["gained"], ["x"])
        self.assertEqual(diff["lost"], ["w", "z"])

    def test_common_case_exit_changes_are_separate_from_coverage(self):
        before = parse(log(CASE))
        after = parse(log(CASE[:-1] + ["FAIL LTP CASE x : 1"]))
        diff = compare(before, after)
        self.assertEqual(diff["changed_exit"], {"x": [0, 1]})
        self.assertEqual(diff["delta"]["exit_zero"], -1)
        self.assertEqual(diff["gained"], [])
        self.assertEqual(diff["lost"], [])

    def test_lost_assertions_despite_same_exit(self):
        before = parse(log(CASE))
        after = parse(log([line.replace("passed 2", "passed 1") for line in CASE]))
        diff = compare(before, after)
        self.assertEqual(diff["changed_exit"], {})
        self.assertEqual(diff["changed_passed"], {"x": [2, 1]})

    def test_reject_invalid_logs(self):
        for bad in [log(CASE)[:-1], log(CASE, "exit 1"), log(CASE * 2),
                    log(CASE[:-1]), log(CASE + ["[panic]"]),
                    log(CASE[:-1] + ["FAIL LTP CASE y : 1"]),
                    log(["RUN LTP CASE a"] + CASE), ["nan boot"] + log(CASE),
                    ["0"] + log(CASE), ["1 boot"] + log(CASE)]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                parse(bad)

    def test_reject_cross_libc(self):
        with self.assertRaises(ValueError):
            compare(parse(log(CASE)), parse(log(CASE, libc="glibc")))
