# SPDX-License-Identifier: GPL-3.0-only
"""Negative controls for original-disk performance checks."""
import unittest

from scripts.verify_a_perf import cyclic, lmbench, verify_iozone


def phase(name, threads):
    rows = "\n".join(
        f"T: {i} ( {i + 90}) P:99 I:{1000 + 500*i} C: 223 Min: 1 Act: 4 Avg: 6 Max: 100"
        for i in range(threads)
    )
    return f"====== cyclictest {name} begin ======\n{rows}\n====== cyclictest {name} end: success ======\n"


CYCLIC = (phase("NO_STRESS_P1", 1) + phase("NO_STRESS_P8", 8) +
          "====== start hackbench ======\nRunning in process mode (== 400 tasks)\n" +
          phase("STRESS_P1", 1) + phase("STRESS_P8", 8) +
          "====== kill hackbench: success ======\nsignaling 400 worker threads to terminate\nTime: 6.4\n")


class PerfEvidence(unittest.TestCase):
    def test_partial_work_is_not_a_latency_result(self):
        self.assertEqual(len(cyclic(CYCLIC)), 4)
        prefix, _, suffix = CYCLIC.partition("signaling")
        self.assertEqual(cyclic(prefix, "signaling" + suffix), cyclic(CYCLIC))
        with self.assertRaises(ValueError):
            cyclic(prefix)
        for field, replacement in [
            ("C: 223", "C: 0"), ("T: 7", "T: 6"), ("Max: 100", "Max: 0"),
            ("I:1500", "I:1000"), ("Time: 6.4", "Time: 0"), ("400 worker", "4 worker"),
            ("end: success", "end: timeout"),
        ]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                cyclic(CYCLIC.replace(field, replacement, 1))

    def test_context_numbers_alone_do_not_prove_lmbench_completion(self):
        with self.assertRaises(ValueError):
            lmbench("context switch overhead\n2 77.0\n96 124.0\n")


def io_report(lib):
    path = f"/{lib}/iozone_testcode.sh"
    phase = """Children see throughput for 4 readers = 4000.00 kB/sec
Parent sees throughput for 4 readers = 3500.00 kB/sec
Min throughput per process = 800.00 kB/sec
Max throughput per process = 1200.00 kB/sec
Avg throughput per process = 1000.00 kB/sec
Min xfer = 700.00 kB
"""
    return (f"[contest] running {path}\n#### OS COMP TEST GROUP START iozone-{lib} ####\n"
            + phase * 20 + f"#### OS COMP TEST GROUP END iozone-{lib} ####\n"
            + f"[contest] finished {path}: exit 0\n")


class IoProgress(unittest.TestCase):
    def test_all_children_must_make_progress_in_both_scripts(self):
        log = ("[boot] arch=loongarch64\n" + io_report("musl") + io_report("glibc")
               + "[contest] finished all 2 scripts\n")
        self.assertEqual(verify_iozone(log, "la"), {"musl": 700, "glibc": 700})
        for field, replacement in (
            ("Min xfer = 700.00", "Min xfer = 0.00"),
            ("3500.00 kB/sec", "0.00 kB/sec"),
            ("process = 800.00", "process = 0.00"),
            ("Min xfer = 700.00 kB", ""),
            ("Min xfer = 700.00 kB", "Min xfer = 700.00 kB\nMin xfer = 700.00 kB"),
            ("Children see throughput for 4", "Children see throughput for 3"),
            ("/glibc/iozone_testcode.sh: exit 0", "/glibc/iozone_testcode.sh: timeout"),
            ("[contest] finished all 2 scripts", ""),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify_iozone(log.replace(field, replacement, 1), "la")
