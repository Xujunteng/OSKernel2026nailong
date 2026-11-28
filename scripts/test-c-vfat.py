#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Verify VFAT path and mount lifetimes, or prepare MBR copies of the historical media."""
import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess

from run_disk_suite import ROOT, run
from source_identity import source_identity
from test_inventory import json_write

SECTOR = 512
ALIGN = 2048
PROBE = "c-vfat-probe"
ARCH = {
    "rv": ("riscv64gc-unknown-none-elf", 4096),
    "la": ("loongarch64-unknown-none", 16384),
}


def digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def partition_digest(path, offset, size):
    checksum = hashlib.sha256()
    with path.open("rb") as handle:
        handle.seek(offset)
        remaining = size
        while remaining > 0:
            data = handle.read(min(remaining, 1024 * 1024))
            if not data:
                raise ValueError(f"short partition in {path}")
            checksum.update(data)
            remaining -= len(data)
    return checksum.hexdigest()


def make_fat(path):
    with path.open("wb") as image:
        image.truncate(64 * 1024 * 1024)
    subprocess.run(["mkfs.vfat", "-F", "32", "-s", "1", "--invariant", str(path)], check=True,
                   stdout=subprocess.DEVNULL)
    with path.open("r+b") as image:
        bpb = image.read(SECTOR)
        reserved = struct.unpack_from("<H", bpb, 14)[0]
        fat_sectors = struct.unpack_from("<I", bpb, 36)[0]
        root = struct.unpack_from("<I", bpb, 44)[0]
        copies = bpb[16]
        data = (reserved + copies * fat_sectors) * SECTOR
        file, last, nested = root + 1, root + 2, root + 3
        for n in range(copies):
            image.seek((reserved + fat_sectors * n) * SECTOR + file * 4)
            image.write(struct.pack("<III", last, 0x0fffffff, 0x0fffffff))

        def emit_cluster(number, content):
            image.seek(data + (number - 2) * SECTOR)
            image.write(content)

        def dirent(name, mode, cluster, length=0):
            entry = bytearray(32)
            entry[:11] = name
            entry[11] = mode
            struct.pack_into("<H", entry, 20, cluster >> 16)
            struct.pack_into("<HI", entry, 26, cluster & 0xffff, length)
            return bytes(entry)

        short = b"PAYLOAD TXT"
        checksum = 0
        for byte in short:
            checksum = (((checksum >> 1) | (checksum << 7)) + byte) & 0xff
        name = [*map(ord, "Long payload.txt"), 0] + [0xffff] * 9
        long = bytearray()
        for index in (2, 1):
            entry = bytearray(32)
            entry[0] = index | (0x40 if index == 2 else 0)
            entry[11] = 15
            entry[13] = checksum
            for code, offset in zip(name[(index - 1) * 13:index * 13],
                                    (1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30)):
                struct.pack_into("<H", entry, offset, code)
            long.extend(entry)
        emit_cluster(root, long + dirent(short, 0x20, file, 518) + dirent(b"NESTED     ", 0x10, nested))
        emit_cluster(file, b"X" * 508 + b"0123")
        emit_cluster(last, b"456789")
        emit_cluster(nested, dirent(b".          ", 0x10, nested) + dirent(b"..         ", 0x10, 0))
        fsinfo = struct.unpack_from("<H", bpb, 48)[0]
        backup = struct.unpack_from("<H", bpb, 50)[0]
        for sector in (fsinfo, fsinfo + backup):
            image.seek(sector * SECTOR + 488)
            free, _ = struct.unpack("<II", image.read(8))
            image.seek(-8, 1)
            image.write(struct.pack("<II", free - 3, nested + 1))
    subprocess.run(["fsck.fat", "-n", str(path)], check=True)


