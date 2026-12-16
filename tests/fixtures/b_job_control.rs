// SPDX-License-Identifier: GPL-3.0-only
//! Observe job-control transitions from a parent outside the child's process group.
#[cfg(target_arch = "loongarch64")]
#[path = "b_la_orphaned_group.rs"]
mod orphaned;

use super::{
    check, close, finish, fork, pid, pipe, receive, send, set_group, start_thread, sys, sys4, wait,
};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

const SIGCHLD: i32 = 17;
const SIGCONT: i32 = 18;
const SIGSTOP: i32 = 19;
const WNOHANG: isize = 1;
const WSTOPPED: isize = 2;
const WCONTINUED: isize = 8;
const WNOWAIT: isize = 0x0100_0000;
static WORKER_UNBLOCKS: AtomicBool = AtomicBool::new(false);
static HANDLER_TID: AtomicI32 = AtomicI32::new(0);
static LAST_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn handler(number: i32) {
    HANDLER_TID.store(sys(178, 0, 0, 0) as i32, Ordering::Relaxed);
    LAST_SIGNAL.store(number, Ordering::Relaxed);
}

fn install(number: i32, address: usize, flags: usize) -> isize {
    let action = [address, flags, 0];
    sys4(134, number as isize, action.as_ptr() as isize, 0, 8)
}

fn signal(target: isize, number: i32) {
    check(sys(129, target, number as isize, 0) == 0, 132);
}

fn mask(number: i32, how: isize) {
    let mask = 1u64 << (number - 1);
    check(sys4(135, how, (&raw const mask) as isize, 0, 8) == 0, 133);
}

#[cfg(target_arch = "loongarch64")]
fn catch_signals() {
    let addr = handler as *const () as usize;
    for number in 20..=22 {
        check(install(number, addr, 0) == 0, 130);
        signal(pid(), number);
        check(LAST_SIGNAL.swap(0, Ordering::Relaxed) == number, 131);
        check(install(number, 0, 0) == 0, 130);
    }
    check(install(SIGSTOP, addr, 0) == -22, 134);
}

#[repr(align(8))]
struct Info([i32; 32]);

fn child_event(child: isize, flags: isize, code: i32, status: i32) {
    let mut info = Info([-1; 32]);
    check(
        sys4(95, 1, child, info.0.as_mut_ptr() as isize, flags) == 0,
        135,
    );
    check_status(info, child, code, status);
}

fn check_status(info: Info, child: isize, code: i32, status: i32) {
    check(
        info.0[..3] == [SIGCHLD, 0, code]
            && info.0[4..7] == [child as i32, sys(174, 0, 0, 0) as i32, status],
        136,
    );
}

fn check_sigchld(child: isize, code: i32, status: i32, suppressed: bool) {
    let signals = 1u64 << (SIGCHLD - 1);
    // waitid can observe a transition before its SIGCHLD is queued.
    let timeout = [0u64, if suppressed { 10_000_000 } else { 500_000_000 }];
    let mut info = Info([-1; 32]);
    let rc = sys4(
        137,
        (&raw const signals) as isize,
        info.0.as_mut_ptr() as isize,
        timeout.as_ptr() as isize,
        8,
    );
    if suppressed {
        check(rc == -11, 151); // SA_NOCLDSTOP suppresses the notification, but not waitability.
    } else {
        check(rc == SIGCHLD as isize, 152);
        check_status(info, child, code, status);
    }
}

#[cfg(target_arch = "loongarch64")]
fn orphaned_group() {
    let child = fork();
    if child == 0 {
        check(sys(157, 0, 0, 0) == pid(), 153);
        for number in 20..=22 {
            signal(pid(), number);
        }
        finish(53)
    }
    // A new session has no parent in that session, so its orphaned group
    // ignores default terminal stops. SIGSTOP is still unconditional.
    check(wait(child, WSTOPPED) == (child, 53 << 8), 154);
}

// A pipe becomes readable while its reader belongs to the stopped process.
// The worker may complete its read only after the entire process is continued.
extern "C" fn worker(fds: isize) -> ! {
    let input = (fds & 0xffff) as i32;
    let output = (fds >> 16) as i32;
    send(output);
    receive(input);
    if WORKER_UNBLOCKS.load(Ordering::Relaxed) {
        // All threads initially block CONT. Only this thread opens its mask.
        let was_deferred = LAST_SIGNAL.load(Ordering::Relaxed) == 0;
        mask(SIGCONT, 1);
        if !was_deferred
            || LAST_SIGNAL.load(Ordering::Relaxed) != SIGCONT
            || HANDLER_TID.load(Ordering::Relaxed) != sys(178, 0, 0, 0) as i32
        {
            LAST_SIGNAL.store(-1, Ordering::Relaxed);
        }
    }
    send(output);
    finish(0)
}

