#!/usr/bin/env python3
"""Verify the fixed historical fixture, then run its real disk-loaded RV write ELF."""
import argparse
import hashlib
import json
import os
import subprocess
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import run_boot

IMAGE_SHA256 = '95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8'
SAMPLE_SHA256 = '640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7'


def decode_export(log):
    """Adapted from C's disk_smoke.py at 881fa4f; GPL-3.0-only."""
    lines = log.splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith(b'[disk] file begin')]
    ends = [i for i, line in enumerate(lines) if line == b'[disk] file end']
    if len(starts) != 1 or len(ends) != 1 or starts[0] >= ends[0]:
        raise ValueError('missing/duplicate file export boundaries')
    start, end = starts[0], ends[0]
    if lines[start] != b'[disk] file begin len=154':
        raise ValueError('unexpected sample length')
    data = bytearray()
    for line in lines[start + 1:end]:
        match = re.fullmatch(rb'\[disk\] file hex offset=([0-9a-f]{8}) ([0-9a-f]+)', line)
        if match is None or int(match[1], 16) != len(data):
            raise ValueError('malformed/noncontiguous sample export')
        chunk = bytes.fromhex(match[2].decode())
        if not 1 <= len(chunk) <= 32:
            raise ValueError('invalid sample chunk length')
        data.extend(chunk)
    if len(data) != 154 or hashlib.sha256(data).hexdigest() != SAMPLE_SHA256:
        raise ValueError('sample bytes do not match the reference SHA-256')
    return bytes(data)


