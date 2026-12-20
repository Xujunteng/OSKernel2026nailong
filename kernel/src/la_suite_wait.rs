// SPDX-License-Identifier: GPL-3.0-only
//! Child selection and exit collection for LoongArch wait4 and waitid.
use super::*;

use crate::linux_wait::{
    Children, Output, Request, WALL, WCLONE, WCONTINUED, WEXITED, WNOHANG, WNOWAIT, WSTOPPED,
};

impl Output {
    fn write_siginfo(&self, child: Option<(usize, i32)>) -> Result<(), isize> {
        if let Output::SignalInfo(ptr) = *self
            && ptr != 0
        {
            // Linux waitid writes only signo/errno/code and pid/uid/status.
            // Leave the union padding and remaining siginfo_t fields untouched.
            let data = ptr.checked_add(16).ok_or(-14isize)?;
            if !UserMemory::check(ptr, 12, true) || !UserMemory::check(data, 12, true) {
                return Err(-14);
            }
            let mut info = [0; 28];
            if let Some((pid, status)) = child {
                SignalInfo::child(pid, status).write(SIGCHLD, &mut info);
            }
            UserMemory::store(ptr, &info[..12])?;
            UserMemory::store(data, &info[16..])?;
        }
        Ok(())
    }
}

impl Tasks<'_> {
    pub(super) fn wait_syscall(
        &mut self,
        id: usize,
        args: [usize; 6],
        reaped: &mut usize,
        hz: u64,
    ) -> Result<Option<isize>, isize> {
        if id == 260 {
            return self.wait(Request::wait4(args)?, reaped, hz);
        }
        let result = Request::waitid(args).and_then(|request| self.wait(request, reaped, hz));
        if let Err(error) = result
            && error != -14
        {
            // Linux also clears the six waitid fields on selection or argument errors.
            Output::SignalInfo(args[2]).write_siginfo(None)?;
        }
        result
    }

    fn wait(
        &mut self,
        request: Request,
        reaped: &mut usize,
        hz: u64,
    ) -> Result<Option<isize>, isize> {
        // All supported process children use SIGCHLD.
        if request.flags & (WCLONE | WALL) == WCLONE {
            return Err(-10);
        }
        let owner = self.slots[self.active].group;
        let parent = self.slots[owner].id.pid;
        // Resolve group zero at syscall entry even if the caller moves while blocked.
        let parent_pgid = self.slots[self.active]
            .wait_pgid
            .take()
            .unwrap_or(self.slots[owner].pgid);
        let mut live_child = false;
        // Only process leaders are waitable. Fork raises process_end before dispatch.
        // No child of this case can have been created beyond that bound.
        for (slot, child) in self.slots[..self.process_end].iter_mut().enumerate() {
            if !child.is_process(slot) || child.id.parent_pid != parent {
                continue;
            }
            match request.children {
                Children::Pid(id) if child.id.pid != id as usize => continue,
                Children::Pgid(0) if child.pgid != parent_pgid => continue,
                Children::Pgid(id) if id != 0 && child.pgid != id => continue,
                _ => {}
            }
            let status = if let State::Zombie(status) = child.state {
                if request.flags & WEXITED == 0 {
                    continue;
                }
                status
            } else {
                live_child = true;
                match child.job_event {
                    Some(0xffff) if request.flags & WCONTINUED != 0 => 0xffff,
                    Some(status) if status != 0xffff && request.flags & WSTOPPED != 0 => status,
                    _ => continue,
                }
            };
            let pid = child.id.pid;
            let cpu = self.process_cpu[child.group];
            let result = match request.output {
                Output::WaitStatus(ptr) => {
                    // Preserve wait4's retry on a bad status pointer.
                    if ptr != 0 {
                        UserMemory::store(ptr, &status.to_ne_bytes())?;
                    }
                    pid as isize
                }
                Output::SignalInfo(_) => 0,
            };
            if request.flags & WNOWAIT == 0 {
                if matches!(child.state, State::Zombie(_)) {
                    if status & 0x7f != 0 && matches!(request.output, Output::WaitStatus(_)) {
                        crate::suite::reportln!(
                            "[la-signal] wait4 parent={} reaped={} status={:#x}",
                            parent,
                            pid,
                            status
                        );
                    }
                    child.state = State::Free;
                    if matches!(request.output, Output::WaitStatus(_)) {
                        trace_process(format_args!("wait4 parent={} child={}", parent, pid));
                    }
                    self.process_cpu[owner].reap(cpu);
                    *reaped += 1;
                } else {
                    child.job_event = None;
                }
            }
            // Both syscalls copy rusage after collecting the child. A consuming
            // wait therefore still reaps on a bad rusage or siginfo address.
            if request.usage != 0 {
                let bytes = crate::linux_times::rusage(
                    cpu.user.saturating_add(cpu.children_user),
                    cpu.system.saturating_add(cpu.children_system),
                    hz,
                );
                UserMemory::store(request.usage, &bytes)?;
            }
            request.output.write_siginfo(Some((pid, status)))?;
            return Ok(Some(result));
        }
        if !live_child {
            return Err(-10); // ECHILD even with WNOHANG
        }
        if request.flags & WNOHANG != 0 {
            request.output.write_siginfo(None)?;
            return Ok(Some(0));
        }
        if matches!(request.children, Children::Pgid(0)) {
            self.slots[self.active].wait_pgid = Some(parent_pgid);
        }
        Ok(None)
    }
}
