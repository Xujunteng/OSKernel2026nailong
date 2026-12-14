"""Reject stale or contradictory device and user-trap lines."""
import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from la_platform import NO_DISK, PAGING, READY, TRAP, disk_args, main, platform_reason
from smoke import BootResult

PCI = (b"[la-pci] virtio-blk-pci bdf=00:01.0 id=1af4:1042 "
       b"common_mmio=0x8000000040004000 queues=1 status=0")


class LoongArchPlatformTests(unittest.TestCase):
    def test_refill_rejects_out_of_range_addresses_before_walking(self):
        source = Path(__file__).resolve().parents[1] / "kernel/src/la"
        assembly = (source / "trap.S").read_text()
        refill = assembly.split("__la_refill:", 1)[1]
        guard = re.compile(
            r"csrrd\s+\$t1, 0x89\s+srli\.d\s+\$t1, \$t1, \{user_va_bits\}\s+"
            r"bnez\s+\$t1, \.Linvalid"
        )
        self.assertRegex(refill.split("lddir", 1)[0], guard)
        self.assertRegex((source / "trap.rs").read_text(),
                         r"user_va_bits\s*=\s*const\s+USER_VA_BITS")
        self.assertRegex(refill, r"\.Linvalid:\s*csrwr\s+\$zero, 0x8c\s+csrwr\s+\$zero, 0x8d")

    def test_requires_the_device_selected_by_the_launcher(self):
        for line, attached in ((PCI, True), (NO_DISK, False)):
            output = b"\n".join((PAGING, line, TRAP, READY))
            self.assertIsNone(platform_reason(output, attached))
            self.assertIsNotNone(platform_reason(output, not attached))

    def test_cached_nx_requires_distinct_ordered_traps(self):
        read = b"[la-nx] read PNX verified"
        neighbor = b"[la-nx] neighbor PNX verified"
        for evidence in ((), (read,), (neighbor, read), (read, read, neighbor), (read, neighbor)):
            output = b"\n".join((PAGING, NO_DISK, TRAP, *evidence, READY))
            self.assertEqual(platform_reason(output, False, nx_hit=True) is None,
                             evidence == (read, neighbor))

    def test_guard_requires_permissions_and_both_pif_faults(self):
        markers = (b"[la-mmu] NX refill verified on both leaves",
                   b"[la-nx] data permissions verified",
                   b"[la-nx] read PIF verified", b"[la-nx] neighbor PIF verified",
                   b"[la-mmu] protection-and-unmap verified")
        def check(items, guard=True):
            log = b"\n".join((PAGING, NO_DISK, TRAP, *items, READY))
            return platform_reason(log, False, nx_hit=not guard, nx_guard=guard)
        self.assertIsNone(check(markers))
        self.assertIsNotNone(check(markers, guard=False))
        self.assertIsNotNone(check(tuple(m.replace(b"PIF", b"PNX") for m in markers)))
        self.assertIsNotNone(check(markers[::-1]))
        for i in range(len(markers)):
            self.assertIsNotNone(check(markers[:i] + markers[i + 1:]))
            self.assertIsNotNone(check(markers[:i + 1] + markers[i:]))

    def test_requires_odd_stack_page_evidence(self):
        legacy = b"[la-trap] plv=3 first=17 kernel_reply=8 second=42"
        self.assertIsNotNone(platform_reason(b"\n".join((PAGING, NO_DISK, legacy, READY)), False))

    def test_rejects_missing_repeated_or_out_of_order_evidence(self):
        for lines in ((PAGING, TRAP, PCI, READY), (PAGING, PCI, READY),
                      (PAGING, PCI, NO_DISK, TRAP, READY)):
            self.assertIsNotNone(platform_reason(b"\n".join(lines), True))

    def test_both_image_layers_are_readonly_and_preserve_the_path(self):
        path = Path("fixtures/a, b.img")
        args = disk_args(path)
        self.assertEqual(json.loads(args[1])["filename"], str(path))
        self.assertTrue(json.loads(args[1])["read-only"])
        self.assertTrue(json.loads(args[3])["read-only"])

    def test_invalid_timeout_does_not_create_evidence(self):
        launcher = Path(__file__).resolve().parents[1] / "scripts/la_platform.py"
        with TemporaryDirectory() as directory:
            for timeout in ("0", "-1", "nan", "inf", "-inf"):
                with self.subTest(timeout=timeout):
                    result = subprocess.run(
                        [sys.executable, str(launcher), f"--timeout={timeout}"],
                        cwd=directory, capture_output=True, text=True, timeout=5
                    )
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("timeout must be finite and positive", result.stderr)
                    self.assertFalse((Path(directory) / "build").exists())

    def test_interrupt_does_not_start_the_disk_case(self):
        interrupted = BootResult(b"", -9, False, 0.0, "interrupted")
        with TemporaryDirectory() as directory:
            image = Path(directory) / "probe.img"
            image.touch()
            with (patch.object(sys, "argv", ["la_platform.py", "--image", str(image)]),
                  patch("la_platform.tempfile.mkdtemp", return_value=directory),
                  patch("la_platform.run_boot", return_value=interrupted) as boot,
                  patch("builtins.print")):
                self.assertEqual(main(), 130)
            boot.assert_called_once()
