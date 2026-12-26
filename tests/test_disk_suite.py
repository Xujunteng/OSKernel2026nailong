"""Verify manifest data and strict run boundaries without claiming guest results."""
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from run_disk_suite import (build, capture, installed_busybox_argv, manifest, observe,
                            original_script_probe, remaining_cases, stand_alone)


class DiskSuiteTests(unittest.TestCase):
    def test_system_shell_runs_the_disk_script_and_preserves_its_status(self):
        setup = (ROOT / "os/src/disk/suite/run-test-group.sh").read_text()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / "basic_testcode.sh"
            (root / "basic").mkdir()
            (root / "basic/run-all.sh").write_text("exit 42\n")
            script.write_text('printf "%s\\n" "$0"\nexit 7\n')
            result = subprocess.run(
                ["/bin/sh", "-c", setup, "/bin/sh", "sh", str(script), "basic"],
                cwd=root, capture_output=True, text=True, timeout=5,
            )
            self.assertEqual(result.returncode, 7, result.stderr)
            self.assertEqual(result.stdout.splitlines(), [str(script)])

    def test_basic_only_interprets_the_list_for_an_exact_historical_wrapper(self):
        setup = (ROOT / "os/src/disk/suite/run-test-group.sh").read_text()
        for libc in ("musl", "glibc"):
            with self.subTest(libc=libc), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                script = root / "basic_testcode.sh"
                label = f"basic-{libc}"
                start = f"#### OS COMP TEST GROUP START {label} ####"
                end = f"#### OS COMP TEST GROUP END {label} ####"
                original = (f'./busybox echo "{start}"\ncd ./basic\n./run-all.sh\n'
                            f'cd ..\n./busybox echo "{end}"\n')
                busybox = root / "busybox"
                busybox.write_text('#!/bin/sh\nexec "$@"\n')
                busybox.chmod(0o755)
                listing = root / "basic/run-all.sh"
                listing.parent.mkdir()
                # 将来宾绝对入口映射到临时目录。保留盘内脚本和运行器的返回值判断。
                local = setup.replace(f"/{libc}/basic_testcode.sh", str(script))
                args = ["/bin/sh", "-c", local, "/bin/sh", "sh", str(script), label]

                def check(outer, mode, inner_rc, expected_rc, lines):
                    script.write_text(outer)
                    listing.write_text(f"#!/bin/sh\necho inner\nexit {inner_rc}\n")
                    listing.chmod(mode)
                    result = subprocess.run(args, cwd=root, capture_output=True, text=True, timeout=5)
                    self.assertEqual(result.returncode, expected_rc, result.stderr)
                    self.assertEqual(result.stdout.splitlines(), lines)

                check(original, 0o644, 42, 42, [start, "inner", end])
                check(original, 0o644, 0, 0, [start, "inner", end])
                # 原外层最后一条 echo 成功。清单可执行时应保留该脚本自己的语义。
                check(original, 0o755, 42, 0, [start, "inner", end])
                for mode in (0o644, 0o755):
                    check("echo outer\nexit 7\n", mode, 0, 7, ["outer"])
                check("echo preflight\nexit 7\n" + original, 0o644, 0, 7, ["preflight"])
                check(original + "echo cleanup\nexit 9\n", 0o644, 0, 9, [start, end, "cleanup"])

    def test_busybox_stat_printf_uses_real_values_and_propagates_errors(self):
        setup = (ROOT / "os/src/disk/suite/run-test-group.sh").read_text()
        wrapper = setup.split("<<'STAT_APPLET' || exit 1\n", 1)[1].split("\nSTAT_APPLET\n", 1)[0]
        # 并发编译会改变文件系统空闲块数。保存这一次 stat 的参数和原始读数，
        # 避免拿另一次采样的 %f 作比较。文件查询仍直接转给宿主 stat。
        wrapper = wrapper.replace("bb=/bin/busybox", "bb=./host-stat")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            command = root / "host-stat"
            command.write_text(r"""#!/bin/sh
[ "$2" = -f ] || exec "$@"
printf '%s\n' "$@" >stat.args
"$@" >stat.out || exit $?
cat stat.out
""")
            command.chmod(0o755)
            (root / "with spaces").write_bytes(b"123")
            (root / "-file").write_bytes(b"abcde")

            def run(*args):
                return subprocess.run(["sh", "-c", wrapper, "stat", *args],
                                      cwd=root, capture_output=True, timeout=4)

            actual = run("-f", ".", "--printf=%b:%f:%s")
            self.assertEqual(actual.returncode, 0, actual.stderr)
            self.assertEqual((root / "stat.args").read_text().splitlines(),
                             ["stat", "-f", "-c", "%b:%f:%s_", "--", "."])
            self.assertRegex(actual.stdout, rb"^\d+:\d+:\d+\Z")
            self.assertEqual(actual.stdout + b"_\n", (root / "stat.out").read_bytes())
            self.assertEqual(run("--printf", r"%s\n\n", "--", "with spaces", "-file").stdout,
                             b"3\n\n5\n\n")
            self.assertEqual(run("-c", "%s", "with spaces").stdout, b"3\n")
            failed = run("--printf=%s", "missing", "with spaces")
            self.assertNotEqual(failed.returncode, 0)
            self.assertEqual(failed.stdout, b"3")

    def test_lp64d_loader_is_an_opt_in_rv_build_feature(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with patch("run_disk_suite.ROOT", root), patch("run_disk_suite.subprocess.run") as make:
                build("rv", [], root / "rv")
                self.assertIn("FEATURES=disk-suite,rv-entropy", make.call_args.args[0])
                build("rv", [], root / "rv-lp64d", rv_musl_lp64d=True)
                self.assertIn("FEATURES=disk-suite,rv-entropy,rv-musl-lp64d",
                              make.call_args.args[0])
                build("la", [], root / "la", la_entropy=True, rv_musl_lp64d=True)
                self.assertIn("FEATURES=la-suite,la-entropy", make.call_args.args[0])

    def test_rv_glibc_cases_build_the_shared_compiler_runtime(self):
        case = {"path": "/glibc/entry", "cwd": "/glibc", "bytes": 16,
                "sha256": "12" * 32, "argv": ["./entry"]}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with patch("run_disk_suite.ROOT", root), patch("run_disk_suite.subprocess.run") as make:
                build("rv", [("libctest-glibc", case)], root / "rv")
                self.assertIn("FEATURES=disk-suite,rv-entropy,rv-glibc-runtime", make.call_args.args[0])

    def test_manifest_escapes_argument_and_rejects_unsafe_path(self):
        case = {"path": "/musl/basic/write", "cwd": "/musl/basic", "bytes": 16,
                "sha256": "12" * 32, "argv": ['quote"', r"back\slash"]}
        source = manifest([("basic-musl", case)])
        self.assertIn(r'args: &["quote\"", "back\\slash"]', source)
        self.assertIn("workspace: None", source)
        case["shared_workspace"] = True
        case["cwd"] = "/"
        case["rv_user_timeout_ms"] = 900_000
        self.assertIn('workspace: Some("basic-musl")', manifest([("basic-musl", case)]))
        self.assertIn("user_timeout_ms: 900000", manifest([("basic-musl", case)]))
        case["rv_user_timeout_ms"] = 0
        with self.assertRaisesRegex(ValueError, "invalid RV user timeout"):
            manifest([("basic-musl", case)])
        del case["rv_user_timeout_ms"]
        case["user_timeout_ms"] = 50_000
        self.assertIn("user_timeout_ms: 50000", manifest([("basic-musl", case)]))
        case["path"] = "/musl/../write"
        with self.assertRaises(ValueError):
            manifest([("basic-musl", case)])

    def test_report_distinguishes_rejection_nonzero_exit_and_missing_end(self):
        start = b"#### OS COMP TEST GROUP START basic-musl ####"
        fixtures = [("basic-musl", {"path": f"/musl/basic/{name}"})
                    for name in ["first", "second", "third"]]
        transcript = [
            start, b"[c-suite] begin 1 /musl/basic/first", b"[c-suite] end 1 load invalid ELF",
            b"[c-suite] begin 2 /musl/basic/second", b"[c-suite] verified 2",
            b"touch: test.txt: Function not implemented", b"[c-suite] first enosys 56",
            b"[c-suite] enosys 88", b"[c-suite] enosys list truncated", b"[c-suite] end 2 exit 1",
            b"[c-suite] begin 3 /musl/basic/third", b"[c-suite] verified 3",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            groups, completed = observe(fixtures, list(enumerate(transcript)), output, True, 15)
            self.assertFalse(completed)
            self.assertEqual(groups, {})
            first, second, third = [case for _, case in fixtures]
            self.assertEqual(first["status"], "load_error")
            self.assertFalse(first["elf_verified"])
            self.assertIsNone(first["exit_code"])
            self.assertEqual(second["status"], "exit_failure")
            self.assertIsNone(second["required_interface"])
            self.assertEqual(second["first_failure"], "touch: test.txt: Function not implemented")
            self.assertEqual([entry["id"] for entry in second["missing_syscalls"]], [56, 88])
            self.assertEqual(second["missing_syscalls"][0]["interface"], "openat")
            self.assertTrue(second["missing_syscalls_truncated"])
            self.assertEqual(third["status"], "host_timeout")
            self.assertTrue(third["timed_out"])
            self.assertTrue(third["elf_verified"])
            self.assertEqual(Path(second["raw_output"]).parent, output)

    def test_preserves_closed_group_when_later_case_times_out(self):
        fixtures = [(f"basic-{libc}", {"path": f"/{libc}/basic/write"})
                    for libc in ("musl", "glibc")]
        transcript = [b"#### OS COMP TEST GROUP START basic-musl ####",
                      b"[c-suite] begin 1 /musl/basic/write", b"[c-suite] verified 1",
                      b"[c-suite] end 1 exit 0", b"#### OS COMP TEST GROUP END basic-musl ####",
                      b"#### OS COMP TEST GROUP START basic-glibc ####",
                      b"[c-suite] begin 2 /glibc/basic/write"]
        with tempfile.TemporaryDirectory() as tmp:
            groups, completed = observe(fixtures, list(enumerate(transcript)), Path(tmp), True, 10)
        self.assertFalse(completed)
        self.assertEqual(list(groups), ["basic-musl"])
        self.assertEqual(fixtures[-1][1]["status"], "host_timeout")

    def test_case_watchdog_is_independent_of_boot_deadline(self):
        command = [sys.executable, "-u", "-c",
                   "import time; print('[c-suite] begin 1 /musl/basic/write'); time.sleep(10)"]
        with tempfile.TemporaryDirectory() as tmp:
            records, code, reason, _ = capture(command, os.environ, Path(tmp) / "serial", 5, 0.2)
        self.assertLess(code, 0)
        self.assertEqual(reason, "case")
        self.assertEqual(records[0][1], b"[c-suite] begin 1 /musl/basic/write")

    def test_resume_skips_only_groups_with_lost_workspace(self):
        started = {"status": "host_timeout", "shared_workspace": True}
        lost = {"status": "not_run", "shared_workspace": True}
        isolated = {"status": "not_run"}
        ready = {"status": "not_run", "shared_workspace": True}
        pending = remaining_cases([("busybox-musl", [started, lost, isolated]),
                                   ("lua-musl", [ready])])
        self.assertEqual(pending, [("busybox-musl", [isolated]), ("lua-musl", [ready])])
        self.assertEqual(lost["status"], "blocked")

    def test_only_explicit_literal_echo_redirections_use_busybox_shell(self):
        case = {"kind": "elf", "background": False, "shell_command": './busybox echo "hello world" > test.txt'}
        self.assertFalse(stand_alone("busybox", case, True))
        self.assertTrue(stand_alone("busybox", case, True, True))
        self.assertEqual(case["argv"], ["sh", "-c", "echo 'hello world' > test.txt"])
        case["shell_command"] = './busybox echo "$(date)" > test.txt'
        self.assertFalse(stand_alone("busybox", case, True, True))

    def test_group_launcher_leaves_helper_creation_to_the_original_script(self):
        setup = (ROOT / "os/src/disk/suite/run-test-group.sh").read_text()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dest = root / "tmp"
            dest.mkdir()
            # Exercise the /bin/sh path without touching host installation paths.
            setup = setup.replace("/tmp/", f"{dest}/").replace("/code/", f"{root}/code/")
            tool = root / "lmbench_all"
            tool.write_text("#!/bin/sh\nexit 1\n")
            tool.chmod(0o755)
            wrapper = b'/code/lmbench_src/bin/build/lmbench_all hello "$@"\n'
            (root / "hello").write_bytes(wrapper)
            script = root / "lmbench_testcode.sh"
            script.write_text(
                'if [ -e tmp/hello ]; then exit 39; fi\n'
                'cp hello tmp || exit 1\n'
                'exit 23\n'
            )

            def launch():
                return subprocess.run(
                    ["/bin/sh", "-c", setup, "/bin/sh", "sh", str(script), "lmbench-musl"],
                    cwd=root, capture_output=True, timeout=5,
                )

            result = launch()
            self.assertEqual(result.returncode, 23, result.stderr)
            self.assertEqual((dest / "hello").read_bytes(), wrapper)
            (dest / "hello").write_bytes(b"existing")
            self.assertEqual(launch().returncode, 39)
            self.assertEqual((dest / "hello").read_bytes(), b"existing")
            self.assertEqual((root / "hello").read_bytes(), wrapper)
            self.assertFalse((root / "code").exists())

    def test_lmbench_runs_the_disk_script_after_guest_applet_setup(self):
        script = {"path": "/musl/lmbench_testcode.sh", "sha256": "ab" * 32, "bytes": 100}
        shell = {"path": "/musl/busybox", "cwd": "/musl", "kind": "elf",
                 "sha256": "ac" * 32, "bytes": 200}
        group = {"group": "lmbench", "libc": "musl", "scripts": [script],
                 "cases": [{"owner": "C/B"}]}
        probe = original_script_probe(group, shell)
        self.assertEqual(probe["original_script"], script)
        self.assertEqual(probe["cwd"], "/musl")
        self.assertEqual(probe["argv"], ["sh", script["path"]])
        launch = installed_busybox_argv(probe, prepare_tmp=True)
        self.assertEqual(launch[:2], ["sh", "-c"])
        self.assertEqual(launch[3:], [shell["path"], "sh", script["path"]])
        self.assertIn("mkdir -p /tmp", launch[2])
        self.assertEqual(launch, installed_busybox_argv(dict(probe, name="other"), prepare_tmp=True))
        probe["launch_argv"] = launch
        encoded = manifest([("probe-lmbench-musl", probe)])
        self.assertIn(script["path"], encoded)
        for path in ("lmbench_all", "/tmp/hello", "/code/lmbench_src"):
            self.assertNotIn(path, encoded)
        for index in [2, 5]:
            bad = launch.copy()
            bad[index] += "\nexit 0"
            with self.assertRaisesRegex(ValueError, "control character"):
                manifest([("probe-lmbench-musl", dict(probe, launch_argv=bad))])
        shell["cwd"] = "/glibc"
        with self.assertRaisesRegex(ValueError, "script path or shell cwd"):
            original_script_probe(group, shell)

    def test_la_musl_libctest_launches_original_script_with_disk_ash(self):
        script = {"path": "/musl/libctest_testcode.sh"}
        shell = {"path": "/musl/busybox", "cwd": "/musl", "kind": "elf",
                 "sha256": "ac" * 32, "bytes": 200}
        group = {"arch": "la", "libc": "musl", "group": "libctest",
                 "scripts": [script], "cases": [{"owner": "B"}]}
        probe = original_script_probe(group, shell)
        self.assertEqual(installed_busybox_argv(probe)[3:],
                         [shell["path"], "ash", script["path"]])
        group["arch"] = "rv"
        self.assertEqual(original_script_probe(group, shell)["argv"], ["sh", script["path"]])

    def test_lua_interpreter_link_preserves_the_original_script_and_libc(self):
        for libc in ("musl", "glibc"):
            shell = {"path": f"/{libc}/busybox", "argv": ["sh", f"/{libc}/lua_testcode.sh"]}
            for all_applets in (False, True):
                with self.subTest(libc=libc, install_applets=all_applets):
                    argv = installed_busybox_argv(shell, install_applets=all_applets, link_interpreter=True)
                    self.assertEqual(argv[:2], ["sh", "-c"])
                    self.assertEqual(argv[3:], [shell["path"], *shell["argv"]])
                    self.assertIn('"$0" ln -s "$0" /bin/busybox', argv[2])
                    self.assertEqual("--install -s" in argv[2], all_applets)
                    self.assertTrue(argv[2].endswith('exec "$0" "$@"'))

    def test_exit_requires_verified_identity(self):
        transcript = [b"#### OS COMP TEST GROUP START basic-musl ####",
                      b"[c-suite] begin 1 /musl/basic/write",
                      b"[c-suite] end 1 exit 0"]
        fixtures = [("basic-musl", {"path": "/musl/basic/write"})]
        with self.assertRaisesRegex(ValueError, "unverified"):
            observe(fixtures, list(enumerate(transcript)), Path("."), False, 3)

    def test_transport_error_is_recorded_before_filesystem_wrapper(self):
        case = {"path": "/musl/basic/write", "owner": "B"}
        reason = b"[la-disk] request timeout sector=20 completed=1"
        transcript = [b"#### OS COMP TEST GROUP START basic-musl ####",
                      b"[c-suite] begin 1 /musl/basic/write", reason,
                      b"[c-suite] disk error Io", b"[c-suite] end 1 load disk read"]
        with tempfile.TemporaryDirectory() as tmp:
            observe([("basic-musl", case)], list(enumerate(transcript)), Path(tmp), False, 5)
        self.assertEqual(case["first_failure"], reason.decode())
        self.assertEqual(case["required_interface"], "VirtIO block completion")
