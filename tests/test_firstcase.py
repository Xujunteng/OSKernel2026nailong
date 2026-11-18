"""First-case acceptance tests. Synthetic logs are not QEMU execution evidence."""
import unittest
from scripts.firstcase import validate_firstcase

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
