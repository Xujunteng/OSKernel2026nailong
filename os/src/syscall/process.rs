//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
use crate::loader::get_app_data_by_name;
use crate::mm::{UserStringError, copy_to_user, read_user_c_string};
use crate::task::{
    add_task, current_task, current_user_token, exit_current_and_run_next,
    suspend_current_and_run_next,
};
use crate::timer::get_time_ms;
use alloc::sync::Arc;

const EFAULT: isize = -14;
const EINVAL: isize = -22;
const ENAMETOOLONG: isize = -36;
// ch5 resolves an embedded application name. Include space for its NUL.
const APP_PATH_CAPACITY: usize = 256;

pub fn sys_exit(exit_code: i32) -> ! {
    exit_current_and_run_next(exit_code);
    panic!("Unreachable in sys_exit!");
}

pub fn sys_yield() -> isize {
    suspend_current_and_run_next();
    0
}

pub fn sys_get_time() -> isize {
    get_time_ms() as isize
}

pub fn sys_getpid() -> isize {
    current_task().unwrap().pid.0 as isize
}

pub fn sys_fork() -> isize {
    let current_task = current_task().unwrap();
    let new_task = match current_task.fork() {
        Ok(task) => task,
        Err(error) => return error,
    };
    let new_pid = new_task.pid.0;
    // modify trap context of new_task, because it returns immediately after switching
    let trap_cx = new_task.inner_exclusive_access().get_trap_cx();
    // we do not have to move to next instruction since we have done it before
    // for child process, fork returns 0
    trap_cx.x[10] = 0;
    // add new task to scheduler
    add_task(new_task);
    new_pid as isize
}

pub fn sys_exec(path: *const u8) -> isize {
    let token = current_user_token();
    let mut path_buffer = [0; APP_PATH_CAPACITY];
    let bytes = match read_user_c_string(token, path, &mut path_buffer) {
        Ok(bytes) => bytes,
        Err(UserStringError::Fault) => return EFAULT,
        Err(UserStringError::TooLong) => return ENAMETOOLONG,
    };
    let Ok(path) = core::str::from_utf8(bytes) else {
        return EINVAL;
    };
    if let Some(data) = get_app_data_by_name(path) {
        let task = current_task().unwrap();
        task.exec(data);
        0
    } else {
        -1
    }
}

/// If there is not a child process whose pid is same as given, return -1.
/// Else if there is a child process but it is still running, return -2.
pub fn sys_waitpid(pid: isize, exit_code_ptr: *mut i32) -> isize {
    let task = current_task().unwrap();
    // find a child process

    // ---- access current TCB exclusively
    let mut inner = task.inner_exclusive_access();
    if !inner
        .children
        .iter()
        .any(|p| pid == -1 || pid as usize == p.getpid())
    {
        return -1;
        // ---- release current PCB
    }
    let pair = inner.children.iter().enumerate().find(|(_, p)| {
        // ++++ temporarily access child PCB lock exclusively
        p.inner_exclusive_access().is_zombie() && (pid == -1 || pid as usize == p.getpid())
        // ++++ release child PCB
    });
    if let Some((idx, child)) = pair {
        let found_pid = child.getpid();
        // ++++ temporarily access child TCB exclusively
        let exit_code = child.inner_exclusive_access().exit_code;
        // ++++ release child PCB
        // Keep the child waitable until the full status has been copied.
        if copy_to_user(
            inner.memory_set.token(),
            exit_code_ptr.cast(),
            &exit_code.to_ne_bytes(),
        )
        .is_none()
        {
            return EFAULT;
        }
        let child = inner.children.remove(idx);
        // confirm that child will be deallocated after removing from children list
        assert_eq!(Arc::strong_count(&child), 1);
        found_pid as isize
    } else {
        -2
    }
    // ---- release current PCB lock automatically
}