fn process_is_still_stopped(worker: i32, leader: i32) {
    let mut pollfds = [worker, leader].map(|fd| fd as u64 | (1u64 << 32)); // POLLIN
    let timeout = [0u64, 10_000_000];
    check(
        sys4(
            73,
            pollfds.as_mut_ptr() as isize,
            pollfds.len() as isize,
            timeout.as_ptr() as isize,
            0,
        ) == 0,
        137,
    );
}

fn stop_continue(number: i32) {
    let input = pipe();
    let output = pipe();
    let gate = pipe();
    let leader_progress = pipe();
    let suppress = number == 22;
    mask(SIGCHLD, 0);
    check(
        install(
            SIGCHLD,
            handler as *const () as usize,
            usize::from(suppress),
        ) == 0,
        155,
    );
    let child = fork();
    if child == 0 {
        // The parent's different group in this session keeps the child group non-orphaned.
        check(set_group(0, 0) == 0, 138);
        if number == 20 {
            check(install(SIGCONT, 1, 0) == 0, 139); // Ignoring CONT must still resume the process.
        } else if number == 21 {
            check(install(SIGCONT, handler as *const () as usize, 0) == 0, 139);
            // The worker inherits the blocked signal and later opens its mask.
            mask(SIGCONT, 0);
            WORKER_UNBLOCKS.store(true, Ordering::Relaxed);
        }
        start_thread(worker, (output[1] << 16) | input[0]);
        receive(output[0]);
        signal(pid(), number);
        send(leader_progress[1]);
        receive(gate[0]);
        if number == 21 {
            check(LAST_SIGNAL.load(Ordering::Relaxed) == SIGCONT, 141);
        }
        finish(37)
    }

    for _ in 0..2 {
        child_event(child, WSTOPPED | WNOWAIT, 5, number); // CLD_STOPPED
    }
    check_sigchld(child, 5, number, suppress);
    check(wait(child, WNOHANG).0 == 0, 142);
    if number == 22 {
        child_event(child, WSTOPPED, 5, number);
    } else {
        check(wait(child, WSTOPPED) == (child, (number << 8) | 0x7f), 143);
    }
    check(wait(child, WSTOPPED | WNOHANG).0 == 0, 144);
    send(input[1]);
    process_is_still_stopped(output[0], leader_progress[0]);

    signal(child, SIGCONT);
    child_event(child, WCONTINUED | WNOWAIT, 6, SIGCONT); // CLD_CONTINUED
    check_sigchld(child, 6, SIGCONT, suppress);
    if number == 22 {
        child_event(child, WCONTINUED, 6, SIGCONT);
    } else {
        check(wait(child, WCONTINUED) == (child, 0xffff), 145);
    }
    check(wait(child, WCONTINUED | WNOHANG).0 == 0, 146);
    receive(output[0]);
    receive(leader_progress[0]);
    check(install(SIGCHLD, 0, 0) == 0, 156);
    mask(SIGCHLD, 1);
    send(gate[1]);
    check(wait(child, 0) == (child, 37 << 8), 147);
    for ends in [input, output, gate, leader_progress] {
        ends.into_iter().for_each(close);
    }
}

pub(super) fn verify() {
    stop_continue(SIGSTOP);
    #[cfg(target_arch = "loongarch64")]
    {
        catch_signals();
        orphaned_group();
        orphaned::verify();
        for number in 20..=22 {
            stop_continue(number);
        }
    }
    let child = fork();
    if child == 0 {
        signal(pid(), SIGSTOP);
        finish(148)
    }
    child_event(child, WSTOPPED | WNOWAIT, 5, SIGSTOP);
    signal(child, 9);
    check(wait(child, 0) == (child, 9), 149);

    // Match the foreground shell: consume a stop, then collect the same
    // PID's termination with WUNTRACED. A stop must never reap a child.
    let child = fork();
    if child == 0 {
        signal(pid(), SIGSTOP);
        finish(157);
    }
    check(wait(-1, WSTOPPED) == (child, (SIGSTOP << 8) | 0x7f), 158);
    check(wait(child, WSTOPPED | WNOHANG).0 == 0, 159);
    signal(child, 9);
    check(wait(-1, WSTOPPED) == (child, 9), 160);
    check(wait(child, WSTOPPED | WNOHANG).0 == -10, 161);

    #[cfg(target_arch = "riscv64")]
    let message = b"RV job control: leader and worker stopped, WNOWAIT twice, consumed stop and continue, resumed and killed verified\n";
    #[cfg(target_arch = "loongarch64")]
    let message = b"LA job-control handlers, group stop, blocked and ignored continue, wait4 and waitid verified\n";
    check(
        sys(64, 1, message.as_ptr() as isize, message.len() as isize) == message.len() as isize,
        150,
    );
}
