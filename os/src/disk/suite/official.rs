// SPDX-License-Identifier: GPL-3.0-only
//! Discover contest scripts on the mounted disk, after the kernel has booted.
use super::{Case, Outcome};
#[cfg(target_arch = "riscv64")]
use crate::disk::{block, ext4, open_block};
#[cfg(target_arch = "loongarch64")]
use crate::{
    ext4,
    la_disk::{block, open_block},
};
use alloc::{format, string::String, vec::Vec};
use core::str;

#[path = "ltp_device.rs"]
mod ltp_device;

fn ltp_scratch_available() -> bool {
    open_block(block::Unit::Auxiliary, 0).is_ok_and(|mut disk| ltp_device::blank_scratch(&mut disk))
}

// Diagnostic builds give every supervised job the same longer interval.
// No filename checks, changes to guest clocks or extension to the group.
#[cfg(feature = "ltp-target-timeout")]
const LTP_JOB_SECONDS: u64 = if cfg!(feature = "ltp-long-waits") {
    95
} else {
    12
};

pub(crate) struct Script {
    cwd: &'static str,
    group: String,
    path: String,
    shell: Option<&'static str>,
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

fn find_shell<R: ext4::ReadAt>(
    fs: &mut ext4::Ext4<'_, R>,
    local_busybox: &'static str,
) -> Result<Option<&'static str>, ext4::Error> {
    for path in [local_busybox, "/bin/busybox", "/bin/sh"] {
        match fs.resolve(ext4::ROOT, path, true) {
            Ok(entry) if entry.is_file() && entry.mode & 0o111 != 0 => return Ok(Some(path)),
            Ok(_)
            | Err(ext4::Error::NotFound | ext4::Error::NotDirectory | ext4::Error::SymlinkLoop) => {
            }
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// 保留脚本所在目录及其可用的 shell。同名组可同时出现在两套运行库下，
/// 不能按组名去重。已知组按 `ORDER` 排序，未列出的组仍保留在队尾。
pub(crate) fn discover<R: ext4::ReadAt>(
    fs: &mut ext4::Ext4<'_, R>,
) -> Result<Vec<Script>, ext4::Error> {
    let mut scripts = Vec::new();
    for (cwd, local_busybox) in [
        ("/", "/busybox"),
        ("/musl", "/musl/busybox"),
        ("/glibc", "/glibc/busybox"),
    ] {
        let directory = match fs.resolve(ext4::ROOT, cwd, true) {
            Ok(entry) if entry.is_directory() => entry,
            Ok(_) | Err(ext4::Error::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let base = cwd.trim_end_matches('/');
        let shell = find_shell(fs, local_busybox)?;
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
                    shell,
                });
            }
            true
        })?;
    }
    // 预定顺序只影响已知组的优先级。新组共用末尾排序键，稳定排序保留
    // 发现顺序，磁盘里同名但工作目录不同的脚本也各自保留。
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
// 整段脚本作为 sh -c 的单个参数，不能超出共享 ELF 装载器的单参数上限。
const _: () = assert!(SETUP.len() <= 4095);

pub(crate) fn run(scripts: &[Script], mut execute: impl FnMut(&Case<'_>) -> Outcome) -> bool {
    reportln!("[contest] discovered {} scripts", scripts.len());
    let mut failed = scripts.is_empty();
    // The first LTP script may format the scratch disk. Reuse that decision
    // for the other libc on this boot, never across boots.
    let mut scratch = None;
    for script in scripts {
        reportln!("[contest] running {}", script.path);
        let Some(shell) = script.shell else {
            reportln!(
                "[contest] finished {}: {}",
                script.path,
                Outcome::Load("no executable shell")
            );
            failed = true;
            continue;
        };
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
        // 所有测试组共用启动脚本。由盘内脚本决定何时创建、复制或执行辅助程序。
        let args = [
            "sh",
            "-c",
            SETUP,
            shell,
            shell_applet,
            &script.path,
            &label,
            "/dev/vdb",
        ];
        let args = if script.group == "ltp" && *scratch.get_or_insert_with(ltp_scratch_available) {
            &args[..]
        } else {
            &args[..args.len() - 1]
        };
        let case = Case {
            path: shell,
            cwd: script.cwd,
            // /bin/sh is already a shell, even when it is a symlink to BusyBox.
            args: if shell == "/bin/sh" { &args[1..] } else { args },
            workspace: None,
            // Each shell job gets the same base interval. Bounded scheduler
            // idle credit never changes the independent whole-script deadline.
            #[cfg(feature = "ltp-target-timeout")]
            target_seconds: if script.group == "ltp" {
                LTP_JOB_SECONDS
            } else {
                0
            },
            // A stalled script must release the guest for the next group.
            user_timeout_ms: match script.group.as_str() {
                // Whole-script limits include all children (all eight iozone commands,
                // both libctest binaries), not just one measured program.
                "libctest" => 360_000,
                "iozone" => 240_000,
                "cyclictest" => 180_000,
                // Expand per-combination budgets within the shared 7200 s
                // platform limit so lmbench and LTP cover later cases.
                "lmbench" => 1_300_000,
                "ltp" => 1_200_000,
                "unixbench" => 120_000,
                _ => 60_000,
            },
        };
        let result = execute(&case);
        reportln!("[contest] finished {}: {}", script.path, result);
        failed |= !matches!(result, Outcome::Exit(0));
    }
    reportln!("[contest] finished all {} scripts", scripts.len());
    failed
}
