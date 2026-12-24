//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Implementation of syscalls
//!
//! The single entry point to all system calls, [`syscall()`], is called
//! whenever userspace wishes to perform a system call using the `ecall`
//! instruction. In this case, the processor raises an 'Environment call from
//! U-mode' exception, which is handled as one of the cases in
//! [`crate::trap::trap_handler`].
//!
//! For clarity, each single syscall is implemented as its own function, named
//! `sys_` then the name of the syscall. You can find functions like this in
//! submodules, and you should also implement syscalls this way.
const SYSCALL_READ: usize = 63;
const SYSCALL_WRITE: usize = 64;
const SYSCALL_EXIT: usize = 93;
const SYSCALL_YIELD: usize = 124;
const SYSCALL_GET_TIME: usize = 169;
const SYSCALL_GETPID: usize = 172;
pub(crate) const SYSCALL_FORK: usize = 220;
const SYSCALL_EXEC: usize = 221;
const SYSCALL_WAITPID: usize = 260;

mod fs;
#[cfg(feature = "disk-suite")]
use crate::linux_process_abi;
mod process;

use fs::*;
use process::*;
/// handle syscall exception with `syscall_id` and other arguments
pub fn syscall(syscall_id: usize, args: [usize; 3]) -> isize {
    match syscall_id {
        SYSCALL_READ => sys_read(args[0], args[1] as *const u8, args[2]),
        SYSCALL_WRITE => sys_write(args[0], args[1] as *const u8, args[2]),
        SYSCALL_EXIT => sys_exit(args[0] as i32),
        SYSCALL_YIELD => sys_yield(),
        SYSCALL_GET_TIME => sys_get_time(),
        SYSCALL_GETPID => sys_getpid(),
        SYSCALL_FORK => sys_fork(),
        SYSCALL_EXEC => sys_exec(args[0] as *const u8),
        SYSCALL_WAITPID => sys_waitpid(args[0] as isize, args[1] as *mut i32),
        _ => panic!("Unsupported syscall_id: {}", syscall_id),
    }
}

