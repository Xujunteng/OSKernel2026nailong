"""Acceptance parser regressions. These traces exercise sequencing, not guest execution."""
import unittest

from scripts.la_firstcase import validate


WRITE = {"path": "/musl/basic/write", "bytes": 60224, "sha256": "a" * 64}
GETPID = {"path": "/musl/basic/getpid", "bytes": 60064, "sha256": "b" * 64}
FIXTURE = {"image_bytes": 4096, "program": WRITE}
BOOT = [
    "[boot] arch=loongarch64",
    "[boot] ready",
    "[la-disk] virtio-blk-pci readonly=true sectors=8",
]
EXIT = "[la-firstcase] syscall=exit from_plv=3 code=0"
END = "[la-batch] shutdown after 2 cases"


def program_trace(program, output):
    name = program["path"].split("/")[-1]
    return [
        "[la-firstcase] loaded path={path} bytes={bytes} sha256={sha256}".format(**program),
        "[la-firstcase] user entry=0x11000 sp=0x23ef0",
        "[la-firstcase] syscall=write from_plv=3",
        f"========== START test_{name} ==========",
        *output,
        f"========== END test_{name} ==========",
        EXIT,
    ]


FIRST = program_trace(WRITE, ["Hello operating system contest."])
SECOND = program_trace(GETPID, ["[la-firstcase] syscall=getpid from_plv=3 pid=2",
                                "getpid success.", "pid = 2"])
REAP1 = "[la-batch] reaped pid=1 path=/musl/basic/write code=0"
REAP2 = "[la-batch] reaped pid=2 path=/musl/basic/getpid code=0"
TRACE = BOOT + FIRST + [REAP1] + SECOND + [REAP2, END]


def serial(lines):
    return ("\n".join(lines) + "\n").encode()


class LaTwoCasesTests(unittest.TestCase):
    def test_each_status_is_bound_to_the_process_that_just_ran(self):
        cases = validate(serial(TRACE), FIXTURE, GETPID)
        self.assertEqual([(c["path"], c["pid"], c["exit_code"]) for c in cases],
                         [(WRITE["path"], 1, 0), (GETPID["path"], 2, 0)])

    def test_truncated_overlapping_and_rebooted_runs_fail(self):
        invalid = [
            BOOT + FIRST + [REAP1, END],
            BOOT + FIRST[:-1] + SECOND + [EXIT, REAP1, REAP2, END],
            BOOT + SECOND + [REAP2] + FIRST + [REAP1, END],
            BOOT + FIRST + [REAP1] + BOOT + SECOND + [REAP2, END],
            TRACE + [END],
        ]
        for trace in invalid:
            with self.subTest(trace=trace), self.assertRaises(ValueError):
                validate(serial(trace), FIXTURE, GETPID)

    def test_wrong_or_conflicting_evidence_fails(self):
        for old, new in [
            (EXIT, EXIT.replace("code=0", "code=7")),
            (EXIT, EXIT + "\n" + EXIT),
            (REAP2, REAP2.replace("pid=2", "pid=1")),
            (REAP2, REAP2.replace("code=0", "code=3")),
            ("pid = 2", "pid = 1"),
            ("syscall=getpid from_plv=3", "syscall=getpid from_plv=0"),
            (GETPID["sha256"], WRITE["sha256"]),
        ]:
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                validate(serial(TRACE).replace(old.encode(), new.encode()), FIXTURE, GETPID)

    def test_single_case_keeps_its_own_acceptance(self):
        self.assertEqual(validate(serial(BOOT + FIRST), FIXTURE)[0]["exit_code"], 0)
        with self.assertRaises(ValueError):
            validate(serial(TRACE), FIXTURE)
