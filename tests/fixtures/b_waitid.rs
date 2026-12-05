// SPDX-License-Identifier: GPL-3.0-only
use super::{check, close, finish, fork, pipe, receive, send, set_group, sys, sys4, wait};
use core::fmt::Write;

const SIGCHLD: i32 = 17;
const P_ALL: isize = 0;
const P_PID: isize = 1;
const P_PGID: isize = 2;
const P_PIDFD: isize = 3;
const WNOHANG: isize = 1;
const WEXITED: isize = 4;
const WNOWAIT: isize = 0x0100_0000;

#[repr(align(8))]
struct Info([i32; 32]);

impl Info {
    fn wait(&mut self, which: isize, id: isize, flags: isize) -> isize {
        sys4(95, which, id, self.0.as_mut_ptr() as isize, flags)
    }

    fn untouched(&self) -> bool {
        self.0[3] == -1 && self.0[7..].iter().all(|&word| word == -1)
    }

    fn child(&self, pid: isize, code: i32, status: i32) -> bool {
        // Linux siginfo_t for SIGCHLD: signo, errno, code, then aligned child fields.
        self.0[0] == SIGCHLD
            && self.0[1] == 0
            && self.0[2] == code
            && self.0[4] == pid as i32
            && self.0[5] == sys(174, 0, 0, 0) as i32
            && self.0[6] == status
            && self.untouched()
    }
}

fn blocked_child(read_fd: i32) -> isize {
    let child = fork();
    if child == 0 {
        receive(read_fd);
        finish(123);
    }
    child
}

pub(super) fn verify() {
    let mut info = Info([-1; 32]);
    check(info.wait(P_ALL, 0, WNOHANG) == -22, 80);
    check(info.wait(P_PID, 0, WEXITED) == -22, 81);

    check(info.wait(P_PIDFD, 1, WEXITED) == -9, 97);
    check(info.wait(P_PIDFD, -1, WEXITED) == -22, 98);

    let fds = pipe();
    let child = blocked_child(fds[0]);
    check(set_group(child, child) == 0, 85);
    check(info.wait(P_PGID, 0, WEXITED | WNOHANG) == -10, 86);
    info.0.fill(-1);
    check(
        info.wait(P_PID, child, WEXITED | WNOHANG) == 0
            && info.0[..3] == [0; 3]
            && info.0[4..7] == [0; 3]
            && info.untouched(),
        87,
    );
    send(fds[1]);
    check(
        info.wait(P_PGID, child, WEXITED | WNOWAIT) == 0 && info.child(child, 1, 123),
        89,
    );
    check(
        info.wait(P_PID, child, WEXITED | WNOWAIT) == 0 && info.child(child, 1, 123),
        90,
    );
    check(
        writeln!(
            super::Stdout,
            "waitid child={child} si_pid={} si_status={} si_signo={} si_code={}",
            info.0[4],
            info.0[6],
            info.0[0],
            info.0[2]
        )
        .is_ok(),
        83,
    );
    // A failed WNOWAIT writeback must still allow wait4 to collect this child.
    check(sys4(95, P_PID, child, -1, WEXITED | WNOWAIT) == -14, 99);
    check(wait(child, 0) == (child, 123 << 8), 82);
    check(info.wait(P_PID, child, WEXITED) == -10, 91);

    let child = blocked_child(fds[0]);
    check(sys(129, child, 15, 0) == 0, 92);
    check(
        info.wait(P_PGID, 0, WEXITED) == 0 && info.child(child, 2, 15),
        93,
    );
    check(info.wait(P_ALL, 0, WEXITED | WNOHANG) == -10, 94);
    let child = fork();
    if child == 0 {
        finish(0);
    }
    // Without WNOWAIT, Linux collects the exit before copying siginfo to userspace.
    check(sys4(95, P_PID, child, -1, WEXITED) == -14, 101);
    check(info.wait(P_PID, child, WEXITED) == -10, 102);
    fds.into_iter().for_each(close);

    #[cfg(target_arch = "riscv64")]
    let arch = "RV";
    #[cfg(target_arch = "loongarch64")]
    let arch = "LA";
    check(
        writeln!(
            super::Stdout,
            "{arch} waitid exit 123, EINVAL, WNOHANG, WNOWAIT, group and signal status verified"
        )
        .is_ok(),
        96,
    );
}
