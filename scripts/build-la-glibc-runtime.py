#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Build the LoongArch GNU/Linux user runtime with a self-contained target ABI."""
import concurrent.futures
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


SOURCE = Path(__file__).resolve().parents[1] / "third_party/la-glibc-libgcc"
ARCHIVE = SOURCE / "gcc-13.2.0-la64-src.tar.gz"
DIGEST = "97f6c714f9261f5228556a2d8b83784bae0ec2d00d2c8073d443b6afe3290a26"


def compile_units(work, rows):
    """Batch GCC's fixed-point templates, retaining every sources.list variant."""
    ordinary = []
    modes = {}
    conversions = []
    for row in rows:
        source, *flags = row.split()
        if source != "libgcc/fixed-bit.c":
            ordinary.append(row)
        elif re.fullmatch(r"-DL_\w+ -D\w+_MODE", " ".join(flags)):
            modes.setdefault(flags[1], []).append(flags[0])
        elif re.fullmatch(r"-DL_\w+ -DFROM_\w+ -DTO_\w+", " ".join(flags)):
            conversions.append([flag[2:] for flag in flags])
        else:
            raise ValueError(f"unexpected fixed-bit flags: {row}")

    # One mode supports multiple operations in the same translation unit.
    for mode, operations in modes.items():
        ordinary.append(" ".join(["libgcc/fixed-bit.c", mode, *operations]))

    # Each conversion has its own FROM/TO pair. Reset the template macros
    # (including the header guard) before instantiating the next pair.
    header = (work / "libgcc/fixed-bit.h").read_text()
    macros = sorted(set(re.findall(r"^\s*#\s*define\s+(\w+)", header, re.M)))
    cleanup = "\n".join(f"#undef {name}" for name in macros)
    batch_size = 32
    for start in range(0, len(conversions), batch_size):
        name = f"conversions-{start}.c"
        with (work / name).open("w") as unit:
            for flags in conversions[start:start + batch_size]:
                for flag in flags:
                    print(f"#define {flag} 1", file=unit)
                print('#include "libgcc/fixed-bit.c"', file=unit)
                for flag in flags:
                    print(f"#undef {flag}", file=unit)
                print(cleanup, file=unit)
        ordinary.append(name)
    return ordinary


def build(cc, output):
    compiler = shutil.which(cc)
    if compiler is None:
        sys.exit(f"LoongArch cross compiler not found: {cc}")
    cc = str(Path(compiler).absolute())
    if hashlib.sha256(ARCHIVE.read_bytes()).hexdigest() != DIGEST:
        sys.exit("LA libgcc source archive checksum mismatch")
    # Use only this compiler's intrinsic headers and the bundled target headers.
    builtin = subprocess.check_output([cc, "-print-file-name=include"], text=True).strip()
    version_map = SOURCE / "libgcc.map"
    target = [cc, "-march=loongarch64", "-mabi=lp64d"]
    with tempfile.TemporaryDirectory(dir=output.parent, prefix="la-libgcc-") as tmp:
        work = Path(tmp)
        with tarfile.open(ARCHIVE) as archive:
            for member in archive:
                path = work / member.name
                if not member.isfile() or not path.resolve().is_relative_to(work):
                    sys.exit("Invalid LA libgcc source archive member")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(archive.extractfile(member).read())

        # A link-time ELF import library assigns the target glibc symbol versions
        # even when the cross compiler only provides a bare-metal or musl sysroot.
        # Only libgcc_s is installed. Its imports resolve to the real disk libc.
        imports = (SOURCE / "libc.imports").read_text().splitlines()
        assembly = [".text", '.section .note.GNU-stack,"",@progbits', ".text"]
        for name in imports:
            assembly.extend([f".globl {name}", f".type {name},@function", f"{name}:"])
        (work / "imports.S").write_text("\n".join(assembly) + "\n")
        (work / "libc.map").write_text("GLIBC_2.36 { global: " + "; ".join(imports) + "; local: *; };\n")
        subprocess.run([*target, "-shared", "-nostdlib", "-Wl,-soname,libc.so.6,--version-script=libc.map",
                        "imports.S", "-o", "libc.so"], cwd=work, check=True)

        common = [*target, "-O2", "-fpic", "-fbuilding-libgcc", "-fno-stack-protector",
                  "-DIN_GCC", "-DIN_LIBGCC2", "-DSHARED", "-DHAVE_CC_TLS", "-nostdinc",
                  "-isystem", builtin, "-isystem", "sysinclude",
                  "-Iconfig", "-Ilibgcc", "-Igcc", "-Iinclude"]
        jobs = (work / "sources.list").read_text().splitlines()

        def compile_object(job):
            index, row = job
            source, *flags = row.split()
            obj = f"runtime-{index}.o"
            subprocess.run([*common, *flags, "-c", source, "-o", obj], cwd=work, check=True)
            return obj

        with concurrent.futures.ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 6)) as pool:
            objects = list(pool.map(compile_object, enumerate(compile_units(work, jobs))))
        lib = work / "libgcc_s.so.1"
        subprocess.run([*target, "-shared", "-nostdlib", "-Wl,-z,defs,--eh-frame-hdr,-soname,libgcc_s.so.1",
                        "-Wl,--version-script=" + str(version_map), "-s", "-o", lib, *objects,
                        "-L.", "-lc"], cwd=work, check=True)
        env = {**os.environ, "LC_ALL": "C"}
        info = subprocess.check_output(["readelf", "--wide", "--dyn-syms", lib], text=True, env=env)
        expected = {f"{name}@@{node}"
                    for node, body in re.findall(r"(\w[\w.]*) \{([^}]*)\}", version_map.read_text())
                    for name in re.findall(r"^\s+(\w+);$", body, re.MULTILINE)}
        if set(re.findall(r"\s(\w+@@[\w.]+)$", info, re.MULTILINE)) != expected:
            sys.exit("LA libgcc exports differ from the upstream GCC 13.2 version map")
        needed = subprocess.check_output(["readelf", "--wide", "--dynamic", lib], text=True, env=env)
        if re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", needed) != ["libc.so.6"]:
            sys.exit("LA libgcc must depend only on the target libc.so.6")
        versions = set(re.findall(r"\bUND\s+\w+@(GLIBC_[\d.]+)", info))
        if versions != {"GLIBC_2.36"}:
            sys.exit("Unexpected glibc ABI imported by LA libgcc")
        os.replace(lib, output)


if __name__ == "__main__":
    build(sys.argv[1], Path(sys.argv[2]).resolve())
