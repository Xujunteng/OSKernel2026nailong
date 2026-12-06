#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify private mappings, fork copyout and SysV attachment lifetimes."""
import argparse
from pathlib import Path

from source_identity import source_identity
from static_disk_probe import ROOT, build_probe, digest, root_image, run_probe
from test_inventory import json_write


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--arch', choices=('rv', 'la'), default='rv')
    args = parser.parse_args()
    out = args.output.resolve()
    disk = out / 'root'
    disk.mkdir(parents=True, exist_ok=False)
    elf = disk / 'vm-shm-probe'
    build_probe(args.arch, 'b_rv_vm_shm_probe.rs', elf,
                ['-Clink-arg=--no-relax'] if args.arch == 'rv' else [])
    image = root_image(out, disk)
    media = {'path': str(image), 'sha256': digest(image)}
    result = run_probe(args.arch, elf, media, out / 'boot')
    result.update(source=source_identity(ROOT), image=media)
    marker = (b'RV private mmap, COW copyout and SysV shm lifetime verified' if args.arch == 'rv'
              else b'LA private mmap, fork copyout and SysV shm lifetime verified')
    raw = result['case'].get('raw_output')
    result['passed'] = bool(result['passed'] and raw and marker in Path(raw).read_bytes().splitlines())
    json_write(out / 'result.json', result)
    print(f"{args.arch.upper()} mmap and SysV shm: {'PASS' if result['passed'] else 'FAIL'}")
    return not result['passed']


if __name__ == '__main__':
    raise SystemExit(main())
