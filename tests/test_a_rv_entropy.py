"""Run the RV entropy probe on legacy and modern VirtIO MMIO transports."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from support import copy_build_tree, qemu_environment, qemu_tool


class RvEntropyTests(unittest.TestCase):
    @unittest.skipUnless(Path(qemu_tool("riscv64")).is_file(), "real RV QEMU required")
    def test_rv_entropy_device(self):
        with tempfile.TemporaryDirectory(prefix="nailong-rv-entropy-") as directory:
            root = Path(directory)
            copy_build_tree(root)
            env = qemu_environment()
            kernel = root / "kernel-rv"
            env["KERNEL"] = str(kernel)
            build = subprocess.run(
                ["make", "build", "FEATURES=rv-entropy", f"RV_KERNEL={kernel}",
                 f"RV_TARGET_DIR={root / 'target'}"],
                cwd=root, env=env, capture_output=True, text=True, timeout=120,
            )
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            backend = ["-object", "rng-random,id=entropy,filename=/dev/urandom"]
            device = "virtio-rng-device,rng=entropy"
            cases = [
                ("missing", [], ["[rv-entropy] unavailable"]),
                ("legacy", ["-global", "virtio-mmio.force-legacy=true",
                            *backend, "-device", device],
                 ["[rv-entropy] verified bytes=512 requests=2"]),
                ("modern", ["-global", "virtio-mmio.force-legacy=false",
                            *backend, "-device", device],
                 ["[rv-entropy] verified bytes=512 requests=2"]),
            ]
            for legacy in ("true", "false"):
                cases.append((
                    f"rate limited (legacy={legacy})",
                    ["-global", f"virtio-mmio.force-legacy={legacy}",
                     *backend, "-device", f"{device},max-bytes=16,period=10000"],
                    ["[rv-entropy] short-read bytes=16", "[rv-entropy] timeout quarantined"],
                ))
            for label, options, markers in cases:
                with self.subTest(label=label):
                    result = subprocess.run(
                        ["sh", "scripts/qemu.sh", "-nic", "none", *options],
                        cwd=root, env=env, capture_output=True, text=True, timeout=20,
                    )
                    serial = result.stdout
                    self.assertEqual(result.returncode, 0, serial + result.stderr)
                    self.assertNotIn("PANIC", serial)
                    self.assertIn("[ch5] init exited code=0", serial)
                    for marker in markers:
                        self.assertEqual(serial.count(marker), 1, serial)
