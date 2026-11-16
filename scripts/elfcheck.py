"""Inspect ELF64 load headers using only the standard library."""
import hashlib
from pathlib import Path
import struct

MACHINES = {"riscv64": 243, "loongarch64": 258}


def inspect_elf(path, arch):
    data = Path(path).read_bytes()
    if len(data) < 64:
        raise ValueError("truncated ELF header")
    if data[:7] != b"\x7fELF\x02\x01\x01":
        raise ValueError("expected ELF64 little-endian version 1")
    fields = struct.unpack_from("<HHIQQQIHHHHHH", data, 16)
    kind, machine, version, entry, phoff = fields[:5]
    if machine != MACHINES[arch]:
        raise ValueError(f"wrong ELF architecture: {machine}, expected {MACHINES[arch]}")
    if kind != 2 or version != 1:
        raise ValueError("expected an executable ELF, version 1")
    if fields[7] != 64:
        raise ValueError("invalid ELF header size")
    size, count = fields[8:10]
    if size != 56 or count == 0 or phoff < 64:
        raise ValueError("invalid ELF program header table")
    if phoff + size * count > len(data):
        raise ValueError("truncated ELF program header table")
    ranges, loads = [], []
    for index in range(count):
        typ, flags, offset, va, pa, filesz, memsz, align = struct.unpack_from(
            "<IIQQQQQQ", data, phoff + size * index)
        if typ != 1:
            continue
        if va + memsz > 2**64 or pa + memsz > 2**64:
            raise ValueError("ELF load address overflow")
        if align > 1 and (align & (align - 1) or va % align != offset % align):
            raise ValueError("invalid ELF load alignment")
        if filesz > memsz or offset + filesz > len(data):
            raise ValueError("truncated or invalid ELF load segment")
        if flags & 1 and flags & 2:
            raise ValueError("writable executable ELF segment")
        loads.append({"virtual": va, "physical": pa, "file_size": filesz,
                      "memory_size": memsz, "flags": flags, "alignment": align})
        if flags & 1:
            ranges.append([va, va + filesz])
    if not any(low <= entry < high for low, high in ranges):
        raise ValueError("ELF entry is outside executable file-backed segments")
    return {"architecture": arch, "machine": machine, "entry": entry,
            "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(),
            "executable_ranges": ranges, "load_segments": loads}
