# SPDX-License-Identifier: GPL-3.0-only
import unittest

from scripts.ltp_progress import summarize


class LtpProgress(unittest.TestCase):
    def test_exit_and_budget_are_independent(self):
        group, = summarize("""#### OS COMP TEST GROUP START ltp-musl ####
RUN LTP CASE one
one 1 TPASS  : pass
FAIL LTP CASE one : 0
RUN LTP CASE two
two.c:42: TPASS: one assertion
[ltp-budget] expired pid=20
FAIL LTP CASE two : 0
RUN LTP CASE three
TPASS: phase 1
TBROK: cleanup
FAIL LTP CASE three : 2
#### OS COMP TEST GROUP END ltp-musl ####""".splitlines())
        self.assertEqual(group["started"], 3)
        self.assertEqual(group["expired"], 1)
        self.assertEqual(group["tpass_lines"], 3)
        self.assertEqual(group["clean_tpass_lines"], 1)
        self.assertTrue(group["end_marker"])

    def test_truncated_and_mismatched_rows_are_not_passes(self):
        a, b = summarize("""#### OS COMP TEST GROUP START ltp-musl ####
RUN LTP CASE a
TPASS: partial
FAIL LTP CASE b : 0
RUN LTP CASE c
[contest] finished /musl/ltp_testcode.sh: timeout
TPASS: outside
#### OS COMP TEST GROUP START ltp-glibc ####
RUN LTP CASE b
TPASS: partial""".splitlines())
        self.assertEqual((a["incomplete"], b["incomplete"]), (2, 1))
        self.assertEqual(a["tpass_lines"], 1)
        self.assertFalse(a["end_marker"] or b["end_marker"])
        self.assertEqual(a["clean_tpass_lines"] + b["clean_tpass_lines"], 0)
