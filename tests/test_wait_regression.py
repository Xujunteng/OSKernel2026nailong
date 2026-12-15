# SPDX-License-Identifier: GPL-3.0-only
"""Synthetic framing checks only. QEMU evidence is recorded separately."""
import unittest

from scripts.a_wait_regression import cases, evaluate


class WaitRegressionTests(unittest.TestCase):
    def test_require_all_cases_and_clean_exit(self):
        lines = []
        for index, (libc, name, group, expected) in enumerate(cases("la"), 1):
            lines += [f"#### OS COMP TEST GROUP START {group} ####",
                      f"[c-suite] begin {index} /{libc}/busybox",
                      f"[c-suite] verified {index}"]
            lines += [f"{name} TPASS  : synthetic"] * expected
            lines += [f"[c-suite] end {index} exit 0",
                      f"#### OS COMP TEST GROUP END {group} ####"]
        log = "\n".join(lines + ["[c-suite] complete 8"])
        self.assertTrue(evaluate("la", log, 0)[0])
        self.assertFalse(evaluate("la", log, 124)[0])
        for bad in [log.replace("TPASS", "TFAIL", 1),
                    log.replace("TPASS", "skipped", 1),
                    log.replace("exit 0", "exit 1", 1),
                    log.replace("verified 3", "verified 4"),
                    log.replace("complete 8", "complete 4"),
                    log.replace("exit 0", "exit 0\nTBROK: error", 1),
                    log + "\n" + log]:
            self.assertFalse(evaluate("la", bad, 0)[0])
