"""The RV batch must prove both genuine programs and a final shutdown."""
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from scripts.firstcase import validate_two_cases

WRITE = b"aa0a6577d698fe1e3fa361f19d5f4abf0e944cb639e3cda3f4da380352883fb9"
GETPID = b"1ccbca7716ca6f636c2515acded448b565c73897021a11eb55089ce98e928c38"
TRACE = b"\n".join((
    b"[boot] arch=riscv64",
    b"[boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1",
    b"[boot] ready",
    b"[disk] sample export complete",
    b"[firstcase] entry=0x1000 sp=0x9000 argc=1 argv0=/musl/basic/write",
    b"[rv-batch] prepared pid=1 path=/musl/basic/write bytes=57152 sha256=" + WRITE,
    b"[firstcase] entry=0x1000 sp=0x9000 argc=1 argv0=/musl/basic/getpid",
    b"[rv-batch] prepared pid=2 path=/musl/basic/getpid bytes=57024 sha256=" + GETPID,
    b"#### OS COMP TEST GROUP START basic-musl ####",
    b"[rv-batch] running pid=1 path=/musl/basic/write",
    b"========== START test_write ==========",
    b"Hello operating system contest.",
    b"========== END test_write ==========",
    b"[rv-batch] exited pid=1 path=/musl/basic/write code=0",
    b"[rv-batch] running pid=2 path=/musl/basic/getpid",
    b"========== START test_getpid ==========",
    b"getpid success.",
    b"pid = 2",
    b"========== END test_getpid ==========",
    b"[rv-batch] exited pid=2 path=/musl/basic/getpid code=0",
    b"#### OS COMP TEST GROUP END basic-musl ####",
    b"[rv-batch] shutdown after 2 cases",
))


class RvTwoCasesTests(unittest.TestCase):
    @patch("scripts.firstcase.decode_export", return_value=b"sample")
    def test_checks_two_real_lifecycles_in_order(self, _export):
        _, cases = validate_two_cases(TRACE)
        self.assertEqual([(case["pid"], case["exit_code"]) for case in cases], [(1, 0), (2, 0)])

    @patch("scripts.firstcase.decode_export", return_value=b"sample")
    def test_rejects_wrong_sample_pid_exit_order_or_incomplete_shutdown(self, _export):
        for old, new in (
            (GETPID, b"0" * 64),
            (b"pid = 2", b"pid = 1"),
            (b"exited pid=1 path=/musl/basic/write code=0", b"exited pid=1 path=/musl/basic/write code=7"),
            (b"running pid=2 path=/musl/basic/getpid", b"running pid=1 path=/musl/basic/getpid"),
            (b"[rv-batch] shutdown after 2 cases", b""),
        ):
            with self.subTest(record=old), self.assertRaises(ValueError):
                validate_two_cases(TRACE.replace(old, new))
