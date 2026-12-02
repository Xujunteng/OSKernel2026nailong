#!/usr/bin/env python3
"""Build the GNU/Linux RV64 user-mode GCC runtime for the glibc disk suite."""
import concurrent.futures
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "third_party" / "rv-glibc-libgcc"
ARCHIVE = SOURCE / "gcc-11.4.0-rv64-src.tar.gz"
ARCHIVE_SHA256 = "57fb27e1d2857eb9a248117f12cf2ebecdb570c4548bbecd7d91e09b1469af46"


def build(output):
    local_cc = ROOT / ".tools/bin/riscv64-linux-gnu-gcc"
    cc = os.environ.get("RV_GLIBC_CC") or (
        str(local_cc) if local_cc.is_file() else "riscv64-linux-gnu-gcc"
    )
    compiler = shutil.which(cc)
    if not compiler:
        sys.exit("RV glibc needs riscv64-linux-gnu-gcc and its glibc sysroot. "
                 "Set RV_GLIBC_CC to the GNU/Linux cross compiler.")
    cc = str(Path(compiler).absolute())
    if hashlib.sha256(ARCHIVE.read_bytes()).hexdigest() != ARCHIVE_SHA256:
        sys.exit("RV libgcc source archive checksum mismatch")
    groups = json.loads((SOURCE / "sources.json").read_text())
    jobs = []
    for name in groups["libgcc2"]:
        jobs.append(("libgcc/libgcc2.c", ["-D" + name]))
    for name in groups["libgcc2_unwind_tables"]:
        jobs.append(("libgcc/libgcc2.c", ["-D" + name, "-fasynchronous-unwind-tables"]))
    jobs.extend((name, []) for name in groups["sources"])
    jobs.extend((name, ["-fexceptions"]) for name in groups["exceptions"])
    output = output.resolve()
    with tempfile.TemporaryDirectory(dir=output.parent, prefix="rv-libgcc-") as tmp:
        work = Path(tmp)
        with tarfile.open(ARCHIVE) as archive:
            for member in archive:
                path = work / member.name
                if not member.isfile() or not path.resolve().is_relative_to(work):
                    sys.exit("Unexpected entry in RV libgcc source archive")
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(archive.extractfile(member).read())

        # GCC 11 RV64GC has no half-float runtime. Later compilers also advertise HF.
        common = [cc, "-march=rv64gc", "-mabi=lp64d", "-O2", "-fPIC", "-DIN_GCC",
                  "-DIN_LIBGCC2", "-DSHARED", "-DHAVE_CC_TLS", "-fbuilding-libgcc",
                  "-fno-stack-protector", "-U__LIBGCC_HAS_HF_MODE__", "-U__LIBGCC_HF_MANT_DIG__",
                  "-Iconfig", "-Ilibgcc", "-Igcc", "-Iinclude"]

        def compile_one(job):
            index, (source, flags) = job
            obj = f"runtime-{index}.o"
            subprocess.run([*common, *flags, "-c", source, "-o", obj], cwd=work, check=True)
            return obj

        with concurrent.futures.ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 4)) as pool:
            objects = list(pool.map(compile_one, enumerate(jobs)))
        lib = work / "libgcc_s.so.1"
        subprocess.run([cc, "-march=rv64gc", "-mabi=lp64d", "-shared", "-nodefaultlibs",
                        "-Wl,-z,defs,--eh-frame-hdr,-soname,libgcc_s.so.1",
                        "-Wl,--version-script=" + str(SOURCE / "libgcc.map"),
                        "-s", "-o", str(lib), *objects, "-lc"], cwd=work, check=True)
        info = subprocess.check_output(["readelf", "--wide", "--dyn-syms", lib],
                                       text=True, env={**os.environ, "LC_ALL": "C"})
        # GNU ld accepts a version script even when a named definition is missing.
        version_map = (SOURCE / "libgcc.map").read_text()
        expected = {f"{name}@@{node}"
                    for node, body in re.findall(r"(\w[\w.]*) \{([^}]*)\}", version_map)
                    for name in re.findall(r"^\s+(\w+);$", body, re.MULTILINE)}
        exports = set(re.findall(r"\s(\w+@@[\w.]+)$", info, re.MULTILINE))
        if exports != expected:
            sys.exit("RV libgcc exported ABI differs from its GCC 11.4 symbol map")
        versions = re.findall(r"\bUND\s+\S+@GLIBC_([0-9.]+)", info)
        if not versions or any(tuple(map(int, v.split("."))) > (2, 35) for v in versions):
            sys.exit("RV libgcc runtime needs a glibc ABI newer than the target disk or lacks version metadata")
        os.replace(lib, output)


if __name__ == "__main__":
    build(Path(sys.argv[1]))
