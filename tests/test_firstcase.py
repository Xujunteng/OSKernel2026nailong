"""First-case acceptance tests. Synthetic logs are not QEMU execution evidence."""
import hashlib
import io
import json
import os
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts import firstcase
from scripts.firstcase import validate_firstcase
from scripts.smoke import BootResult

SAMPLE = (b'./busybox echo "#### OS COMP TEST GROUP START basic-musl ####"\n'
          b'cd ./basic\n./run-all.sh\ncd ..\n'
          b'./busybox echo "#### OS COMP TEST GROUP END basic-musl ####"\n')
EXPORT = b'\n'.join(f'[disk] file hex offset={i:08x} '.encode() + SAMPLE[i:i+32].hex().encode()
                    for i in range(0, len(SAMPLE), 32))
PROGRAM_SHA = 'aa0a6577d698fe1e3fa361f19d5f4abf0e944cb639e3cda3f4da380352883fb9'
LOADED = f'[firstcase] loaded path=/musl/basic/write bytes=57152 sha256={PROGRAM_SHA}\n'.encode()
GOOD = (b'[boot] arch=riscv64\n[boot] baseline=rcore-ch5@' + b'a' * 40 +
        b'\n[boot] ready\n[disk] file begin len=154\n' + EXPORT +
        b'\n[disk] file end\n[disk] missing path rejected: NotFound\n'
        b'[disk] sample export complete\n' + LOADED +
        b'[firstcase] entry=0x1000 sp=0x8ff0 argc=1 argv0=/musl/basic/write\n'
        b'#### OS COMP TEST GROUP START basic-musl ####\n'
        b'========== START test_write ==========\nHello operating system contest.\n'
        b'========== END test_write ==========\n[firstcase] user exited code=0\n'
        b'#### OS COMP TEST GROUP END basic-musl ####\n[ch5] init exited code=0\n')


class FirstcaseTests(unittest.TestCase):
    def test_accepts_only_complete_lifecycle(self):
        self.assertEqual(validate_firstcase(GOOD), (SAMPLE, 57152, PROGRAM_SHA))

    def test_missing_image_after_success_removes_previous_evidence(self):
        def boot_fixture(command, timeout, log_path):
            log_path.write_bytes(GOOD)
            return BootResult(GOOD, 0, False, 0.01, None)

        with TemporaryDirectory() as directory:
            work = Path(directory)
            image = work / 'fixture.img'
            image.write_bytes(b'test disk image')
            kernel = work / 'kernel.elf'
            kernel.write_bytes(b'test kernel')
            source = work / 'export'
            (source / 'tools').mkdir(parents=True)
            fixture = 'tools/firstcase-fixture.json'
            (source / fixture).write_bytes((firstcase.ROOT / fixture).read_bytes())
            out = work / 'results'
            out.mkdir()
            notes = out / 'notes.txt'
            notes.write_text('keep')
            args = ['--image', str(image), '--output', str(out)]
            with (
                patch.object(firstcase, 'IMAGE_SHA256', hashlib.sha256(image.read_bytes()).hexdigest()),
                patch.dict(os.environ, KERNEL=str(kernel)),
                patch.object(firstcase, 'ROOT', source),
                patch.object(firstcase, 'run_boot', side_effect=boot_fixture) as boot,
                redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()),
            ):
                self.assertEqual(firstcase.main(args), 0)
                report = json.loads((out / 'result.json').read_text())
                self.assertTrue(report['pass'])
                self.assertIsNone(report['source_revision'])
                self.assertIsNone(report['source_dirty'])
                self.assertRegex(report['source_sha256'], r'^[0-9a-f]{64}$')
                self.assertEqual((out / 'serial.log').read_bytes(), GOOD)
                self.assertEqual((out / 'kernel-basic_testcode.sh').read_bytes(), SAMPLE)

                image.unlink()
                self.assertEqual(firstcase.main(args), 1)
                report = json.loads((out / 'result.json').read_text())
                self.assertFalse(report['pass'])
                self.assertIn(image.name, report['error'])
                self.assertFalse((out / 'serial.log').exists())
                self.assertFalse((out / 'kernel-basic_testcode.sh').exists())
                self.assertEqual(notes.read_text(), 'keep')
                boot.assert_called_once()

    def test_rejects_incorrect_or_ambiguous_loaded_elf(self):
        records = {
            'missing record': b'',
            'missing digest': LOADED.split(b' sha256=')[0] + b'\n',
            'wrong length': LOADED.replace(b'57152', b'4096'),
            'wrong digest': LOADED.replace(PROGRAM_SHA.encode(), b'0' * 64),
            'malformed digest': LOADED.replace(PROGRAM_SHA.encode(), b'not-a-hash'),
            'duplicate record': LOADED * 2,
        }
        for case, replacement in records.items():
            with self.subTest(case=case), self.assertRaises(ValueError):
                validate_firstcase(GOOD.replace(LOADED, replacement))

    def test_rejects_corrupt_or_incomplete_sample(self):
        for bad in (GOOD.replace(EXPORT[:80], b''), GOOD.replace(b'offset=00000020', b'offset=00000021'),
                    GOOD.replace(EXPORT[-4:], b'0000'), GOOD.replace(b'len=154', b'len=153')):
            with self.subTest(log=bad), self.assertRaises(ValueError):
                validate_firstcase(bad)

    def test_rejects_missing_user_or_failed_exit(self):
        for bad in (GOOD.replace(b'Hello operating system contest.\n', b''),
                    GOOD.replace(b'user exited code=0', b'user exited code=7'),
                    GOOD.replace(b'init exited code=0', b'init exited code=1'),
                    GOOD.replace(b'arch=riscv64', b'arch=loongarch64')):
            with self.subTest(log=bad), self.assertRaises(ValueError):
                validate_firstcase(bad)

    def test_rejects_duplicate_and_conflicting_records(self):
        for extra in (b'[ch5] init exited code=0\n', b'[firstcase] user exited code=7\n',
                      b'Hello operating system contest.\n'):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                validate_firstcase(GOOD + extra)

    def test_rejects_reordered_lifecycle_and_unaligned_sp(self):
        for bad in (GOOD.replace(b'sp=0x8ff0', b'sp=0x8ff1'),
                    GOOD.replace(b'#### OS COMP TEST GROUP END basic-musl ####\n', b'') +
                    b'#### OS COMP TEST GROUP END basic-musl ####\n'):
            with self.subTest(log=bad), self.assertRaises(ValueError):
                validate_firstcase(bad)
