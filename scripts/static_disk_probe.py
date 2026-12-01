# SPDX-License-Identifier: GPL-3.0-only
"""Build and boot static disk-suite userspace fixtures."""
import hashlib
import subprocess

from run_disk_suite import LA_RNG_ARGS, ROOT, run

ARCH = {
    "rv": ("riscv64gc-unknown-none-elf", 4096),
    "la": ("loongarch64-unknown-none", 16384),
}


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def build_probe(arch, source, elf, extra=()):
    fixture = ROOT / "tests" / "fixtures"
    target, align = ARCH[arch]
    flags = ["-static", "-z", f"max-page-size={align}", f"-T{fixture / 'c_vfat_probe.ld'}"]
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
