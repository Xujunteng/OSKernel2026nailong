// SPDX-License-Identifier: GPL-3.0-only
//! Check wait4's LP64 rusage against CPU time reported by times(2).
use super::{
    Stdout, check, close, finish, fork, pid, pipe, receive, send, start_thread, sys, sys4, wait,
};
use core::fmt::Write;

fn times() -> [i64; 4] {
    let mut tms = [-1; 4];
    check(sys(153, tms.as_mut_ptr() as isize, 0, 0) >= 0, 101);
    tms
}

extern "C" fn burn_cpu(_: isize) -> ! {
    // Use CPU ticks so host scheduling delays do not count towards either target.
    loop {
        for i in 0..8192u32 {
            core::hint::black_box(i.wrapping_mul(37));
        }
        for _ in 0..32 {
            check(pid() > 0, 102);
        }
        let [user, system, ..] = times();
        if user >= 2 && system >= 1 {
            finish(0);
        }
    }
}

fn timeval_us(seconds: i64, micros: i64) -> i64 {
    check(seconds >= 0 && (0..1_000_000).contains(&micros), 103);
    seconds * 1_000_000 + micros
}

#[cfg(target_arch = "riscv64")]
fn children_usage_us() -> [i64; 2] {
    let mut usage = [-1i64; 18];
    check(sys(165, -1, usage.as_mut_ptr() as isize, 0) == 0, 119);
    [
        timeval_us(usage[0], usage[1]),
        timeval_us(usage[2], usage[3]),
    ]
}

pub(super) fn verify() {
    let gate = pipe();
    let before = times();
    #[cfg(target_arch = "riscv64")]
    let before_us = children_usage_us();
    let child = fork();
    if child == 0 {
        receive(gate[0]);
        let grandchild = fork();
        if grandchild == 0 {
            // The CPU workload lives in a worker, including if the leader exits first.
            start_thread(burn_cpu, 0);
            finish(0);
        }
        check(wait(grandchild, 0) == (grandchild, 0), 104);
        let own = times();
        check(own[2] >= 2 && own[3] >= 1, 105);
        finish(37);
    }

    // Two timevals followed by fourteen longs; the extra word is a write guard.
    let mut usage = [-1i64; 19];
    let mut status = -1i32;
    let status_ptr = (&raw mut status) as isize;
    let usage_ptr = usage.as_mut_ptr() as isize;
    check(sys4(260, child, status_ptr, 1, usage_ptr) == 0, 106);
    check(status == -1 && usage == [-1; 19], 107);
    send(gate[1]);

    // Observe the exit without transferring its usage to the waiting parent.
    const WEXITED_WNOWAIT: isize = 4 | 0x0100_0000;
    check(sys4(95, 1, child, 0, WEXITED_WNOWAIT) == 0, 120);
    check(times()[2..] == before[2..], 121);
    #[cfg(target_arch = "riscv64")]
    check(children_usage_us() == before_us, 122);

    check(sys4(260, child, -1, 0, usage_ptr) == -14, 108);
    check(times()[2..] == before[2..], 109);
    check(
        sys4(260, child, status_ptr, 0, usage_ptr) == child && status == 37 << 8,
        110,
    );
    check(
        usage[4..18].iter().all(|&val| val >= 0) && usage[18] == -1,
        111,
    );
    let user = timeval_us(usage[0], usage[1]);
    let system = timeval_us(usage[2], usage[3]);
    let after = times();
    let user_ticks = after[2] - before[2];
    let system_ticks = after[3] - before[3];
    // Each times() counter rounds down to a multiple of 10 ms.
    check(user >= 20_000 && system >= 10_000, 112);
    check((user_ticks * 10_000 - user).abs() <= 10_000, 113);
    check((system_ticks * 10_000 - system).abs() <= 10_000, 114);
    check(wait(child, 0).0 == -10 && times()[2..] == after[2..], 115);
    #[cfg(target_arch = "riscv64")]
    {
        // Both interfaces round down to microseconds. Subtracting two cumulative
        // values can therefore differ from this child's rounded value by one.
        let after_us = children_usage_us();
        check((after_us[0] - before_us[0] - user).abs() <= 1, 123);
        check((after_us[1] - before_us[1] - system).abs() <= 1, 124);
    }
    #[cfg(target_arch = "riscv64")]
    let arch = "RV";
    #[cfg(target_arch = "loongarch64")]
    let arch = "LA";
    check(writeln!(Stdout, "{arch} wait4 rusage user_us={user} system_us={system} children_user_ticks={user_ticks} children_system_ticks={system_ticks}").is_ok(), 116);
    let bad_usage = fork();
    if bad_usage == 0 {
        finish(49);
    }
    status = -1;
    check(
        sys4(260, bad_usage, status_ptr, 0, -1) == -14 && status == 49 << 8,
        117,
    );
    check(wait(bad_usage, 0).0 == -10, 118);
    gate.into_iter().for_each(close);
}
