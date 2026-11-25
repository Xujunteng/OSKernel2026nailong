"""Host tests for disk kernel selection, serial framing and failure report replacement."""
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest

from scripts.firstcase import decode_hex_export

ROOT = Path(__file__).resolve().parents[1]
EXPORT = (b'[disk] sector begin len=4\r\n'
          b'[disk] sector hex offset=00000000 000a\r\n'
          b'[disk] sector hex offset=00000002 fffe\r\n'
          b'[disk] sector end\r\n')


class DiskBuildTests(unittest.TestCase):
    def test_combined_make_publishes_and_boots_separate_kernels(self):
        proc = subprocess.run(
            ['make', '--no-print-directory', '-n', 'build', 'smoke-disk', 'smoke',
             'SD_IMAGE=unused.img'],
            cwd=ROOT, env={'PATH': os.environ['PATH']},
            capture_output=True, text=True, timeout=10)
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        default_target = ROOT / 'target'
        disk_target = default_target / 'disk-readonly'
        disk_kernel = ROOT / 'build/kernels/disk-readonly.elf'
        cargo_elf = Path('riscv64gc-unknown-none-elf/release/os')
        lines = proc.stdout.replace('\\\n', ' ').splitlines()
        builds = [line for line in lines if 'cd os &&' in line and 'cargo build' in line]
        self.assertEqual(len(builds), 2, proc.stdout)
        for build, target in zip(builds, (default_target, disk_target), strict=True):
            self.assertIn(f'realpath -ms -- "{target}"', build)
            self.assertIn('--target-dir "$rv_target_dir"', build)
        self.assertNotIn('--features disk-readonly', builds[0])
        self.assertIn('--features disk-readonly', builds[1])
        self.assertEqual([line for line in lines if line.startswith('cp ')], [
            f'cp "{default_target / cargo_elf}" "kernel-rv"',
            f'cp "{disk_target / cargo_elf}" "{disk_kernel}"',
        ])
        boots = [shlex.split(line) for line in lines if line.startswith('KERNEL=')]
        self.assertEqual(len(boots), 2, proc.stdout)
        for boot, kernel, script in zip(
            boots, (disk_kernel, ROOT / 'kernel-rv'),
            ('scripts/disk_smoke.py', 'scripts/smoke.py'), strict=True,
        ):
            self.assertEqual((ROOT / boot[0].removeprefix('KERNEL=')).resolve(), kernel)
            self.assertEqual(boot[1:3], ['python3', script])


class DiskExportTests(unittest.TestCase):
    def test_binary_bytes_survive_serial_framing(self):
        self.assertEqual(decode_hex_export(EXPORT, 'sector', 4), b'\x00\n\xff\xfe')

    def test_rejects_truncation_duplicate_frames_and_wrong_offsets(self):
        lines = EXPORT.splitlines(keepends=True)
        for log in (EXPORT.replace(lines[1], b''), EXPORT + EXPORT,
                    b''.join((lines[0], lines[2], lines[1], lines[3])),
                    EXPORT.replace(b'offset=00000002', b'offset=00000001'),
                    EXPORT.replace(lines[3], b''), EXPORT.replace(b'fffe', b'fffg'),
                    EXPORT.replace(b'fffe', b'fff'), EXPORT.replace(b'fffe', b'ff')):
            with self.subTest(log=log), self.assertRaises(ValueError):
                decode_hex_export(log, 'sector', 4)

    def test_missing_image_replaces_previous_result_and_artifacts(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            report = out / 'result.json'
            report.write_text('{"pass": true}')
            serial = out / 'serial.log'
            serial.write_bytes(EXPORT)
            image = out / 'missing.img'
            proc = subprocess.run(
                [sys.executable, 'scripts/disk_smoke.py', '--image', str(image), '--output', str(out)],
                cwd=ROOT, capture_output=True, text=True, timeout=10)
            self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
            result = json.loads(report.read_text())
            self.assertIs(result['pass'], False)
            self.assertEqual(result['image'], str(image))
            self.assertIn(str(image), result['error'])
            self.assertFalse(serial.exists())
