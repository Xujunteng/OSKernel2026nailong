// SPDX-License-Identifier: GPL-3.0-only
//! Linux setpriority/getpriority. Both LP64 ports implement nice(3) via
//! these calls. Nice is per thread, independent of the FIFO queue priority.
use crate::linux_credentials::{CAP_SYS_NICE, Credentials};

const EPERM: isize = -1;
const ESRCH: isize = -3;
const EACCES: isize = -13;
const EINVAL: isize = -22;

/// RESET_ON_FORK drops FIFO policy and negative nice boosts. An ordinary
/// parent with a positive nice value cannot use the flag to undo it.
pub(crate) fn child_nice(nice: i8, fifo: bool, reset: bool) -> i8 {
    if reset && (fifo || nice < 0) { 0 } else { nice }
}

/// The syscall returns 1..=40, so even nice -1 is distinct from an error.
/// The same encoding is used by the target process's RLIMIT_NICE.
fn encoded(nice: i8) -> isize {
    20 - isize::from(nice)
}

pub(crate) fn checked_nice(
    caller: &Credentials,
    target: &Credentials,
    soft_limit: usize,
    old: i8,
    requested: i32,
) -> Result<i8, isize> {
    let next = requested.clamp(-20, 19) as i8;
    if !caller.capable(CAP_SYS_NICE) {
        let euid = caller.uid.effective;
        if euid != target.uid.real && euid != target.uid.effective {
            return Err(EPERM);
        }
        if next < old && encoded(next) as usize > soft_limit {
            return Err(EACCES);
        }
        // Linux commoncap also protects more privileged same-UID targets.
        if target.permitted & !caller.permitted != 0 {
            return Err(EPERM);
        }
    }
    Ok(next)
}

enum Target {
    Thread(usize),
    Group(usize),
    User(u32),
}

/// One pass over the port's visible threads, including waitable zombies.
/// The caller snapshot stays valid even while changing the caller itself.
pub(crate) struct Request<'a> {
    target: Target,
    caller: &'a Credentials,
    change: Option<i32>,
    result: Result<isize, isize>,
}

impl<'a> Request<'a> {
    pub(crate) fn new(
        id: usize,
        [which, who, value, ..]: [usize; 6],
        tid: usize,
        pgid: usize,
        caller: &'a Credentials,
    ) -> Result<Self, isize> {
        // All three arguments are Linux int-sized, including on LP64.
        let who = who as u32;
        let target = match which as i32 {
            0 => Target::Thread(if who == 0 { tid } else { who as usize }),
            1 => Target::Group(if who == 0 { pgid } else { who as usize }),
            2 => Target::User(if who == 0 { caller.uid.real } else { who }),
            _ => return Err(EINVAL),
        };
        Ok(Self {
            target,
            caller,
            change: (id == 140).then_some(value as i32),
            result: Err(ESRCH),
        })
    }

    /// The boot-stack supervisor is visible as a root group leader, with
    /// the default nice limit, but has no userspace thread slot.
    pub(crate) fn visit_supervisor(&mut self, pid: usize, nice: &mut i8) {
        self.visit(pid, pid, &Credentials::ROOT, 0, nice);
    }

    pub(crate) fn visit(
        &mut self,
        tid: usize,
        pgid: usize,
        credentials: &Credentials,
        soft_limit: usize,
        nice: &mut i8,
    ) {
        let selected = match self.target {
            Target::Thread(id) => tid == id,
            Target::Group(id) => pgid == id,
            Target::User(uid) => credentials.uid.real == uid,
        };
        if !selected {
            return;
        }
        let Some(value) = self.change else {
            self.result = Ok(self.result.unwrap_or(0).max(encoded(*nice)));
            return;
        };
        // A group update visits all matches. Keep earlier successful writes
        // and report the last denial, even if a later target succeeds.
        match checked_nice(self.caller, credentials, soft_limit, *nice, value) {
            Ok(next) => {
                *nice = next;
                if self.result == Err(ESRCH) {
                    self.result = Ok(0);
                }
            }
            Err(error) => self.result = Err(error),
        }
    }

    pub(crate) fn finish(self) -> Result<isize, isize> {
        self.result
    }
}
