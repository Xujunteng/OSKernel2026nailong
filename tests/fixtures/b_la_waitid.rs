// SPDX-License-Identifier: GPL-3.0-only
use super::{SIGCHLD, check, exit, sys, wait_for};

const P_ALL: usize = 0;
const P_PID: usize = 1;
const P_PGID: usize = 2;
const P_PIDFD: usize = 3;
const WNOHANG: usize = 1;
const WEXITED: usize = 4;
const WNOWAIT: usize = 0x0100_0000;

#[repr(align(8))]
struct Info([i32; 32]);

impl Info {
    fn wait(&mut self, which: usize, id: usize, flags: usize) -> isize {
        sys(95, [which, id, self.0.as_mut_ptr() as usize, flags, 0, 0])
    }

    fn untouched(&self) -> bool {
        self.0[3] == -1 && self.0[7..].iter().all(|&word| word == -1)
    }

    fn child(&self, pid: usize, code: i32, status: i32) -> bool {
        // Linux siginfo_t for SIGCHLD: signo, errno, code, then aligned child fields.
        self.0[0] == SIGCHLD as i32
            && self.0[1] == 0
            && self.0[2] == code
            && self.0[4] == pid as i32
            && self.0[5] == sys(174, [0; 6]) as i32
            && self.0[6] == status
            && self.untouched()
    }
}

fn blocked_child(read_fd: i32) -> usize {
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        let mut byte = 0u8;
        check(
            sys(63, [read_fd as usize, (&raw mut byte) as usize, 1, 0, 0, 0]) == 1,
            82,
        );
        exit(123);
    }
    check(child > 0, 83);
    child as usize
}

pub(super) fn verify() {
    let mut info = Info([-1; 32]);
    check(info.wait(P_ALL, 0, WNOHANG) == -22, 80);
    check(info.wait(P_PID, 0, WEXITED) == -22, 81);

    check(info.wait(P_PIDFD, 1, WEXITED) == -9, 97);
    check(info.wait(P_PIDFD, usize::MAX, WEXITED) == -22, 98);

    let mut fds = [-1i32; 2];
    check(sys(59, [fds.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0, 84);
    let child = blocked_child(fds[0]);
    check(sys(154, [child, child, 0, 0, 0, 0]) == 0, 85);
    check(info.wait(P_PGID, 0, WEXITED | WNOHANG) == -10, 86);
    check(
        info.wait(P_PID, child, WEXITED | WNOHANG) == 0
            && info.0[..3] == [0; 3]
            && info.0[4..7] == [0; 3]
            && info.untouched(),
        87,
    );
    check(
        sys(64, [fds[1] as usize, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1,
        88,
    );
    check(
        info.wait(P_PGID, child, WEXITED | WNOWAIT) == 0 && info.child(child, 1, 123),
        89,
    );
    check(
        info.wait(P_PID, child, WEXITED | WNOWAIT) == 0 && info.child(child, 1, 123),
        90,
    );
    // A failed WNOWAIT writeback must still allow wait4 to collect this child.
    check(
        sys(95, [P_PID, child, usize::MAX, WEXITED | WNOWAIT, 0, 0]) == -14,
        99,
    );
    wait_for(child as isize, 123 << 8);
    check(info.wait(P_PID, child, WEXITED) == -10, 91);

    let child = blocked_child(fds[0]);
    check(sys(129, [child, 15, 0, 0, 0, 0]) == 0, 92);
    check(
        info.wait(P_PGID, 0, WEXITED) == 0 && info.child(child, 2, 15),
        93,
    );
    check(info.wait(P_ALL, 0, WEXITED | WNOHANG) == -10, 94);
    let child = sys(220, [SIGCHLD, 0, 0, 0, 0, 0]);
    if child == 0 {
        exit(0);
    }
    check(child > 0, 100);
    // Without WNOWAIT, Linux collects the exit before copying siginfo to userspace.
    check(
        sys(95, [P_PID, child as usize, usize::MAX, WEXITED, 0, 0]) == -14,
        101,
    );
    check(info.wait(P_PID, child as usize, WEXITED) == -10, 102);
    for fd in fds {
        check(sys(57, [fd as usize, 0, 0, 0, 0, 0]) == 0, 95);
    }
}
