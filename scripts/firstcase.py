#!/usr/bin/env python3
"""Verify the historical fixture and run one or two real RV disk programs."""
import argparse
import hashlib
import json
import math
import os
import subprocess
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from scripts.smoke import run_boot
from scripts.source_identity import source_identity

IMAGE_SHA256 = '95973543db6b84a9a5e70f30da466ce292867aff5b689fb14c88dc9406e378b8'
SAMPLE_SHA256 = '640d684a236f2c72c5ff26bbe0a3872a508e98fb28faaa8e462edbc2813619f7'


def decode_hex_export(log, label, expected_size):
    """Adapted from C's disk_smoke.py at 881fa4f; GPL-3.0-only."""
    prefix = b'[disk] ' + label.encode()
    lines = log.splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith(prefix + b' begin')]
    ends = [i for i, line in enumerate(lines) if line == prefix + b' end']
    if len(starts) != 1 or len(ends) != 1 or starts[0] >= ends[0]:
        raise ValueError(f'missing/duplicate {label} export boundaries')
    start, end = starts[0], ends[0]
    if lines[start] != prefix + f' begin len={expected_size}'.encode():
        raise ValueError(f'unexpected {label} length header')
    data = bytearray()
    record = re.compile(re.escape(prefix) + rb' hex offset=([0-9a-f]{8}) ([0-9a-f]{2,64})')
    for line in lines[start + 1:end]:
        match = record.fullmatch(line)
        if match is None or int(match[1], 16) != len(data) or len(match[2]) % 2:
            raise ValueError(f'malformed/noncontiguous {label} export')
        data.extend(bytes.fromhex(match[2].decode()))
    if len(data) != expected_size:
        raise ValueError(f'invalid {label} export length')
    return bytes(data)


def decode_export(log):
    sample = decode_hex_export(log, 'file', 154)
    if hashlib.sha256(sample).hexdigest() != SAMPLE_SHA256:
        raise ValueError('sample bytes do not match the reference SHA-256')
    return sample


def disk_command(image, *, writable=False):
    """Attach a legacy VirtIO MMIO disk, read-only unless used by the write fixture."""
    drive = str(image).replace(',', ',,')
    mode = "readonly=off,cache=writeback" if writable else "readonly=on"
    return ['sh', str(ROOT / 'scripts/qemu.sh'), '-global', 'virtio-mmio.force-legacy=true',
            '-drive', f'file={drive},format=raw,if=none,id=firstcase,{mode}',
            '-device', 'virtio-blk-device,drive=firstcase,bus=virtio-mmio-bus.0']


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


def validate_two_cases(log):
    """Bind both prepared ELFs, runtime output and exit to the same QEMU boot."""
    sample = decode_export(log)
    relevant = (
        b"[boot] arch=", b"[boot] baseline=", b"[boot] ready",
        b"[disk] sample export complete", b"[firstcase] entry=",
        b"[rv-batch] ", b"#### OS COMP TEST GROUP ", b"========== START ",
        b"========== END ", b"Hello operating system contest.",
        b"getpid success.", b"pid = ",
    )
    records = iter(line for line in log.splitlines() if line.startswith(relevant))

    def expect(line):
        actual = next(records, None)
        if actual != line:
            raise ValueError(f"expected {line!r}, got {actual!r}")

    expect(b"[boot] arch=riscv64")
    baseline = next(records, b"")
    if not re.fullmatch(rb"\[boot\] baseline=rcore-ch5@[0-9a-f]{40}", baseline):
        raise ValueError("missing RV ch5 baseline")
    expect(b"[boot] ready")
    expect(b"[disk] sample export complete")
    fixtures = ROOT / "tools"
    programs = (
        json.loads((fixtures / "firstcase-fixture.json").read_text())["program"],
        json.loads((fixtures / "riscv-secondcase-fixture.json").read_text()),
    )
    for pid, program in enumerate(programs, 1):
        path = program["path"].encode()
        entry = re.fullmatch(
            rb"\[firstcase\] entry=0x([0-9a-f]+) sp=0x([0-9a-f]+) argc=1 argv0="
            + re.escape(path),
            next(records, b""),
        )
        if entry is None or not int(entry[1], 16) or not int(entry[2], 16) or int(entry[2], 16) % 16:
            raise ValueError(f"invalid RV entry or stack for {path!r}")
        expect(f"[rv-batch] prepared pid={pid} path={program['path']} "
               f"bytes={program['bytes']} sha256={program['sha256']}".encode())

    expect(b"#### OS COMP TEST GROUP START basic-musl ####")
    cases = []
    for pid, program in enumerate(programs, 1):
        path = program["path"]
        name = Path(path).name
        expect(f"[rv-batch] running pid={pid} path={path}".encode())
        expect(f"========== START test_{name} ==========".encode())
        if name == "write":
            expect(b"Hello operating system contest.")
        else:
            expect(b"getpid success.")
            expect(f"pid = {pid}".encode())
        expect(f"========== END test_{name} ==========".encode())
        expect(f"[rv-batch] exited pid={pid} path={path} code=0".encode())
        cases.append({"pid": pid, "path": path, "exit_code": 0,
                      "elf_bytes": program["bytes"], "sha256": program["sha256"]})
    expect(b"#### OS COMP TEST GROUP END basic-musl ####")
    expect(b"[rv-batch] shutdown after 2 cases")
    if next(records, None) is not None:
        raise ValueError("unexpected RV batch record after completion")
    return sample, cases


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--image', type=Path, required=True)
    parser.add_argument('--output', type=Path)
    parser.add_argument('--timeout', type=float, default=30)
    parser.add_argument('--two-cases', action='store_true', help='run write then getpid')
    args = parser.parse_args(argv)
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error('timeout must be finite and positive')
    out = (args.output or Path('build/rv-two-cases' if args.two_cases else 'build/firstcase')).resolve()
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
        command = disk_command(image)
        result['command'] = command
        kernel = Path(os.environ.get('KERNEL', ROOT / 'kernel-rv')).resolve(strict=True)
        with kernel.open('rb') as stream:
            result['kernel_sha256'] = hashlib.file_digest(stream, 'sha256').hexdigest()
        source = source_identity(ROOT)
        result.update(source_revision=source['commit'], source_dirty=source['dirty'],
                      source_sha256=source['sha256'])
        result['firmware'] = os.environ.get('SBI', 'default')
        boot = run_boot(command, args.timeout, serial_log)
        result.update(qemu_returncode=boot.returncode, timed_out=boot.timed_out)
        sys.stdout.write(boot.output.decode(errors='replace'))
        if not boot.passed:
            raise ValueError(boot.reason)
        if args.two_cases:
            sample, cases = validate_two_cases(boot.output)
            result['cases'] = cases
        else:
            sample, elf_bytes, elf_sha256 = validate_firstcase(boot.output)
            result.update(elf_bytes=elf_bytes, elf_sha256=elf_sha256)
        exported_script.write_bytes(sample)
        result.update(sample_bytes=len(sample), sample_sha256=hashlib.sha256(sample).hexdigest())
        after = image.stat()
        if any(getattr(before, key) != getattr(after, key)
               for key in ('st_dev', 'st_ino', 'st_size', 'st_mtime_ns')):
            raise ValueError('read-only image changed during the test')
        result['pass'] = True
        if args.two_cases:
            print('PASS: RV write and getpid exited 0 in order, then QEMU shut down')
        else:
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
