# SPDX-License-Identifier: GPL-3.0-only
"""Build and boot static disk-suite userspace fixtures."""
import hashlib
import subprocess
from pathlib import Path

from run_disk_suite import LA_RNG_ARGS, ROOT, run
from source_identity import source_identity
from test_inventory import json_write

ARCH = {
    "rv": ("riscv64gc-unknown-none-elf", 4096),
    "la": ("loongarch64-unknown-none", 16384),
}


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def build_probe(arch, source, elf, extra=(), *, base=None):
    fixture = ROOT / "tests" / "fixtures"
    target, align = ARCH[arch]
    flags = ["-static", "-z", f"max-page-size={align}", f"-T{fixture / 'c_vfat_probe.ld'}"]
    if base is not None:
        flags.insert(0, f"--defsym=probe_base={base:#x}")
    subprocess.run(["rustc", "--edition=2024", "--target", target, "-C", "panic=abort",
                    "-C", "opt-level=2", "-C", "relocation-model=static",
                    *(f"-Clink-arg={flag}" for flag in flags), *extra,
                    str(fixture / source), "-o", str(elf)], check=True)


def root_image(output, disk_root):
    root = output / "root.img"
    with root.open("xb") as image:
        image.truncate(16 * 1024 * 1024)
    subprocess.run(["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-d", str(disk_root),
                    str(root)], check=True)
    return root


def run_probe(arch, elf, media, output, *, writable_fixture=False, la_entropy=False):
    case = {"name": elf.name, "path": "/" + elf.name, "cwd": "/", "status": "not_run", "order": 1,
            "argv": [], "bytes": elf.stat().st_size, "sha256": digest(elf), "user_timeout_ms": 20_000}
    group = {"group": "basic", "libc": "musl", "cases": [case]}
    boot = run(arch, [(group, [case])], media, output, 45, None, writable_fixture=writable_fixture,
               la_entropy=la_entropy, la_qemu_args=LA_RNG_ARGS if la_entropy else ())
    passed = (boot["completed"] and boot["qemu_exit_code"] == 0 and case.get("elf_verified")
              and case["status"] == "exit_ok")
    return {"boot": boot, "case": case, "passed": bool(passed)}


def verify_probes(arch, probes, out):
    """Build one fixture disk, then boot each probe and require its success marker."""
    disk = out / "root"
    disk.mkdir(parents=True, exist_ok=False)
    for name, _ in probes:
        build_probe(arch, name + ".rs", disk / name)
    image = root_image(out, disk)
    media = {"path": str(image), "sha256": digest(image)}
    results = {}
    for name, marker in probes:
        result = run_probe(arch, disk / name, media, out / name)
        raw = result["case"].get("raw_output")
        result["passed"] = bool(result["passed"] and raw and marker in Path(raw).read_bytes().splitlines())
        results[name] = result
        print(name, "PASS" if result["passed"] else "FAIL")
    passed = all(result["passed"] for result in results.values())
    json_write(out / "result.json", {"source": source_identity(ROOT), "image": media,
                                     "probes": results, "passed": passed})
    return passed
