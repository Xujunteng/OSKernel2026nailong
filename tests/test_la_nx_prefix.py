# SPDX-License-Identifier: GPL-3.0-only
"""Keep partial and internally failed scripts visible in NX comparisons."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import check_la_nx_prefix as nx


def log():
    rows = ["[boot] arch=loongarch64", "[la-disk] virtio-blk-pci readonly=true sectors=8388608"]
    for lib, group in nx.PREFIX:
        path = f"/{lib}/{group}_testcode.sh"
        rows.extend([f"[contest] running {path}",
                     f"#### OS COMP TEST GROUP START {group}-{lib} ####",
                     "ok",
                     f"#### OS COMP TEST GROUP END {group}-{lib} ####",
                     f"[contest] finished {path}: exit 0"])
    return ("\r\n".join(rows) + "\r\n").encode() + nx.BOUNDARY


class PrefixTests(unittest.TestCase):
    def parse(self, raw, **kwargs):
        def score(_, name, payload):
            return [{"name": name, "pass": 1, "total": 1},
                    {"name": "second", "pass": int(b"ok" in payload) + 1, "all": 2}]

        with patch.object(nx, "score", score):
            return nx.parse(raw, None, **kwargs)

    def test_compare_is_per_script_and_ignores_later_groups(self):
        old = self.parse(log())
        self.assertFalse(nx.compare(old, self.parse(log() + b"user fault ecode=13")))
        new = self.parse(log().replace(b"ok", b"user fault ecode=13", 1))
        issues = nx.compare(old, new)
        self.assertEqual(len(issues), 2)
        self.assertTrue(all("basic-musl" in issue for issue in issues))

    def test_dmesg_replay_is_not_a_second_boot(self):
        replay = log().replace(b"ok", b"[boot] arch=loongarch64\nok")
        self.assertEqual(self.parse(log()), self.parse(replay))

    def test_equal_count_can_still_lose_a_case(self):
        old = self.parse(log())
        new = self.parse(log())
        new["lua-glibc"]["passed"][1] = "other"
        self.assertIn("lost 1", nx.compare(old, new)[0])

    def test_even_full_counts_cannot_mask_timeout_or_missing_end(self):
        old = self.parse(log())
        for token, replacement in ((b"exit 0", b"timeout"), (b"GROUP END", b"GROUP START")):
            new = self.parse(log().replace(token, replacement, 1))
            self.assertTrue(nx.compare(old, new))
            self.assertTrue(nx.compare(new, old))

    def test_reject_truncation_reordering_reboot_and_wrong_disk(self):
        for raw in (log()[:-1], log().replace(b"ok", b"[boot] PANIC"), log().replace(b"/musl/", b"/glibc/", 1),
                    log().split(nx.BOUNDARY)[0] + log(),
                    log().replace(b"readonly=true", b"readonly=false")):
            with self.assertRaises(ValueError):
                self.parse(raw)

    def test_timeout_details_are_per_entry_and_do_not_change_scores(self):
        marker = b"#### OS COMP TEST GROUP START libctest-musl ####"
        body = b"""
========== START entry-static.exe one ==========
src/functional/one.c:28: first error
src/functional/one.c:30: second error
[la-signal] terminate pid=3
FAIL one [timed out]
========== END entry-static.exe one ==========
========== START entry-dynamic.exe one ==========
[la-signal] wait4 parent=2
FAIL one [timed out]
========== END entry-dynamic.exe one ==========
"""
        raw = log().replace(marker, marker + body)
        plain = self.parse(raw)
        details = self.parse(raw, explain_timeouts=True)
        self.assertFalse(nx.compare(plain, details))
        self.assertNotIn("timeouts", plain["libctest-musl"])
        self.assertEqual(details["libctest-musl"]["timeouts"], [
            {"entry": "static", "case": "one", "diagnostics": 2,
             "first": "src/functional/one.c:28: first error"},
            {"entry": "dynamic", "case": "one", "diagnostics": 0, "first": None},
        ])
        self.assertEqual(details["libctest-glibc"]["timeouts"], [])
        self.assertNotIn("timeouts", details["basic-musl"])

    def test_mismatched_or_unframed_timeouts_are_not_attributed(self):
        body = b"""FAIL one [timed out]
========== START entry-static.exe one ==========
FAIL some_other [timed out]
========== END entry-static.exe one ==========
========== START entry-dynamic.exe two ==========
FAIL two [timed out]
========== END entry-static.exe two ==========
========== START entry-static.exe three ==========
FAIL three [timed out]
"""
        self.assertEqual(nx.timeout_details(body), [])
