// SPDX-License-Identifier: GPL-3.0-only
//! Observe private and shared pending queues from two threads with blocked signals.
use super::{Stdout, close, finish, fork, pid, pipe, receive, send, start_thread, sys, sys4, wait};
use core::fmt::Write;
use core::sync::atomic::{AtomicIsize, AtomicU64, AtomicUsize, Ordering::Relaxed};

const USR1: isize = 10;
const USR2: isize = 12;
const RT: isize = 64;
const TEST_SIGNALS: u64 = bit(USR1) | bit(USR2) | bit(RT);
static TID: AtomicIsize = AtomicIsize::new(0);
static WORKER_MASK: AtomicU64 = AtomicU64::new(0);
static HANDLED: AtomicUsize = AtomicUsize::new(0);

const fn bit(signal: isize) -> u64 {
    1 << (signal - 1)
}

// Terminate the entire probe if a worker fails before notifying the waiting leader.
fn require(ok: bool, step: isize) {
    if !ok {
        sys(94, step, 0, 0);
        finish(step)
    }
}

fn pending() -> u64 {
    let mut set = u64::MAX;
    require(sys(136, (&raw mut set) as isize, 8, 0) == 0, 200);
    set
}

fn consume(signal: isize, code: i32) {
    let set = bit(signal);
    let timeout = [0u64; 2];
    let mut info = [0i32; 32];
    require(
        sys4(
            137,
            (&raw const set) as isize,
            info.as_mut_ptr() as isize,
            timeout.as_ptr() as isize,
            8,
        ) == signal
            && info[0] == signal as i32
            && info[2] == code
            && info[4] == pid() as i32,
        201,
    );
}

fn mask(how: isize) {
    let set = TEST_SIGNALS;
    require(sys4(135, how, (&raw const set) as isize, 0, 8) == 0, 202);
}

fn check_copy(expected: u64) {
    for size in 0usize..=8 {
        let mut buf = [0x5au8; 9];
        require(
            sys(136, buf.as_mut_ptr() as isize, size as isize, 0) == 0,
            203,
        );
        require(
            buf[..size] == expected.to_le_bytes()[..size] && buf[size..].iter().all(|&b| b == 0x5a),
            204,
        );
    }
    require(
        sys(136, 0, 0, 0) == 0 && sys(136, 0, 8, 0) == -14 && sys(136, 0, 9, 0) == -22,
        205,
    );
}

extern "C" fn handler(_: i32) {
    HANDLED.fetch_add(1, Relaxed);
}

extern "C" fn worker(fds: isize) -> ! {
    let gate = fds as i32 & 0xffff;
    let ready = (fds >> 16) as i32;
    TID.store(sys(178, 0, 0, 0), Relaxed);
    send(ready);
    receive(gate);

    let set = pending();
    WORKER_MASK.store(set, Relaxed);
    require(set == TEST_SIGNALS && pending() == set, 206);
    // A thread-directed and a process-directed USR1 coexist. The private
    // instance is dequeued first, and only the second wait removes the bit.
    consume(USR1, -6); // SI_TKILL
    require(pending() == set, 207);
    consume(USR1, 0); // SI_USER
    require(pending() == bit(USR2) | bit(RT), 208);
    consume(USR2, -6);
    consume(RT, 0);
    require(pending() == bit(RT), 209);
    send(ready);
    finish(0)
}

