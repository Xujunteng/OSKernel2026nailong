"""Build the shared, no_std Ethernet protocol probe with only vendored crates."""
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class EthernetProtocolTests(unittest.TestCase):
    def test_real_arp_ipv4_tcp_and_udp_frames(self):
        with tempfile.TemporaryDirectory(prefix="nailong-wire-") as directory:
            workspace = Path(directory)
            (workspace / ".cargo").mkdir()
            (workspace / ".cargo/config.toml").write_text(
                '[source.crates-io]\nreplace-with = "vendored-sources"\n'
                '[source.vendored-sources]\n'
                f'directory = {json.dumps(str(ROOT / "vendor"), ensure_ascii=False)}\n'
            )
            # Use the production dependency graph with the checked-in lockfile.
            manifest = (ROOT / "Cargo.toml").read_text()
            fixture = json.dumps(str(ROOT / "tests/fixtures/a_net_wire.rs"), ensure_ascii=False)
            (workspace / "Cargo.toml").write_text(manifest + f'\n[lib]\npath = {fixture}\n')
            shutil.copyfile(ROOT / "Cargo.lock", workspace / "Cargo.lock")
            env = os.environ.copy()
            for name in ("CARGO_BUILD_TARGET", "CARGO_TARGET_DIR", "RUSTFLAGS",
                         "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS"):
                env.pop(name, None)
            result = subprocess.run(
                ["cargo", "test", "--offline", "--locked", "--lib", "--features", "net-platform"],
                cwd=workspace, env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