def validate_firstcase(log):
    """Validate the lifecycle and return the exported script, guest ELF size and digest."""
    if any(marker in log for marker in (
        b'[firstcase] ELF rejected:', b'[firstcase] disk read rejected:',
        b'[disk] initialization failed:', b'[disk] sample read failed:'
    )):
        raise ValueError('kernel rejected the disk or ELF; inspect serial.log')
    sample = decode_export(log)
    lines = log.splitlines()

    def unique(pattern):
        matches = [(i, re.fullmatch(pattern, line)) for i, line in enumerate(lines)]
        matches = [(i, match) for i, match in matches if match is not None]
        if len(matches) != 1:
            raise ValueError('missing/duplicate first-case record: ' + pattern.decode())
        return matches[0]

    unique(rb'\[boot\] arch=riscv64')
    baseline, _ = unique(rb'\[boot\] baseline=rcore-ch5@[0-9a-f]{40}')
    ready, _ = unique(rb'\[boot\] ready')
    exported, _ = unique(rb'\[disk\] sample export complete')
    unique(rb'\[disk\] missing path rejected: NotFound')
    program = json.loads((ROOT / 'tools/firstcase-fixture.json').read_text())['program']
    if sum(line.startswith(b'[firstcase] loaded ') for line in lines) != 1:
        raise ValueError('expected a single disk ELF load record')
    loaded, loaded_match = unique(
        rb'\[firstcase\] loaded path=' + re.escape(program['path'].encode()) +
        rb' bytes=([0-9]+) sha256=([0-9a-f]{64})')
    elf_bytes = int(loaded_match[1])
    elf_sha256 = loaded_match[2].decode('ascii')
    if elf_bytes != program['bytes'] or elf_sha256 != program['sha256']:
        raise ValueError(f'guest ELF differs from fixture: bytes={elf_bytes} sha256={elf_sha256}')
    entry, entry_match = unique(rb'\[firstcase\] entry=0x([0-9a-f]+) sp=0x([0-9a-f]+) argc=1 argv0=/musl/basic/write')
    if int(entry_match[1], 16) == 0 or int(entry_match[2], 16) % 16:
        raise ValueError('invalid entry or stack alignment')
    group_start, _ = unique(rb'#### OS COMP TEST GROUP START basic-musl ####')
    test_start, _ = unique(rb'========== START test_write ==========')
    hello, _ = unique(rb'Hello operating system contest\.')
    test_end, _ = unique(rb'========== END test_write ==========')
    exit_ok, _ = unique(rb'\[firstcase\] user exited code=0')
    group_end, _ = unique(rb'#### OS COMP TEST GROUP END basic-musl ####')
    init_exit, _ = unique(rb'\[ch5\] init exited code=0')
    if sum(line.startswith(b'[ch5] init exited code=') for line in lines) != 1:
        raise ValueError('conflicting init exit records')
    if sum(line.startswith(b'[firstcase] user exited code=') for line in lines) != 1:
        raise ValueError('conflicting first-case exit records')
    positions = [baseline, ready, exported, loaded, entry, group_start, test_start,
                 hello, test_end, exit_ok, group_end, init_exit]
    if positions != sorted(positions) or len(set(positions)) != len(positions):
        raise ValueError('first-case lifecycle is out of order')
    return sample, elf_bytes, elf_sha256


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', type=Path, required=True)
    parser.add_argument('--output', type=Path, default=Path('build/firstcase'))
    parser.add_argument('--timeout', type=float, default=30)
    args = parser.parse_args(argv)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    serial_log = out / 'serial.log'
    exported_script = out / 'kernel-basic_testcode.sh'
    report = out / 'result.json'
    result = {'pass': False, 'fixture': 'pre-20250615', 'official_score': False}
    try:
        # Even a pre-boot failure must leave only evidence from the current run.
        for artifact in (report, serial_log, exported_script):
            artifact.unlink(missing_ok=True)
        image = args.image.expanduser().resolve(strict=True)
        before = image.stat()
        with image.open('rb') as stream:
            sha = hashlib.file_digest(stream, 'sha256').hexdigest()
        result.update(image=str(image), image_sha256=sha)
        if sha != IMAGE_SHA256:
            raise ValueError('image SHA-256 differs from the agreed pre-20250615 fixture')
        command = ['sh', 'scripts/qemu.sh', '-global', 'virtio-mmio.force-legacy=true',
                   '-drive', f'file={str(image).replace(",", ",,")},format=raw,if=none,id=firstcase,readonly=on',
                   '-device', 'virtio-blk-device,drive=firstcase,bus=virtio-mmio-bus.0']
        result['command'] = command
        kernel = Path(os.environ.get('KERNEL', ROOT / 'kernel-rv')).resolve(strict=True)
        with kernel.open('rb') as stream:
            result['kernel_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
        result['source_revision'] = subprocess.check_output(
            ['git', 'rev-parse', 'HEAD'], cwd=ROOT, text=True).strip()
        result['source_dirty'] = bool(subprocess.check_output(
            ['git', 'status', '--porcelain'], cwd=ROOT, text=True).strip())
        result['firmware'] = os.environ.get('SBI', 'default')
        boot = run_boot(command, args.timeout, serial_log)
        result.update(qemu_returncode=boot.returncode, timed_out=boot.timed_out)
        sys.stdout.write(boot.output.decode(errors='replace'))
        if not boot.passed:
            raise ValueError(boot.reason)
        sample, elf_bytes, elf_sha256 = validate_firstcase(boot.output)
        result.update(elf_bytes=elf_bytes, elf_sha256=elf_sha256)
        exported_script.write_bytes(sample)
        result.update(sample_bytes=len(sample), sample_sha256=hashlib.sha256(sample).hexdigest())
        after = image.stat()
        if any(getattr(before, key) != getattr(after, key)
               for key in ('st_dev', 'st_ino', 'st_size', 'st_mtime_ns')):
            raise ValueError('read-only image changed during the test')
        result['pass'] = True
        print(f'PASS: verified guest write ELF ({elf_bytes} bytes, SHA-256 {elf_sha256}), '
              'ran it in user mode, and shut down')
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        result['error'] = str(error)
        print(f'FAIL: {error}', file=sys.stderr)
        return 1
    finally:
        report.write_text(json.dumps(result, indent=2) + '\n')


if __name__ == '__main__':
    raise SystemExit(main())
