# SPDX-License-Identifier: GPL-3.0-only
import importlib.util
from pathlib import Path
import unittest


spec = importlib.util.spec_from_file_location(
    "check_la_cyclictest", Path(__file__).resolve().parents[1] / "scripts/check-la-cyclictest.py"
)
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)
RUN = "a" * 32
HACKBENCH = 18
FIRST_WORKER = 100


def trace(event, run=RUN):
    return f"[la-process-trace {run}] {event}"


def serial(forks=400, reaps=400, reap_parent=HACKBENCH, extra_reaps=(), other_run=None):
    lines = ["[c-suite] launch pid=2 parent=1 path=/musl/busybox", trace("begin root=2"),
             "#### OS COMP TEST GROUP START cyclictest-musl ####"]

    def samples(name, threads):
        lines.append(f"====== cyclictest {name} begin ======")
        lines.extend(f"T: {i} ({i + 42}) P:99 I:1000 C: 50" for i in range(threads))
        lines.append(f"====== cyclictest {name} end: success ======")

    for name, threads in check.CASES[:2]:
        samples(name, threads)
    lines.extend(["====== start hackbench ======", trace(f"fork parent=2 child={HACKBENCH}"),
                  trace(f'exec pid={HACKBENCH} parent=2 path="./hackbench"'),
                  "Running in process mode with 10 groups using 40 file descriptors each (== 400 tasks)"])
    lines.extend(trace(f"fork parent={HACKBENCH} child={FIRST_WORKER + i}") for i in range(forks))
    for name, threads in check.CASES[2:]:
        samples(name, threads)
    lines.extend(["signaling 400 worker threads to terminate", "====== kill hackbench: success ======",
                  "#### OS COMP TEST GROUP END cyclictest-musl ####"])
    lines.extend(trace(f"wait4 parent={reap_parent} child={FIRST_WORKER + i}",
                       other_run if i == 0 and other_run else RUN) for i in range(reaps))
    lines.extend(trace(record) for record in extra_reaps)
    lines.extend(["Time: 42.0", trace(f"exit pid={HACKBENCH} status=0x0"), trace("end root=2")])
    return "\n".join(lines) + "\n"


class HackbenchEvidence(unittest.TestCase):
    def test_links_original_exec_forks_reaps_and_exit(self):
        result = check.check_serial(serial(), "musl")
        self.assertEqual(result["hackbench_pid"], HACKBENCH)
        self.assertEqual(result["hackbench_created"], 400)
        self.assertEqual(result["hackbench_reaped"], 400)
        self.assertEqual(result["cyclictest_sample_coverage"]["STRESS_P8"], 8)

    def test_unrelated_parent_reaps_all_its_workers(self):
        other = 60
        unrelated = [f"wait4 parent={other} child={1000 + i}" for i in range(400)]
        mixed = serial(reaps=399, extra_reaps=unrelated)
        exec_line = trace(f'exec pid={HACKBENCH} parent=2 path="./hackbench"')
        other_forks = [trace(f"fork parent=2 child={other}")]
        other_forks.extend(trace(f"fork parent={other} child={1000 + i}") for i in range(400))
        mixed = mixed.replace(exec_line, "\n".join([*other_forks, exec_line]))
        with self.assertRaisesRegex(ValueError, "created 400 and reaped 399"):
            check.check_serial(mixed, "musl")

    def test_rejects_duplicate_worker_pid(self):
        with self.assertRaisesRegex(ValueError, "repeated PID"):
            check.check_serial(serial(reaps=399, extra_reaps=[
                f"wait4 parent={HACKBENCH} child={FIRST_WORKER}"
            ]), "musl")

    def test_rejects_wait4_by_wrong_parent(self):
        with self.assertRaisesRegex(ValueError, "created 400 and reaped 0"):
            check.check_serial(serial(reap_parent=60), "musl")

    def test_rejects_mixed_run_even_when_pids_match(self):
        with self.assertRaisesRegex(ValueError, "mixed process trace runs"):
            check.check_serial(serial(other_run="b" * 32), "musl")

    def test_rejects_reap_outside_hackbench_interval(self):
        last = trace(f"wait4 parent={HACKBENCH} child={FIRST_WORKER + 399}")
        mixed = serial().replace(last + "\n", "").replace("Time: 42.0", "Time: 42.0\n" + last)
        with self.assertRaisesRegex(ValueError, "outside its Hackbench run"):
            check.check_serial(mixed, "musl")

    def test_reports_partial_sampling_separately_from_completed_hackbench(self):
        partial = serial().replace("T: 7 (49) P:99 I:1000 C: 50", "T: 7 (49) P:99 I:1000 C: 0")
        result = check.check_serial(partial, "musl")
        self.assertEqual(result["hackbench_reaped"], 400)
        self.assertEqual(result["cyclictest_sample_coverage"]["STRESS_P8"], 7)