// The limit belongs to the receiving process, while pending records are
// charged across all processes with the same real UID.
fn check_quota() {
    const SIGPENDING: isize = 11;
    let mut original = [0usize; 2];
    require(
        sys(163, SIGPENDING, original.as_mut_ptr() as isize, 0) == 0,
        227,
    );
    let set_soft = |soft| {
        let limits = [soft, original[1]];
        require(sys(164, SIGPENDING, limits.as_ptr() as isize, 0) == 0, 228);
    };
    let me = pid();
    // A dropped-privilege child cannot signal the root parent by forging si_uid.
    let denied = fork();
    if denied == 0 {
        let mut forged = [0i32; 32];
        forged[2] = -1;
        require(sys(146, 1001, 0, 0) == 0, 114);
        require(sys(138, me, RT, forged.as_ptr() as isize) == -1, 115);
        finish(0);
    }
    require(wait(denied, 0) == (denied, 0), 116);
    mask(0);
    set_soft(1);
    let gate = pipe();
    let child = fork();
    if child == 0 {
        close(gate[1]);
        receive(gate[0]);
        finish(0);
    }
    close(gate[0]);
    set_soft(0);
    require(sys(131, child, child, RT) == 0, 229);
    set_soft(1);
    require(sys(131, me, me, RT) == -11, 230);
    send(gate[1]);
    close(gate[1]);
    require(wait(child, 0) == (child, 0), 231);

    // Exit freed the child's record. Dequeuing frees another record for tkill.
    require(sys(131, me, me, RT) == 0 && sys(130, me, RT, 0) == -11, 232);
    consume(RT, -6);
    require(sys(130, me, RT, 0) == 0, 233);
    consume(RT, -6);

    set_soft(0);
    let mut queue = [0i32; 32];
    queue[2] = -1;
    require(sys(138, me, RT, queue.as_ptr() as isize) == -11, 113);
    require(sys(131, me, me, 0) == 0 && sys(131, me, me, RT) == -11, 234);
    require(sys(131, me, me, USR1) == 0, 235);
    for _ in 0..2 {
        require(sys(129, me, RT, 0) == 0, 236);
    }
    require(pending() == bit(USR1) | bit(RT), 237);
    // kill retains a pending RT notification even when no queue entry fits.
    let timeout = [0u64; 2];
    for sig in [USR1, RT] {
        let set = bit(sig);
        require(
            sys4(
                137,
                (&raw const set) as isize,
                0,
                timeout.as_ptr() as isize,
                8,
            ) == sig,
            238,
        );
    }
    require(pending() == 0, 239);
    set_soft(original[0]);
    mask(1);
    require(
        writeln!(
            Stdout,
            "LA sigpending UID quota, target limit, exit, dequeue and kill fallback verified"
        )
        .is_ok(),
        240,
    );
}

// Check the suspended mask inside the handler and the original mask after
// sigreturn, for both an already-pending signal and an expiring real timer.
fn check_suspend() {
    const ALRM: isize = 14;
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static IN_HANDLER: AtomicU64 = AtomicU64::new(0);
    fn blocked() -> u64 {
        let mut set = 0;
        require(sys4(135, 0, 0, (&raw mut set) as isize, 8) == 0, 240);
        set
    }
    extern "C" fn alarm_handler(_: i32) {
        IN_HANDLER.store(blocked(), Relaxed);
        COUNT.fetch_add(1, Relaxed);
    }

    let base = bit(ALRM) | bit(USR1);
    let temporary = bit(USR2);
    let extra = bit(RT);
    let action = [
        alarm_handler as *const () as usize,
        0x10000000,
        extra as usize,
    ]; // SA_RESTART
    require(sys4(134, ALRM, action.as_ptr() as isize, 0, 8) == 0, 241);
    let original = blocked();
    require(sys4(135, 2, (&raw const base) as isize, 0, 8) == 0, 242);
    require(
        sys(133, (&raw const temporary) as isize, 7, 0) == -22
            && sys(133, 0, 8, 0) == -14
            && blocked() == base,
        243,
    );

    // Verify readback and cancel while the first deadline is still far away.
    let long = [0i64, 0, 60, 0];
    let disarm = [0i64; 4];
    let mut readback = [0i64; 4];
    require(
        sys(103, 0, long.as_ptr() as isize, 0) == 0
            && sys(102, 0, readback.as_mut_ptr() as isize, 0) == 0
            && readback[2] > 0
            && readback[2] <= 60,
        244,
    );
    require(
        sys(
            103,
            0,
            disarm.as_ptr() as isize,
            readback.as_mut_ptr() as isize,
        ) == 0
            && readback[2] > 0
            && sys(102, 0, readback.as_mut_ptr() as isize, 0) == 0
            && readback == disarm,
        245,
    );

    for round in 1..=2 {
        if round == 1 {
            require(
                sys(129, pid(), ALRM, 0) == 0 && pending() & bit(ALRM) != 0,
                246,
            );
        } else {
            let short = [0i64, 0, 0, 30_000];
            require(sys(103, 0, short.as_ptr() as isize, 0) == 0, 247);
        }
        require(
            sys(133, (&raw const temporary) as isize, 8, 0) == -4
                && COUNT.load(Relaxed) == round
                && IN_HANDLER.load(Relaxed) == temporary | bit(ALRM) | extra
                && blocked() == base,
            248,
        );
    }
    require(sys4(135, 2, (&raw const original) as isize, 0, 8) == 0, 249);
    require(
        writeln!(
            Stdout,
            "LA sigsuspend pending and timer EINTR, handler mask and restored mask verified"
        )
        .is_ok(),
        250,
    );
}

