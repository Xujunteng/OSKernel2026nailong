#!/usr/bin/env python3
"""Verify the ch5 read-only disk probe against Ubuntu's image bytes."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.firstcase import decode_export, decode_hex_export, disk_command
from scripts.smoke import run_boot

SECTOR_LBA = 2
SECTOR_SIZE = 512
SECTOR_OFFSET = SECTOR_LBA * SECTOR_SIZE
PROFILE = 'ch5-forkexec'
ARTIFACTS = ('serial.log', 'host-sector.bin', 'kernel-sector.bin', 'kernel-basic_testcode.sh')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=Path('build/disk-readonly'))
    parser.add_argument('--timeout', type=float, default=15)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    result = {'pass': False, 'image': str(args.image), 'sector_lba': SECTOR_LBA,
              'sector_offset': SECTOR_OFFSET, 'boot_profile': PROFILE,
              'expected_features': 'disk-readonly', 'firmware': os.environ.get('SBI', 'default')}
    try:
        # Leave only artifacts from the current attempt, even if preflight fails.
        for name in ARTIFACTS:
            (out / name).unlink(missing_ok=True)
        image = args.image.expanduser().resolve(strict=True)
        result['image'] = str(image)
        before = image.stat()
        with image.open('rb') as source:
            source.seek(SECTOR_OFFSET)
            reference = source.read(SECTOR_SIZE)
        if len(reference) != SECTOR_SIZE:
            raise ValueError('image does not contain all 512 bytes of LBA 2')
        (out / 'host-sector.bin').write_bytes(reference)

        kernel = Path(os.environ.get('KERNEL') or ROOT / 'kernel-rv').resolve(strict=True)
        result['kernel'] = str(kernel)
        with kernel.open('rb') as stream:
            result['kernel_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
        command = disk_command(image)
        result['command'] = command
        boot = run_boot(command, args.timeout, out / 'serial.log', arch='riscv64', profile=PROFILE)
        result.update(qemu_returncode=boot.returncode, timed_out=boot.timed_out)
        sys.stdout.write(boot.output.decode(errors='replace'))
        if not boot.passed:
            raise ValueError(boot.reason)

        sector = decode_hex_export(boot.output, 'sector', SECTOR_SIZE)
        (out / 'kernel-sector.bin').write_bytes(sector)
        result.update(sector_length=len(sector), sector_equal=sector == reference,
                      sector_sha256=hashlib.sha256(sector).hexdigest())
        if not result['sector_equal']:
            raise ValueError('kernel LBA 2 differs from Ubuntu image bytes')

        sample = decode_export(boot.output)
        (out / 'kernel-basic_testcode.sh').write_bytes(sample)
        result.update(file_length=len(sample), file_sha256=hashlib.sha256(sample).hexdigest())
        lines = boot.output.splitlines()
        for marker in (b'[disk] out-of-range read rejected: OutOfRange',
                       b'[disk] missing path rejected: NotFound', b'[disk] sample export complete'):
            if lines.count(marker) != 1:
                raise ValueError(f'missing/duplicate disk record: {marker.decode()}')
        result.update(out_of_range_error='OutOfRange', missing_path_error='NotFound')

        after = image.stat()
        result['image_stat_unchanged'] = all(
            getattr(before, key) == getattr(after, key)
            for key in ('st_dev', 'st_ino', 'st_size', 'st_mtime_ns'))
        if not result['image_stat_unchanged']:
            raise ValueError('read-only image changed during the test')
        result['pass'] = True
        print('PASS: LBA 2 matches all 512 bytes; file matches length and SHA-256; '
              'NotFound and OutOfRange verified')
        return 0
    except (OSError, ValueError) as error:
        result['error'] = str(error)
        print(f'FAIL: {error}', file=sys.stderr)
        return 1
    finally:
        (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    raise SystemExit(main())