/// Linux ABI for the isolated disk suite. Linux clone/exec/wait use a different
/// ABI from the embedded teaching programs.
#[cfg(feature = "disk-suite")]
pub(crate) fn linux_syscall(id: usize, args: [usize; 6]) -> isize {
    use crate::task::disk_suite::{child_signal, signals};
    // 只有 None 才继续分发。文件层返回的 Some(-ENOSYS) 已是该调用的结果，
    // 记录缺失项后原样返回，避免相同参数被另一组接口再次解释。
    if let Some(result) = crate::disk::file_syscall(id, args) {
        if result == -38 {
            crate::task::disk_suite::missing_syscall(id);
        }
        return result;
    }
    match id {
        102 | 103 => crate::task::disk_suite::itimer::syscall(id, args),
        101 => crate::task::disk_suite::clock::sleep(1, 0, args[0], args[1]),
        107..=111 => crate::task::disk_suite::itimer::posix_syscall(id, args),
        171 | 266 => crate::task::disk_suite::clock::discipline(id, args),
        112 => crate::task::disk_suite::clock::set(args[0] as i32, args[1]),
        113 | 114 => crate::task::disk_suite::clock::read(args[0] as i32, id == 114, args[1]),
        115 => crate::task::disk_suite::clock::sleep(args[0] as i32, args[1], args[2], args[3]),
        SYSCALL_EXIT => sys_exit((args[0] & 0xff) as i32),
        94 => crate::task::disk_suite::exit_group((args[0] & 0xff) as i32),
        95 => crate::task::disk_suite::waitid(args),
        96 => {
            let task = crate::task::current_task().unwrap();
            task.inner_exclusive_access().clear_child_tid = args[0];
            task.getpid() as isize
        }
        98 => crate::task::disk_suite::futex::syscall(args),
        449 => crate::task::disk_suite::futex::waitv(args),
        99 => crate::task::disk_suite::robust::set(args[0], args[1]),
        100 => crate::task::disk_suite::robust::get(args[0] as i32, args[1], args[2]),
        SYSCALL_YIELD => sys_yield(),
        116 => crate::disk::read_syslog(args[0] as i32, args[1], args[2] as i32),
        118..=123 | 125 | 126 | 140 | 141 => crate::task::disk_suite::sched::syscall(id, args),
        129 => signals::kill(args[0], args[1]),
        130 => signals::tkill(None, args[0], args[1]),
        131 => signals::tkill(Some(args[0] as i32), args[1], args[2]),
        132 => signals::sigaltstack(args[0], args[1]),
        133 => signals::sigsuspend(args[0], args[1]),
        134 => signals::sigaction(args),
        135 => child_signal::sigprocmask(args),
        136 => signals::sigpending(args[0], args[1]),
        137 => child_signal::sigtimedwait(args),
        138 => signals::rt_sigqueueinfo(args),
        139 => signals::sigreturn(),
        153 => crate::task::disk_suite::usage::times(args[0]),
        154..=157 => crate::task::disk_suite::session::syscall(id, args[0] as i32, args[1] as i32),
        165 => crate::task::disk_suite::usage::getrusage(args[0] as i32, args[1]),
        160 => {
            let uts = linux_process_abi::utsname(b"riscv64");
            match crate::mm::copy_to_user(
                crate::task::current_user_token(),
                args[0] as *mut u8,
                &uts,
            ) {
                Some(()) => 0,
                None => -14,
            }
        }
        163 | 164 | 261 => crate::task::disk_suite::rlimit::syscall(id, args),
        SYSCALL_GET_TIME => crate::linux_time_abi::gettimeofday(
            [args[0], args[1], args[2]],
            || Some(crate::timer::realtime_ns()),
            |address, bytes| {
                crate::mm::copy_to_user(
                    crate::task::current_user_token(),
                    address as *mut u8,
                    bytes,
                )
                .ok_or(-14)
            },
        ),
        SYSCALL_GETPID => crate::task::current_task().unwrap().tgid() as isize,
        167 if matches!(args[0] as i32, 3 | 4) => {
            let leader = crate::task::disk_suite::current_leader();
            crate::linux_credentials::dumpability(
                &mut leader.inner_exclusive_access().dumpable,
                args,
            )
        }
        90 | 91 | 143..=152 | 158 | 159 | 167 | 174..=177
            if id != 167 || matches!(args[0] as u32, 23 | 24) =>
        {
            crate::task::disk_suite::credentials(id, args)
        }
        178 => sys_getpid(),
        173 => crate::task::disk_suite::parent_pid(),
        179 => crate::disk::sysinfo(args[0]),
        194 => crate::mm::sysv_shm::get(args[0] as i32, args[1], args[2]),
        195 => crate::mm::sysv_shm::control(args[0] as i32, args[1], args[2]),
        196 | 197 | 214 | 215 | 222 | 226..=229 | 233 => {
            let result = crate::task::current_task()
                .expect("suite task")
                .inner_exclusive_access()
                .memory_set
                .linux_vm_syscall(id, args);
            // MADV_REMOVE may span several files. Drop the current VM borrow
            // before revoking pins, including after a partially completed call.
            if id == 233 && args[2] as i32 == 9 {
                crate::task::disk_suite::invalidate_file(crate::disk::FileInvalidation::Removed);
            }
            result
        }
        SYSCALL_FORK | 435 => crate::task::disk_suite::clone_process(id, args),
        SYSCALL_EXEC | 281 => match crate::task::disk_suite::execve(id, args) {
            // The caller's continuation was replaced. Enter the pristine
            // new CPU context without writing a syscall return value to it.
            Ok(()) => crate::trap::trap_return(),
            Err(errno) => errno,
        },
        SYSCALL_WAITPID => {
            if crate::task::disk_suite::current_leader()
                .inner_exclusive_access()
                .children
                .is_empty()
            {
                return linux_process_abi::wait4_without_children(args[0], args[2]);
            }
            crate::task::disk_suite::wait4(args)
        }
        _ => {
            crate::task::disk_suite::missing_syscall(id);
            -38
        }
    }
}
