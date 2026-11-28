// SPDX-License-Identifier: GPL-3.0-only
//! Shared manifest and serial protocol for historical disk suite runs.
use core::fmt::{self, Display, Formatter};

// The supervisor's framing is a serial protocol. Replaying it through
// a userspace dmesg would look like a second test to the host runner.
#[cfg(not(target_arch = "loongarch64"))]
use crate::console::print as serial;
#[cfg(target_arch = "loongarch64")]
pub(crate) use crate::console::serial;
macro_rules! reportln {
    ($fmt:literal $(, $($arg:tt)+)?) => {
        $crate::suite::serial(format_args!(concat!($fmt, "\n") $(, $($arg)+)?))
    };
}
#[cfg(target_arch = "loongarch64")]
pub(crate) use reportln;

pub(crate) const MAX_ELF_BYTES: usize = 12 * 1024 * 1024;

pub(crate) struct Case {
    pub(crate) sequence: usize,
    pub(crate) group: &'static str,
    pub(crate) path: &'static str,
    pub(crate) bytes: usize,
    pub(crate) digest: [u8; 32],
    pub(crate) args: &'static [&'static str],
    pub(crate) cwd: &'static str,
    pub(crate) workspace: Option<&'static str>,
    pub(crate) user_timeout_ms: usize,
}

pub(crate) const CASES: &[Case] = include!(env!("NAILONG_CASES_RS"));

const MAX_MISSING_SYSCALLS: usize = 16;

#[derive(Default)]
pub(crate) struct MissingSyscalls {
    ids: [usize; MAX_MISSING_SYSCALLS],
    count: usize,
    overflow: bool,
}

impl MissingSyscalls {
    pub(crate) fn record(&mut self, id: usize) {
        if self.ids[..self.count].contains(&id) {
            return;
        }
        if self.count == self.ids.len() {
            self.overflow = true;
            return;
        }
        self.ids[self.count] = id;
        self.count += 1;
    }

    pub(crate) fn report(&self) {
        let Some((first, later)) = self.ids[..self.count].split_first() else {
            return;
        };
        reportln!("[c-suite] first enosys {}", first);
        for id in later {
            reportln!("[c-suite] enosys {}", id);
        }
        if self.overflow {
            reportln!("[c-suite] enosys list truncated");
        }
    }
}

pub(crate) fn run(mut execute: impl FnMut(&Case) -> Outcome) -> bool {
    let mut active = None;
    let mut failed = false;
    for case in CASES {
        if active != Some(case.group) {
            if let Some(group) = active {
                reportln!("\n#### OS COMP TEST GROUP END {} ####", group);
            }
            active = Some(case.group);
            reportln!("#### OS COMP TEST GROUP START {} ####", case.group);
        }
        reportln!("[c-suite] begin {} {}", case.sequence, case.path);
        let result = execute(case);
        reportln!("\n[c-suite] end {} {}", case.sequence, result);
        failed |= !matches!(result, Outcome::Exit(0));
    }
    if let Some(group) = active {
        reportln!("#### OS COMP TEST GROUP END {} ####", group);
    }
    reportln!("[c-suite] complete {}", CASES.len());
    failed
}

pub(crate) fn verify<'a>(case: &Case, buffer: &'a [u8]) -> Result<&'a [u8], Outcome> {
    if case.bytes != buffer.len() || crate::sha256::digest(buffer) != case.digest {
        return Err(Outcome::Load("identity mismatch"));
    }
    reportln!("[c-suite] verified {}", case.sequence);
    Ok(buffer)
}

pub(crate) enum Outcome {
    Exit(i32),
    Load(&'static str),
    Fault,
    Timeout,
}

impl Display for Outcome {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Exit(code) => write!(f, "exit {code}"),
            Self::Load(error) => write!(f, "load {error}"),
            Self::Fault => f.write_str("fault"),
            Self::Timeout => f.write_str("timeout"),
        }
    }
}
