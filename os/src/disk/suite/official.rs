// SPDX-License-Identifier: GPL-3.0-only
//! Discover contest scripts on the mounted disk, after the kernel has booted.
use super::{Case, Outcome};
#[cfg(target_arch = "riscv64")]
use crate::disk::ext4;
#[cfg(target_arch = "loongarch64")]
use crate::ext4;
use alloc::{format, string::String, vec::Vec};
use core::str;

pub(crate) struct Script {
    cwd: &'static str,
    group: String,
    path: String,
    shell: String,
}

const SUFFIX: &str = "_testcode.sh";

// Run short functional groups on both libcs before starting long benchmarks.
// The list only sets the order. Newly discovered groups are also executed.
const ORDER: &[&str] = &[
    "basic",
    "busybox",
    "lua",
    "libctest",
    "iozone",
    "iperf",
    "libcbench",
    "netperf",
    "cyclictest",
    "lmbench",
    "ltp",
    "unixbench",
];

pub(crate) fn discover<R: ext4::ReadAt>(
    fs: &mut ext4::Ext4<'_, R>,
) -> Result<Vec<Script>, ext4::Error> {
    let mut scripts = Vec::new();
    for cwd in ["/", "/musl", "/glibc"] {
        let directory = match fs.resolve(ext4::ROOT, cwd, true) {
            Ok(entry) if entry.is_directory() => entry,
            Ok(_) | Err(ext4::Error::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let base = cwd.trim_end_matches('/');
        let shell = format!("{base}/busybox");
        fs.read_directory(directory.inode, 0, |entry| {
            if let Ok(name) = str::from_utf8(entry.name)
                && let Some(group) = name.strip_suffix(SUFFIX)
                && !group.is_empty()
                && matches!(entry.kind, 0 | 1 | 7)
            {
                scripts.push(Script {
                    cwd,
                    group: String::from(group),
                    path: format!("{base}/{name}"),
                    shell: shell.clone(),
                });
            }
            true
        })?;
    }
    scripts.sort_by_key(|script| {
        ORDER
            .iter()
            .position(|&group| group == script.group)
            .unwrap_or(ORDER.len())
    });
    Ok(scripts)
}

// Each script starts with its own RAM workspace. BusyBox applets supply /bin/sh
// and other commands used by unmodified nested scripts on the contest disk.
const SETUP: &str = include_str!("run-test-group.sh");

pub(crate) fn run(scripts: &[Script], mut execute: impl FnMut(&Case<'_>) -> Outcome) -> bool {
    reportln!("[contest] discovered {} scripts", scripts.len());
    let mut failed = scripts.is_empty();
    for script in scripts {
        let shell_applet = if cfg!(target_arch = "loongarch64")
            && script.cwd == "/musl"
            && script.group == "libctest"
        {
            "ash"
        } else {
            "sh"
        };
        let label = if script.cwd == "/" {
            script.group.clone()
        } else {
            format!("{}-{}", script.group, script.cwd.trim_start_matches('/'))
        };
        let args = [
            "sh",
            "-c",
            SETUP,
            &script.shell,
            shell_applet,
            &script.path,
            &script.group,
            &label,
        ];
        let case = Case {
            path: &script.shell,
            cwd: script.cwd,
            args: &args,
            workspace: None,
            // A stalled script must release the guest for the next group.
            user_timeout_ms: match script.group.as_str() {
                // Whole-script limits include all children (all eight iozone commands,
                // both libctest binaries), not just one measured program.
                "libctest" => 360_000,
                "iozone" => 240_000,
                "cyclictest" => 180_000,
                "ltp" | "lmbench" | "unixbench" => 120_000,
                _ => 60_000,
            },
        };
        reportln!("[contest] running {}", script.path);
        let result = execute(&case);
        reportln!("[contest] finished {}: {}", script.path, result);
        failed |= !matches!(result, Outcome::Exit(0));
    }
    reportln!("[contest] finished all {} scripts", scripts.len());
    failed
}