// A worker TID must address the shared queue, so the leader can consume
// these records while the worker sleeps. Check both halves of si_value.
fn check_queued(tid: isize) {
    let mut record = [0i32; 32];
    record[..8].copy_from_slice(&[1, 42, -1, 0, pid() as i32, 71, 0, -17]);
    let ptr = record.as_ptr() as isize;
    require(sys(138, tid, RT, 0) == -14, 101);
    require(sys(138, 0, RT, ptr) == -3, 102);
    require(sys(138, tid, 65, ptr) == -22, 103);
    require(sys(138, tid, 0, ptr) == 0 && pending() == 0, 104);
    for code in [0, -6, 128] {
        record[2] = code;
        require(sys(138, tid, RT, ptr) == -1, 105);
    }
    record[2] = -100;
    record[31] = 1;
    require(sys(138, tid, RT, ptr) == -7, 106);
    record[2] = -1;
    for value in [91, 92] {
        record[6] = value;
        require(sys(138, tid, RT, ptr) == 0, 107);
    }
    for value in [91, 92] {
        let set = bit(RT);
        let timeout = [0u64; 2];
        let mut out = [0i32; 32];
        require(
            sys4(
                137,
                (&raw const set) as isize,
                out.as_mut_ptr() as isize,
                timeout.as_ptr() as isize,
                8,
            ) == RT,
            108,
        );
        require(
            out[..8] == [RT as i32, 42, -1, 0, pid() as i32, 71, value, -17],
            109,
        );
        require(out[8..].iter().all(|v| *v == 0), 110);
    }
    require(pending() == 0, 111);
    require(
        writeln!(Stdout, "LA queued siginfo FIFO and sigval64 verified").is_ok(),
        112,
    );
}

pub(super) fn verify() {
    require(pending() == 0, 210);
    let action = [handler as *const () as usize, 0, 0];
    require(sys4(134, USR1, action.as_ptr() as isize, 0, 8) == 0, 211);
    mask(0); // SIG_BLOCK; the new thread inherits the mask.
    let gate = pipe();
    let ready = pipe();
    start_thread(worker, (ready[1] << 16) | gate[0]);
    receive(ready[0]);
    let tid = TID.load(Relaxed);
    require(tid > 0 && tid != pid(), 212);
    check_queued(tid);

    for sig in [USR1, USR1, RT, RT] {
        require(sys(129, pid(), sig, 0) == 0, 213);
    }
    for (target, sig) in [(tid, USR2), (tid, USR1), (pid(), USR1)] {
        require(sys(131, pid(), target, sig) == 0, 214);
    }
    let leader = pending();
    require(leader == bit(USR1) | bit(RT) && pending() == leader, 215);
    check_copy(leader);
    send(gate[1]);
    receive(ready[0]);
    // The worker consumed the process-wide USR1 and one of two RT entries.
    // The leader still owns its private USR1 and can consume the last shared RT.
    require(pending() == leader, 216);
    consume(RT, 0);
    require(pending() == bit(USR1) && HANDLED.load(Relaxed) == 0, 217);
    mask(1); // SIG_UNBLOCK
    require(pending() == 0 && HANDLED.load(Relaxed) == 1, 218);

    // Changing disposition flushes both queues. A new ignored signal can
    // still be observed while blocked, until unblocking discards it.
    mask(0);
    require(
        sys(129, pid(), USR1, 0) == 0 && sys(131, pid(), pid(), USR1) == 0,
        222,
    );
    require(pending() == bit(USR1), 223);
    let ignore = [1usize, 0, 0];
    require(
        sys4(134, USR1, ignore.as_ptr() as isize, 0, 8) == 0 && pending() == 0,
        224,
    );
    require(
        sys(131, pid(), pid(), USR1) == 0 && pending() == bit(USR1),
        225,
    );
    mask(1);
    require(pending() == 0 && HANDLED.load(Relaxed) == 1, 226);

    for fd in [gate[0], gate[1], ready[0], ready[1]] {
        close(fd);
    }
    check_quota();
    check_suspend();
    let reset = [0usize; 3];
    require(sys4(134, USR1, reset.as_ptr() as isize, 0, 8) == 0, 219);
    require(
        writeln!(
            Stdout,
            "LA sigpending leader={leader:#018x} worker={:#018x}",
            WORKER_MASK.load(Relaxed)
        )
        .is_ok(),
        220,
    );
    require(
        writeln!(
            Stdout,
            "LA sigpending private and shared signals, realtime queue and short copies verified"
        )
        .is_ok(),
        221,
    );
}
