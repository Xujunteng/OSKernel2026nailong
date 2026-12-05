// SPDX-License-Identifier: GPL-3.0-only
//! Child selection, exit reporting and reaping for the RV disk suite.
use super::{RUN, current_leader, current_task, schedule, signals, take_current_task};
use crate::linux_wait::{Children, Output, Request, WALL, WCLONE, WEXITED, WNOHANG, WNOWAIT};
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
        let exited = child.inner_exclusive_access();
        if !exited.is_zombie() {
            live = true;
            continue;
        }
        if request.flags & WEXITED == 0 {
            continue;
        }
        let pid = child.getpid();
        let code = exited.exit_code;
        let times = exited.cpu_times_with_retired_workers();
        drop(exited);
        if let Output::WaitStatus(address) = request.output {
            if request.usage != 0 {
                return Err(-95); // RV wait4 does not yet implement rusage.
            }
            if address != 0 {
                let encoded = if code < 0 { -code } else { (code & 0xff) << 8 };
                copy_to_user(token, address as *mut u8, &encoded.to_ne_bytes()).ok_or(-14isize)?;
            }
        }
        if request.flags & WNOWAIT == 0 {
            RUN.exclusive_access()
                .descendants
                .retain(|p| !Arc::ptr_eq(p, child));
            inner.children.remove(index);
            inner.cpu_times.reap(times);
        }
        if let Output::SignalInfo(address) = request.output {
            // waitid consumes the child before copying to userspace, unless
            // WNOWAIT was requested. A failed copy must preserve that ordering.
            if request.usage != 0 {
                let bytes = crate::linux_times::rusage(
                    times.user.saturating_add(times.children_user),
                    times.system.saturating_add(times.children_system),
                    crate::timer::frequency() as u64,
                );
                copy_to_user(token, request.usage as *mut u8, &bytes).ok_or(-14isize)?;
            }
            signals::write_waitid_info(token, address, Some((pid, code)))?;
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
