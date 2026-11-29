"""Real, isolated build fixtures, including the offline dependency sources."""
from pathlib import Path
import os
import shutil

ROOT = Path(__file__).resolve().parents[1]


def qemu_tool(arch):
    return shutil.which(f"qemu-system-{arch}") or str(ROOT / ".tools/usr/bin" / f"qemu-system-{arch}")


def qemu_environment():
    env = os.environ.copy()
    env["QEMU"] = qemu_tool("riscv64")
    env["QEMU_LA"] = qemu_tool("loongarch64")
    libraries = ROOT / ".tools/usr/lib/x86_64-linux-gnu"
    if libraries.is_dir():
        env["LD_LIBRARY_PATH"] = str(libraries) + (
            ":" + env["LD_LIBRARY_PATH"] if env.get("LD_LIBRARY_PATH") else "")
    firmware = ROOT / ".tools/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_dynamic.bin"
    if firmware.is_file():
        env["SBI"] = str(firmware)
    return env


def copy_build_tree(destination):
    destination = Path(destination)
    for name in ("kernel", "os", "user", "vendor", ".cargo", "scripts", "tools", "common", "third_party"):
        shutil.copytree(ROOT / name, destination / name,
                        ignore=shutil.ignore_patterns("target", "__pycache__"))
    for name in ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "build.rs", "Makefile", ".gitignore"):
        shutil.copyfile(ROOT / name, destination / name)
