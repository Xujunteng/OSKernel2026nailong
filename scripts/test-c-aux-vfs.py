#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Run one user VFS probe with two freshly created disks."""
import argparse
import struct
import subprocess
from pathlib import Path

from run_disk_suite import run
from static_disk_probe import ARCH, build_probe, digest, root_image


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arch", choices=ARCH)
    parser.add_argument("output", type=Path)
    options = parser.parse_args()
    arch, out = options.arch, options.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    root = out / "root"
    (root / "mnt").mkdir(parents=True)
    elf = root / "probe"
    build_probe(arch, "c_aux_vfs_probe.rs", elf)
    image = root_image(out, root)
    aux = out / "aux.img"
    with aux.open("xb") as disk:
        disk.truncate(41 * 1024 * 1024)
        disk.seek(446)
        disk.write(struct.pack("<B3xB3xII", 0, 12, 2048, 81920))
        disk.seek(510)
        disk.write(b"\x55\xaa")
    subprocess.run(["mkfs.vfat", "--offset=2048", "-F", "32", "-s", "1", str(aux)], check=True)
    case = dict(name="probe", path="/probe", cwd="/", status="not_run", order=1, argv=[],
                bytes=elf.stat().st_size, sha256=digest(elf), user_timeout_ms=20000)
    group = dict(group="basic", libc="musl", cases=[case])
    device = ("virtio-blk-device,drive=aux,bus=virtio-mmio-bus.1" if arch == "rv"
              else "virtio-blk-pci,drive=aux,disable-legacy=on")
    args = ["-drive", f"file={str(aux).replace(',', ',,')},if=none,format=raw,cache=writeback,id=aux",
            "-device", device]
    boot = run(arch, [(group, [case])], dict(path=str(image), sha256=digest(image)), out / "boot",
               45, None, rv_qemu_args=args, la_qemu_args=args)
    if (not boot["completed"] or boot["qemu_exit_code"] != 0 or not case.get("elf_verified")
            or case["status"] != "exit_ok"):
        raise RuntimeError(f"guest failed, see {out / 'boot/serial.log'}")
    with aux.open("rb") as disk:
        disk.seek(1023)
        if disk.read(3) != b"raw":
            raise RuntimeError("auxiliary write not visible after shutdown")
    print(arch, "VFS probe passed", out)


if __name__ == "__main__":
    main()
