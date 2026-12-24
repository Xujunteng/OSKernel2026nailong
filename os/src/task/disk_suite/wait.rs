// SPDX-License-Identifier: GPL-3.0-only
//! Child selection, exit reporting and reaping for the RV disk suite.
use super::{RUN, current_leader, current_task, schedule, signals, take_current_task};
use crate::linux_wait::{
    Children, Output, Request, WALL, WCLONE, WCONTINUED, WEXITED, WNOHANG, WNOWAIT, WSTOPPED,
};
use crate::mm::copy_to_user;
use crate::task::{TaskContext, TaskStatus, current_user_token};
use alloc::sync::Arc;

pub(crate) fn wait4(args: [usize; 6]) -> isize {
    Request::wait4(args).and_then(wait).unwrap_or_else(|e| e)
}

pub(crate) fn waitid(args: [usize; 6]) -> isize {
    let result = Request::waitid(args).and_then(wait);
    // Even when no event was selected, Linux writes six zero fields.
    if let Err(error) = result
        && error != -14
        && let Err(fault) = signals::write_waitid_info(current_user_token(), args[2], None)
    {
        return fault;
    }
    result.unwrap_or_else(|e| e)
}

fn wait(mut request: Request) -> Result<isize, isize> {
    if request.flags & (WCLONE | WALL) == WCLONE {
        return Err(-10); // All supported process children use SIGCHLD.
    }
    if let Children::Pgid(id) = request.children {
        let parent = current_leader();
        let pgid = if id == 0 {
            parent.membership.pgid()
        } else {
            id as usize
        };
        let inner = parent.inner_exclusive_access();
        let child = inner
            .children
            .iter()
            .find(|p| p.membership.pgid() == pgid)
            .ok_or(-10isize)?;
        // Pin the group selected at entry in the TCB. The runner can abandon
        // a parked kernel stack when the guest deadline expires.
        let handle = child.membership.group_handle();
        drop(inner);
        current_task().unwrap().inner_exclusive_access().wait_group = Some(handle);
        request.children = Children::Pgid(pgid as i32);
    }
    let result = wait_selected(&request);
    if matches!(request.children, Children::Pgid(_)) {
        current_task().unwrap().inner_exclusive_access().wait_group = None;
    }
    result
}

/// Convert the runner's exit code (negative for signal termination) to Linux wait status.
pub(super) fn exit_status(code: i32) -> i32 {
    if code < 0 { -code } else { (code & 0xff) << 8 }
}

fn try_wait(request: &Request) -> Result<Option<isize>, isize> {
    let parent = current_leader();
    let mut inner = parent.inner_exclusive_access();
    let token = inner.get_user_token();
    let mut live = false;
    for (index, child) in inner.children.iter().enumerate() {
        match request.children {
            Children::Pid(id) if child.getpid() != id as usize => continue,
            Children::Pgid(id) if child.membership.pgid() != id as usize => continue,
            _ => {}
        }
        let state = child.inner_exclusive_access();
        let exited = state.is_zombie();
        let status = if exited {
            if request.flags & WEXITED == 0 {
                continue;
            }
            exit_status(state.exit_code)
        } else {
            live = true;
            match state.job_event {
                Some(0xffff) if request.flags & WCONTINUED != 0 => 0xffff,
                Some(stop) if stop & 0xff == 0x7f && request.flags & WSTOPPED != 0 => stop,
                _ => continue,
            }
        };
        drop(state);
        let pid = child.getpid();
        let times = super::usage::process_usage(&RUN.exclusive_access(), child).0;
        // wait4 请求状态字时先写回，失败则保留事件供父进程重试。后面的资源用量写回顺序不同。
        if let Output::WaitStatus(address) = request.output
            && address != 0
        {
            copy_to_user(token, address as *mut u8, &status.to_ne_bytes()).ok_or(-14isize)?;
        }
        if request.flags & WNOWAIT == 0 {
            if exited {
                RUN.exclusive_access()
                    .descendants
                    .retain(|p| !Arc::ptr_eq(p, child));
                inner.children.remove(index);
                inner.cpu_times.reap(times);
            } else {
                child.inner_exclusive_access().job_event = None;
            }
        }
        // Linux copies rusage and siginfo after collecting the event. WNOWAIT
        // leaves it available even if the copy fails. Job events never reap.
        if request.usage != 0 {
            let bytes = crate::linux_times::rusage(
                times.user.saturating_add(times.children_user),
                times.system.saturating_add(times.children_system),
                crate::timer::frequency() as u64,
            );
            copy_to_user(token, request.usage as *mut u8, &bytes).ok_or(-14isize)?;
        }
        if let Output::SignalInfo(address) = request.output {
            signals::write_waitid_info(token, address, Some((pid, status)))?;
            return Ok(Some(0));
        }
        return Ok(Some(pid as isize));
    }
    if !live {
        return Err(-10);
    }
    if request.flags & WNOHANG != 0 {
        if let Output::SignalInfo(address) = request.output {
            signals::write_waitid_info(token, address, None)?;
        }
        return Ok(Some(0));
    }
    Ok(None)
}

fn wait_selected(request: &Request) -> Result<isize, isize> {
    loop {
        if let Some(result) = try_wait(request)? {
            return Ok(result);
        }
        if signals::current_has_deliverable() {
            return Err(signals::ERESTARTSYS);
        }
        // Do not retain an Arc or a borrow across this switch. A timeout can
        // cancel the whole case, including parked stacks that never resume.
        let parent = take_current_task().expect("park current parent");
        let mut inner = parent.inner_exclusive_access();
        inner.task_status = TaskStatus::WaitingForChild;
        let context: *mut TaskContext = &mut inner.task_cx;
        drop(inner);
        drop(parent);
        // SAFETY: the runner owns the process and its kernel stack until reap.
        unsafe { schedule(context) };
    }
}
