// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the suite timer's ownership transitions without privileged CSRs.
use std::cell::Cell;

#[path = "../kernel/src/la/dispatch_timer.rs"]
mod dispatch_timer;
use dispatch_timer::DispatchTimer;

const MAX_TICKS: usize = 1024;
thread_local! {
    static NOW: Cell<u64> = const { Cell::new(100) };
    static INTERVAL: Cell<Option<usize>> = const { Cell::new(None) };
    static ARMS: Cell<usize> = const { Cell::new(0) };
}

fn ticks() -> u64 {
    NOW.get()
}
fn arm(interval: usize) {
    assert_eq!(INTERVAL.replace(Some(interval.max(4))), None);
    ARMS.set(ARMS.get() + 1);
}
fn stop() {
    assert!(INTERVAL.take().is_some());
}

#[test]
fn syscall_returns_do_not_restart_the_slice() {
    let mut timer = DispatchTimer::default();
    timer.arm_until(300);
    for now in 101..300 {
        NOW.set(now);
        timer.arm_until(300);
    }
    assert_eq!(ARMS.get(), 1);
    NOW.set(300);
    timer.arm_until(300);
    assert_eq!(ARMS.get(), 2);
    assert_eq!(INTERVAL.get(), Some(4));
}

#[test]
fn new_peer_and_removal_replace_the_alarm() {
    let mut timer = DispatchTimer::default();
    timer.arm_until(900);
    NOW.set(120);
    timer.arm_until(200);
    assert_eq!(INTERVAL.get(), Some(80));
    timer.arm_until(900);
    assert_eq!(INTERVAL.get(), Some(780));
    timer.cancel();
    timer.cancel();
    assert_eq!(INTERVAL.get(), None);
    timer.arm_until(900);
    assert_eq!(ARMS.get(), 4);
    drop(timer);
    assert_eq!(INTERVAL.get(), None);
}

#[test]
fn clamped_and_past_deadlines_cannot_reuse_an_expired_alarm() {
    let mut timer = DispatchTimer::default();
    timer.arm_until(u64::MAX);
    assert_eq!(INTERVAL.get(), Some(MAX_TICKS));
    NOW.set(100 + MAX_TICKS as u64);
    timer.arm_until(u64::MAX);
    assert_eq!(ARMS.get(), 2);
    timer.arm_until(1);
    assert_eq!(INTERVAL.get(), Some(4));
    NOW.set(u64::MAX - 9);
    timer.arm_until(u64::MAX);
    assert_eq!(INTERVAL.get(), Some(9));
}
