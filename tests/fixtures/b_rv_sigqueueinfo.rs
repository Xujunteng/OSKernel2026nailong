// SPDX-License-Identifier: GPL-3.0-only
//! RV64 rt_sigqueueinfo: verify queued data through a handler and a synchronous waiter.
use super::{Stdout, check, close, finish, pid, pipe, receive, send, start_thread, sys, sys4};
use core::fmt::Write;
use core::sync::atomic::{AtomicIsize, AtomicU64, Ordering::SeqCst};

const USR1: isize = 10;
const RT: isize = 64;
const VALUE: u64 = 0xfedc_ba98_7654_3210;
static HANDLED: AtomicU64 = AtomicU64::new(0);
static TID: AtomicIsize = AtomicIsize::new(0);

#[repr(C)]
#[derive(Default)]
struct QueuedInfo {
    signo: i32,
    errno: i32,
    code: i32,
    align: i32,
    sender: i32,
    uid: u32,
    value: u64,
    reserved: [u64; 12],
}
const _: () = assert!(size_of::<QueuedInfo>() == 128);

impl QueuedInfo {
    fn for_signal(signal: isize, value: u64) -> Self {
        Self {
            signo: signal as i32,
            errno: 7, // A nonzero si_errno must be preserved as caller data.
            code: -1, // SI_QUEUE
            sender: pid() as i32,
            uid: sys(174, 0, 0, 0) as u32,
            value,
            ..Self::default()
        }
    }

    fn has_sender(&self, signal: isize) -> bool {
        self.signo == signal as i32
            && self.errno == 7
            && self.code == -1
            && self.sender == pid() as i32
            && self.uid == sys(174, 0, 0, 0) as u32
    }

    fn poll(&mut self, signal: isize) -> isize {
        let mask = 1u64 << (signal - 1);
        let timeout = [0u64; 2];
        sys4(
            137,
            (&raw const mask) as isize,
            self as *mut Self as isize,
            timeout.as_ptr() as isize,
            8,
        )
    }

    fn send_to(&self, target: isize, signal: isize) -> isize {
        sys(138, target, signal, self as *const Self as isize)
    }
}

extern "C" fn handle(signal: isize, info: *const QueuedInfo, context: usize) {
    if signal == USR1 && context != 0 && !info.is_null() {
        // SA_SIGINFO supplies this aligned siginfo_t for the duration of the handler.
        let info = unsafe { &*info };
        if info.has_sender(USR1) {
            HANDLED.store(info.value, SeqCst);
        }
    }
}

extern "C" fn blocked_worker(fds: isize) -> ! {
    TID.store(sys(178, 0, 0, 0), SeqCst);
    send((fds >> 16) as i32);
    receive((fds & 0xffff) as i32);
    finish(0)
}

pub(super) fn verify() {
    let me = pid();
    let mut old_action = [0usize; 4];
    let action = [handle as *const () as usize, 4, 0]; // SA_SIGINFO
    check(
        sys4(
            134,
            USR1,
            action.as_ptr() as isize,
            old_action.as_mut_ptr() as isize,
            8,
        ) == 0,
        180,
    );
    let info = QueuedInfo::for_signal(USR1, VALUE);
    check(
        info.send_to(me, USR1) == 0 && HANDLED.load(SeqCst) == VALUE,
        181,
    );
    check(
        sys4(134, USR1, old_action.as_ptr() as isize, 0, 8) == 0,
        182,
    );

    check(
        sys(138, me, 0, 0) == -14 && info.send_to(me, 65) == -22,
        183,
    );
    check(
        info.send_to(i32::MAX as isize, 0) == -3 && info.send_to(me, 0) == 0,
        184,
    );

    let mut unknown = QueuedInfo::for_signal(USR1, 0);
    unknown.code = -99;
    unknown.reserved[11] = 1;
    check(unknown.send_to(me, 0) == -7, 197); // E2BIG for an unknown layout with a nonzero extension.

    let mask = (1u64 << (RT - 1)) | (1u64 << (USR1 - 1));
    let mut old_mask = 0u64;
    check(
        sys4(
            135,
            0,
            (&raw const mask) as isize,
            (&raw mut old_mask) as isize,
            8,
        ) == 0,
        185,
    );
    let mut limit = [0usize; 2];
    check(sys(163, 11, limit.as_mut_ptr() as isize, 0) == 0, 186);
    let set_limit = |soft| {
        let value = [soft, limit[1]];
        check(sys(164, 11, value.as_ptr() as isize, 0) == 0, 187);
    };

    // Standard signals coalesce, keeping the first siginfo. Use a different
    // si_signo in the buffer to verify that the syscall argument takes precedence.
    let mut standard = QueuedInfo::for_signal(RT, VALUE);
    check(standard.send_to(me, USR1) == 0, 198);
    standard.value = !VALUE;
    check(standard.send_to(me, USR1) == 0, 199);
    let mut got = QueuedInfo::default();
    check(
        got.poll(USR1) == USR1 && got.has_sender(USR1) && got.value == VALUE,
        200,
    );
    check(got.poll(USR1) == -11, 201);

    // Both threads block RT. Addressing the worker by TID still queues for its
    // process: the leader must be able to take the record via rt_sigtimedwait.
    let ready = pipe();
    let release = pipe();
    start_thread(blocked_worker, (ready[1] << 16) | release[0]);
    receive(ready[0]);
    let worker = TID.load(SeqCst);
    check(worker > 0 && worker != me, 188);
    let mut queued = QueuedInfo::for_signal(RT, VALUE);
    queued.code = -6; // SI_TKILL cannot be supplied when addressing another TID.
    check(queued.send_to(worker, RT) == -1, 189);
    queued.code = -1;
    set_limit(0);
    check(queued.send_to(worker, RT) == -11, 190);
    // No siginfo slots. Both process and thread queues can still have
    // pending bits. Dequeue one, then check the other queue in isolation.
    check(standard.send_to(me, USR1) == 0, 202);
    check(sys(131, me, me, USR1) == 0, 203);
    check(got.poll(USR1) == USR1, 204);
    check(got.poll(USR1) == USR1, 205);
    check(got.poll(USR1) == -11, 206);
    check(sys(131, me, me, USR1) == 0, 207);
    check(got.poll(USR1) == USR1 && got.poll(USR1) == -11, 208);
    set_limit(2);
    for value in [VALUE, !VALUE] {
        queued.value = value;
        check(queued.send_to(worker, RT) == 0, 191);
    }
    check(queued.send_to(worker, RT) == -11, 192);
    for value in [VALUE, !VALUE] {
        check(
            got.poll(RT) == RT && got.has_sender(RT) && got.value == value,
            193,
        );
    }
    check(got.poll(RT) == -11, 194);
    set_limit(limit[0]);
    check(sys4(135, 2, (&raw const old_mask) as isize, 0, 8) == 0, 195);
    send(release[1]);
    while sys(130, worker, 0, 0) == 0 {
        sys(124, 0, 0, 0);
    }
    ready.into_iter().chain(release).for_each(close);
    check(
        writeln!(
            Stdout,
            "RV sigqueueinfo handler, shared FIFO, sigval64, sender, errno and quota verified"
        )
        .is_ok(),
        196,
    );
}
