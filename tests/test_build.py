"""A linker-only change must rebuild the ELF instead of copying stale output."""
import json
from pathlib import Path
import os
import shutil
import subprocess
import tempfile
import unittest
from scripts.elfcheck import inspect_elf
from support import copy_build_tree, qemu_environment, qemu_tool

ROOT = Path(__file__).resolve().parents[1]

# Cold builds of the two official kernels also compile bundled user
# runtimes. Keep QEMU and other build deadlines independent.
OFFICIAL_BUILD_TIMEOUT = int(os.environ.get("NAILONG_OFFICIAL_BUILD_TIMEOUT", "120"))
if OFFICIAL_BUILD_TIMEOUT <= 0:
    raise ValueError("NAILONG_OFFICIAL_BUILD_TIMEOUT must be a positive number of seconds")


class BuildTests(unittest.TestCase):
    def test_judge_cargo_snapshot_matches_tracked_configs_and_checksums(self):
        snapshot = json.loads((ROOT / "tools/judge-cargo-files.json").read_text())
        for name, content in snapshot["configs"].items():
            self.assertEqual(content, (ROOT / name).read_text(), name)
        vendor = {
            path.parent.name: json.loads(path.read_text())
            for path in (ROOT / "vendor").glob("*/.cargo-checksum.json")
        }
        self.assertEqual(snapshot["vendor"], vendor)

    def test_filtered_judge_checkout_builds_offline_and_republishes_disk_kernels(self):
        with tempfile.TemporaryDirectory(prefix="nailong-filtered-judge-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            for path in sorted(root.rglob(".*"), key=lambda item: -len(item.parts)):
                if path.is_dir():
                    shutil.rmtree(path)
                else:
                    path.unlink()
            cargo_home = root / "judge-cargo-home"
            cargo_home.mkdir()
            (cargo_home / "config").write_text(
                '[source.crates-io]\nreplace-with = "aliyun"\n'
                '[source.aliyun]\nregistry = "sparse+https://mirrors.aliyun.com/crates.io-index/"\n'
            )
            env = {**os.environ, "CARGO_HOME": str(cargo_home)}
            for flag in ("NAILONG_BUILD_PROFILE", "MAKEFLAGS", "MFLAGS", "NAILONG_CASES_RS"):
                env.pop(flag, None)

            for attempt in range(2):
                result = subprocess.run(["make", "all"], cwd=root, env=env,
                                        capture_output=True, text=True, timeout=OFFICIAL_BUILD_TIMEOUT)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("--features official", result.stdout)
                for name, machine, artifact in (
                    ("kernel-rv", 243, "official-rv/riscv64gc-unknown-none-elf/release/os"),
                    ("kernel-la", 258, "official-la/loongarch64-unknown-none/release/nailong-kernel"),
                ):
                    disk_kernel = (root / "target" / artifact).read_bytes()
                    published = root / name
                    self.assertEqual(published.read_bytes(), disk_kernel)
                    arch = "riscv64" if name == "kernel-rv" else "loongarch64"
                    self.assertEqual(inspect_elf(published, arch)["machine"], machine)
                    if attempt == 0:
                        published.unlink()

    def test_user_linker_change_rebuilds_entry_and_embedded_image(self):
        with tempfile.TemporaryDirectory(prefix="nailong-user-layout-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            before = None
            for address in (0x10000, 0x20000):
                linker = root / "user/src/linker.ld"
                original = (ROOT / "user/src/linker.ld").read_text()
                linker.write_text(original.replace("0x10000", hex(address)))
                result = subprocess.run(["make", "build"], cwd=root,
                                        capture_output=True, text=True, timeout=120)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                user = (root / "target/riscv64gc-unknown-none-elf/release/hello_world").read_bytes()
                self.assertEqual(int.from_bytes(user[24:32], "little"), address)
                kernel = (root / "kernel-rv").read_bytes()
                if before is not None:
                    self.assertNotEqual(before, kernel)
                before = kernel

    def test_application_discovery_ignores_notes(self):
        with tempfile.TemporaryDirectory(prefix="nailong-bin-notes-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            (root / "user/src/bin/NOTES.md").write_text("Program design notes, not an ELF target.")
            nested = root / "user/src/bin/probe_app"
            nested.mkdir()
            shutil.copyfile(root / "user/src/bin/hello_world.rs", nested / "main.rs")
            result = subprocess.run(["make", "build", "CH5_INIT_APP=probe_app"], cwd=root,
                                    capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_parallel_default_build_produces_two_real_architectures(self):
        with tempfile.TemporaryDirectory(prefix="nailong-dual-build-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            result = subprocess.run(["make", "-j2", "all"], cwd=root,
                                    capture_output=True, text=True, timeout=OFFICIAL_BUILD_TIMEOUT)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for name, machine, entry in (("kernel-rv", 243, 0x80200000),
                                         ("kernel-la", 258, 0x200000)):
                # The ELF entry can be correct even when a LOAD segment overflows.
                arch = "riscv64" if name == "kernel-rv" else "loongarch64"
                elf = inspect_elf(root / name, arch)
                self.assertEqual(elf["machine"], machine)
                self.assertEqual(elf["entry"], entry)

    def test_historical_disk_build_profile_publishes_the_judge_root_elfs(self):
        with tempfile.TemporaryDirectory(prefix="nailong-historical-profile-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            # Isolate this standalone judge build from validation's Make overrides.
            env = {**os.environ, "NAILONG_BUILD_PROFILE": "historical-disk"}
            env.pop("MAKEFLAGS", None)
            env.pop("MFLAGS", None)
            result = subprocess.run(["make", "-j2", "all"], cwd=root, env=env,
                                    capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            published = {}
            for name, machine in (("kernel-rv", 243), ("kernel-la", 258)):
                exported = root / "build/disk-kernels" / name
                self.assertTrue(exported.is_file(), result.stdout + result.stderr)
                published[name] = (root / name).read_bytes()
                self.assertEqual(published[name], exported.read_bytes())
                self.assertEqual(int.from_bytes(published[name][18:20], "little"), machine)

            result = subprocess.run(["make", "-j2", "all", "NAILONG_BUILD_PROFILE=development"],
                                    cwd=root, env=env, capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for name, historical in published.items():
                self.assertNotEqual((root / name).read_bytes(), historical)

    @unittest.skipUnless(Path(qemu_tool("riscv64")).is_file(), "real RV QEMU required")
    def test_rv_custom_paths_with_spaces_boot_the_published_kernel(self):
        with tempfile.TemporaryDirectory(prefix="nailong-rv-path-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            cargo_dir = Path("target/cargo with space")
            kernel = Path("build/elf with space/kernel-rv")
            log = kernel.with_name("serial output.log")
            for cargo_path in (cargo_dir, root / cargo_dir):
                with self.subTest(cargo_path=cargo_path):
                    result = subprocess.run(
                        ["make", "smoke", f"RV_TARGET_DIR={cargo_path}",
                         f"RV_KERNEL={kernel}", f"LOG={log}"],
                        cwd=root, env=qemu_environment(), capture_output=True,
                        text=True, timeout=120,
                    )
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertEqual((root / kernel).read_bytes(),
                                     (root / cargo_dir / "riscv64gc-unknown-none-elf/release/os").read_bytes())
                    self.assertIn("Hello world from user mode program!", (root / log).read_text())
                    self.assertFalse((root / "kernel-rv").exists())

    def test_changed_user_elf_is_reembedded_in_kernel(self):
        with tempfile.TemporaryDirectory(prefix="nailong-user-rebuild-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            for marker in ("first-user-version", "second-user-version"):
                source = root / "user/src/bin/hello_world.rs"
                original = (ROOT / "user/src/bin/hello_world.rs").read_text()
                source.write_text(original.replace("Hello world from user mode program!", marker))
                result = subprocess.run(["make", "build"], cwd=root,
                                        capture_output=True, text=True, timeout=120)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(marker.encode(), (root / "kernel-rv").read_bytes())

    def test_loongarch_elf_and_linker_change(self):
        with tempfile.TemporaryDirectory(prefix="nailong-la-linker-test-") as directory:
            root = Path(directory)
            copy_build_tree(root)

            def build_entry():
                result = subprocess.run(["make", "build-la"], cwd=root, capture_output=True,
                                        text=True, timeout=120)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                data = (root / "kernel-la").read_bytes()
                self.assertEqual(data[:6], b"\x7fELF\x02\x01")
                self.assertEqual(int.from_bytes(data[18:20], "little"), 258)
                return int.from_bytes(data[24:32], "little")

            self.assertEqual(build_entry(), 0x200000)
            linker = root / "kernel/linker-loongarch64.ld"
            linker.write_text(linker.read_text().replace("0x200000", "0x400000"))
            self.assertEqual(build_entry(), 0x400000)

    @unittest.skipUnless(all(Path(qemu_tool(a)).is_file() for a in ("riscv64", "loongarch64")),
                         "real QEMU tools required for artifact execution")
    def test_cargo_environment_cannot_redirect_published_artifact(self):
        with tempfile.TemporaryDirectory(prefix="nailong-cargo-env-test-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            first = subprocess.run(["make", "all", "NAILONG_BUILD_PROFILE=development"], cwd=root, capture_output=True,
                                   text=True, timeout=120)
            self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
            source = root / "os/src/main.rs"
            original = source.read_text()
            la_source = root / "kernel/src/main.rs"
            la_original = la_source.read_text()
            for index, override in enumerate((
                {"CARGO_TARGET_DIR": str(root / "alternate-target")},
                {"CARGO_BUILD_TARGET": "x86_64-unknown-linux-gnu"},
            )):
                with self.subTest(override=override):
                    marker = f"[boot] ready rebuilt-{index}"
                    source.write_text(original.replace("[boot] ready", marker))
                    la_source.write_text(la_original.replace("[boot] ready", marker))
                    env = qemu_environment()
                    env.update(override)
                    result = subprocess.run(["make", "all", "NAILONG_BUILD_PROFILE=development"], cwd=root, env=env,
                                            capture_output=True, text=True, timeout=120)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    # ch5's constant console text can be optimized into immediate
                    # instructions; execute each ELF rather than grep its bytes.
                    for runner in ("qemu.sh", "qemu-la.sh"):
                        boot = subprocess.run(["sh", f"scripts/{runner}"], cwd=root, env=env,
                                              capture_output=True, text=True, timeout=15)
                        self.assertEqual(boot.returncode, 0, boot.stdout + boot.stderr)
                        self.assertIn(marker, boot.stdout, "Published ELF is stale")

    def test_linker_change_rebuilds_kernel_entry(self):
        with tempfile.TemporaryDirectory(prefix="nailong-linker-test-") as directory:
            root = Path(directory)
            copy_build_tree(root)

            def build_entry():
                result = subprocess.run(["make", "all"], cwd=root, capture_output=True,
                                        text=True, timeout=OFFICIAL_BUILD_TIMEOUT)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                # ELF64 little-endian e_entry; no host readelf dependency.
                data = (root / "kernel-rv").read_bytes()
                self.assertEqual(data[:6], b"\x7fELF\x02\x01")
                return int.from_bytes(data[24:32], "little")

            self.assertEqual(build_entry(), 0x80200000)
            linker = root / "os/src/linker-qemu.ld"
            linker.write_text(linker.read_text().replace("0x80200000", "0x80400000"))
            self.assertEqual(build_entry(), 0x80400000)


if __name__ == "__main__":
    unittest.main()
