// SPDX-License-Identifier: GPL-3.0-only
//! A stopped group receives SIGHUP and resumes when its last external parent exits.
use super::super::{
    check, close, finish, fork, pid, pipe, receive, send, set_group, sys, sys4, wait,
};
use core::sync::atomic::{AtomicBool, Ordering};

static HANGUP: AtomicBool = AtomicBool::new(false);

extern "C" fn hangup(_: i32) {
    HANGUP.store(true, Ordering::Relaxed);
}

pub(super) fn verify() {
    let report = pipe();
    let parent = fork();
    if parent == 0 {
        close(report[0]);
        let child = fork();
        if child == 0 {
            check(set_group(0, 0) == 0, 151);
            let action = [hangup as *const () as usize, 0, 0];
            check(sys4(134, 1, action.as_ptr() as isize, 0, 8) == 0, 152);
            check(sys(129, pid(), 19, 0) == 0, 153); // Default SIGSTOP.
            check(HANGUP.load(Ordering::Relaxed), 154);
            send(report[1]);
            finish(0);
        }
        close(report[1]);
        check(wait(child, 2) == (child, 19 << 8 | 0x7f), 155);
        // No user process sends SIGCONT. This exit makes the child's group orphaned.
        finish(0);
    }
    close(report[1]);
    check(wait(parent, 0) == (parent, 0), 156);
    receive(report[0]);
    close(report[0]);
}
