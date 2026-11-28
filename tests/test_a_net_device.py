"""Validate real-device network probe output and reject incomplete receipts."""

from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from net_platform import probe_reason


class NetworkProbeEvidence(unittest.TestCase):
    def test_requires_ordered_device_and_arp_reply(self):
        device = b"[net-platform] transport=mmio-v1 mac=52:54:00:12:34:56"
        reply = b"[net-platform] arp-reply ipv4=10.0.2.2 mac=52:55:0a:00:02:02"
        echo = b"[net-platform] icmp-reply ipv4=10.0.2.2 payload_bytes=14"
        self.assertIsNone(probe_reason(b"\n".join((device, reply, echo)), "mmio-v1"))
        self.assertIsNotNone(probe_reason(device + b"\n" + reply, "mmio-v1"))
        self.assertIsNotNone(probe_reason(device, "mmio-v1"))
        self.assertIsNotNone(probe_reason(reply + b"\n" + device, "mmio-v1"))
        self.assertIsNotNone(probe_reason(device + b"\n" + reply, "pci"))

    def test_missing_device_has_its_own_marker(self):
        self.assertIsNone(probe_reason(b"[net-platform] no-device\n", None))
        self.assertIsNotNone(probe_reason(b"[net-platform] no-device\n", "pci"))
