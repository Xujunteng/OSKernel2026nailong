// SPDX-License-Identifier: GPL-3.0-only
//! Linux wait4 and waitid argument decoding for the two 64-bit ports.
pub(crate) const WNOHANG: u32 = 1;
pub(crate) const WSTOPPED: u32 = 2;
pub(crate) const WEXITED: u32 = 4;
pub(crate) const WCONTINUED: u32 = 8;
pub(crate) const WNOWAIT: u32 = 1 << 24;
const WNOTHREAD: u32 = 1 << 29;
pub(crate) const WALL: u32 = 1 << 30;
pub(crate) const WCLONE: u32 = 1 << 31;

pub(crate) enum Children {
    All,
    Pid(i32),
    Pgid(i32),
}

pub(crate) enum Output {
    WaitStatus(usize),
    SignalInfo(usize),
}

pub(crate) struct Request {
    pub(crate) children: Children,
    pub(crate) flags: u32,
    pub(crate) output: Output,
    pub(crate) usage: usize,
}

impl Request {
    pub(crate) fn wait4(args: [usize; 6]) -> Result<Self, isize> {
        let [pid, status, options, usage, ..] = args;
        crate::linux_process_abi::validate_wait4(pid, options)?;
        let children = match pid as i32 {
            -1 => Children::All,
            n if n > 0 => Children::Pid(n),
            n => Children::Pgid(-n), // validate_wait4 rejects i32::MIN
        };
        Ok(Self {
            children,
            flags: options as u32 | WEXITED,
            output: Output::WaitStatus(status),
            usage,
        })
    }

    pub(crate) fn waitid(args: [usize; 6]) -> Result<Self, isize> {
        let [which, id, info, options, usage, ..] = args;
        let (id, flags) = (id as i32, options as u32);
        let events = WSTOPPED | WEXITED | WCONTINUED;
        if flags & events == 0
            || flags & !(events | WNOHANG | WNOWAIT | WNOTHREAD | WALL | WCLONE) != 0
        {
            return Err(-22);
        }
        let children = match which as i32 {
            0 => Children::All,
            1 if id > 0 => Children::Pid(id),
            2 if id >= 0 => Children::Pgid(id),
            3 if id >= 0 => return Err(-9), // No suite descriptor is a pidfd.
            _ => return Err(-22),
        };
        if flags & WNOTHREAD != 0 {
            return Err(-95); // Fork records the parent process, not the creating thread.
        }
        Ok(Self {
            children,
            flags,
            output: Output::SignalInfo(info),
            usage,
        })
    }
}
