"""Reject false-positive B experiment logs. Fixtures are not QEMU evidence."""
import unittest

from scripts.smoke import ch5_reason

GOOD = b"""[boot] baseline=rcore-ch5@test-fixture
[boot] ready
[b-child] first write
[b-child] second write
[b-child] buffers null_read=-14 null_write=-14 empty_read=0 empty_write=0 readonly_read=-14
[b-user] reaped hello_b pid=2 exit=0
[b-child] exiting with 7
[b-user] reaped exit_b pid=2 exit=7
[b-user] all cases passed
[ch5] init exited code=0
"""


class BUserLogTests(unittest.TestCase):
    def test_accepts_complete_serial_lifecycle(self):
        self.assertIsNone(ch5_reason(GOOD, "b-user"))

    def test_rejects_boot_only(self):
        self.assertIsNotNone(ch5_reason(b"[boot] ready\n", "b-user"))

    def test_rejects_missing_return_or_wrong_status(self):
        for output in (
            GOOD.replace(b"[b-child] second write\n", b""),
            GOOD.replace(b"exit_b pid=2 exit=7", b"exit_b pid=2 exit=0"),
            GOOD.replace(b"hello_b pid=2", b"hello_b pid=1"),
            GOOD.replace(b"init exited code=0", b"init exited code=7"),
        ):
            with self.subTest(output=output):
                self.assertIsNotNone(ch5_reason(output, "b-user"))

    def test_requires_observed_buffer_results(self):
        record = next(line for line in GOOD.splitlines(keepends=True) if line.startswith(b"[b-child] buffers "))
        for wrong in (b"", record.replace(b"null_read=-14", b"null_read=0"),
                      record.replace(b"null_write=-14", b"null_write=1"),
                      record.replace(b"empty_read=0", b"empty_read=-14"),
                      record.replace(b"readonly_read=-14", b"readonly_read=1"), record + record):
            with self.subTest(wrong=wrong):
                self.assertIsNotNone(ch5_reason(GOOD.replace(record, wrong), "b-user"))

    def test_rejects_duplicate_or_out_of_order_records(self):
        for output in (
            GOOD + b"[ch5] init exited code=0\n",
            GOOD + b"[b-user] reaped exit_b pid=3 exit=7\n",
            GOOD.replace(b"first write", b"temporary")
                .replace(b"second write", b"first write")
                .replace(b"temporary", b"second write"),
        ):
            with self.subTest(output=output):
                self.assertIsNotNone(ch5_reason(output, "b-user"))

    def test_rejects_explicit_parent_failure(self):
        self.assertIsNotNone(ch5_reason(GOOD + b"[b-user] FAIL: injected\n", "b-user"))

    def test_b_profile_does_not_weaken_default_profile(self):
        self.assertIsNotNone(ch5_reason(GOOD, "ch5-forkexec"))


if __name__ == "__main__":
    unittest.main()