def combine(root, fat, path):
    root_size = root.stat().st_size
    fat_size = fat.stat().st_size
    assert root_size % SECTOR == fat_size % SECTOR == 0
    root_count, fat_count = root_size // SECTOR, fat_size // SECTOR
    fat_start = (ALIGN + root_count + ALIGN - 1) // ALIGN * ALIGN
    with path.open("xb") as image:
        image.truncate((fat_start + fat_count) * SECTOR)
    table = (f"label: dos\nunit: sectors\n\nstart={ALIGN}, size={root_count}, type=83\n"
             f"start={fat_start}, size={fat_count}, type=c\n")
    subprocess.run(["sfdisk", str(path)], input=table, text=True, check=True,
                   stdout=subprocess.DEVNULL)
    for source, start in ((root, ALIGN), (fat, fat_start)):
        assert start % ALIGN == 0
        subprocess.run(["dd", f"if={source}", f"of={path}", "bs=1M", f"seek={start // ALIGN}",
                        "conv=notrunc,sparse", "status=none"], check=True)
    return {"path": str(path), "bytes": path.stat().st_size, "sha256": digest(path)}


def probe(arch, output, fat):
    disk_root = output / "root"
    (disk_root / "mnt").mkdir(parents=True)
    (disk_root / "mnt/lower").write_bytes(b"lower")
    fixture = ROOT / "tests" / "fixtures"
    target, align = ARCH[arch]
    elf = disk_root / PROBE
    flags = ["-static", "-z", f"max-page-size={align}", f"-T{fixture / 'c_vfat_probe.ld'}"]
    subprocess.run(["rustc", "--edition=2024", "--target", target, "-C", "panic=abort",
                    "-C", "opt-level=2", "-C", "relocation-model=static",
                    *(f"-Clink-arg={flag}" for flag in flags),
                    str(fixture / "c_vfat_probe.rs"), "-o", str(elf)], check=True)
    root = output / "root.img"
    with root.open("xb") as image:
        image.truncate(16 * 1024 * 1024)
    subprocess.run(["mke2fs", "-F", "-q", "-t", "ext4", "-b", "4096", "-d", str(disk_root),
                    str(root)], check=True)
    media = combine(root, fat, output / "partitioned.img")
    case = {"name": PROBE, "path": "/" + PROBE, "cwd": "/", "status": "not_run", "order": 1,
            "argv": [], "bytes": elf.stat().st_size, "sha256": digest(elf)}
    group = {"group": "basic", "libc": "musl", "cases": [case]}
    boot = run(arch, [(group, [case])], media, output / "boot", 45, None)
    passed = (boot["completed"] and boot["qemu_exit_code"] == 0 and case.get("elf_verified")
              and case["status"] == "exit_ok" and
              b"C VFAT verified data and mount lifetimes" in Path(case["raw_output"]).read_bytes())
    return {"boot": boot, "case": case, "passed": bool(passed)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--history-inventory", type=Path,
                        help="prepare and identify separate partitioned historical copies")
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    fat = output / "fat32.img"
    make_fat(fat)
    if args.history_inventory:
        inventory = json.loads(args.history_inventory.read_text())
        for arch, source in inventory["images"].items():
            disk = Path(source["path"])
            if digest(disk) != source["sha256"]:
                raise ValueError(f"history image identity mismatch: {disk}")
            image = combine(disk, fat, output / f"partitioned-{arch}.img")
            root_sha = partition_digest(Path(image["path"]), ALIGN * SECTOR, source["bytes"])
            if root_sha != source["sha256"]:
                raise ValueError(f"partition copy differs from {disk}")
            source.update({**image, "partition_1_sha256": root_sha})
        inventory["scope"] = "partitioned copies with intact historical EXT4 and added FAT32"
        json_write(output / "inventory.json", inventory)
        return 0
    report = {"source": source_identity(ROOT), "runs": {}}
    for arch in ARCH:
        result = probe(arch, output / arch, fat)
        report["runs"][arch] = result
        print(f"{arch} {'PASS' if result['passed'] else 'FAIL'}", flush=True)
        json_write(output / "result.json", report)
    return not all(run["passed"] for run in report["runs"].values())


if __name__ == "__main__":
    raise SystemExit(main())
