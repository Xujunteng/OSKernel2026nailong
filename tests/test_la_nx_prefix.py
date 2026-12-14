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
    def parse(self, raw):
        def score(_, name, payload):
            return [{"name": name, "pass": 1, "total": 1},
                    {"name": "second", "pass": int(b"ok" in payload) + 1, "all": 2}]

        with patch.object(nx, "score", score):
            return nx.parse(raw, None)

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
