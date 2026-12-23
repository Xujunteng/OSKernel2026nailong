# SPDX-License-Identifier: GPL-3.0-only
"""将内核中位置无关、只含内部相对跳转的叶函数原样嵌入独立验证程序。"""
from pathlib import Path
import hashlib
import struct
import subprocess
import sys

kernel, arch, asm = sys.argv[1:]
data = Path(kernel).read_bytes()
assert data[:6] == b'\x7fELF\x02\x01'
assert struct.unpack_from('<H', data, 18)[0] == {'rv': 243, 'la': 258}[arch]
phoff = struct.unpack_from('<Q', data, 32)[0]
entsize, count = struct.unpack_from('<HH', data, 54)
symbols = subprocess.check_output(['nm', '-S', '--defined-only', kernel], text=True)
with Path(asm).open('x') as out:
    print('.text', file=out)
    # LA 的 memcpy 仍由工具链提供，可能跳到函数外，不能搬到测试地址。
    targets = [('memset', 'target_fill')]
    if arch == 'rv':
        targets.append(('memcpy', 'target_copy'))
    for name, alias in targets:
        [(at, size, kind, _)] = [row.split() for row in symbols.splitlines()
                                 if row.endswith(' ' + name)]
        assert kind == 'T'
        addr, length = int(at, 16), int(size, 16)
        assert 0 < length < 4096
        for i in range(count):
            ptype, flags, offset, va, _, n = struct.unpack_from(
                '<IIQQQQ', data, phoff + i * entsize)
            if ptype == 1 and flags & 1 and va <= addr and addr + length <= va + n:
                start = offset + addr - va
                chunk = data[start:start+length]
                assert len(chunk) == length
                print(arch, name, length, hashlib.sha256(chunk).hexdigest())
                print('.p2align 4', '.globl ' + alias, alias + ':', sep='\n', file=out)
                for j in range(0, length, 16):
                    print('.byte ' + ','.join(map(str, chunk[j:j+16])), file=out)
                break
        else:
            raise ValueError('missing executable mapping for ' + name)
