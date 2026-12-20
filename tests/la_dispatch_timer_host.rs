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
fn new_peer_advances_but_removal_can_keep_an_earlier_alarm() {
    let mut timer = DispatchTimer::default();
    timer.arm_until(900);
    NOW.set(120);
    timer.arm_until(200);
    assert_eq!(INTERVAL.get(), Some(80));
    timer.arm_until(900);
    assert_eq!(INTERVAL.get(), Some(80));
    assert_eq!(ARMS.get(), 2);
    // An interrupt pending at the old, earlier deadline cannot be reused.
    NOW.set(200);
    timer.arm_until(900);
    assert_eq!(INTERVAL.get(), Some(700));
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
    NOW.set(101);
    timer.arm_until(u64::MAX);
    assert_eq!(ARMS.get(), 1);
    NOW.set(100 + MAX_TICKS as u64);
    timer.arm_until(u64::MAX);
    assert_eq!(ARMS.get(), 2);
    timer.arm_until(1);
    assert_eq!(INTERVAL.get(), Some(4));
    NOW.set(u64::MAX - 9);
    timer.arm_until(u64::MAX);
    assert_eq!(INTERVAL.get(), Some(9));
}

#[path = "../kernel/src/la_suite_idle.rs"]
mod idle;

#[test]
fn idle_accounts_for_repeated_late_wakes_but_never_polls_the_entire_wait() {
    let mut estimator = idle::IdleLatency::new(1_000_000);
    for _ in 0..40 {
        estimator.observe(1_000, 1_680);
    }
    // With a stable 680 us hardware lag, compensate to within 100 us for
    // longer waits. For a 1 ms sleep leave at least half to the timer.
    let long = estimator.arm_at(10, 10_010);
    assert!((9_260..=9_430).contains(&long));
    assert!((500..=600).contains(&estimator.arm_at(0, 1_000)));
    estimator.observe(1_000, 900);
    assert_eq!(estimator.arm_at(10, 10_010), long);
}

#[test]
fn idle_allows_for_jitter_without_a_fixed_spin_floor() {
    let mut estimator = idle::IdleLatency::new(1_000_000);
    for i in 0..60 {
        estimator.observe(0, if i % 2 == 0 { 160 } else { 240 });
    }
    let lead = 2000 - estimator.arm_at(0, 2000);
    assert!((240..=270).contains(&lead));
}

#[test]
fn long_idle_allows_for_late_wakes_without_burning_short_sleeps() {
    let mut estimator = idle::IdleLatency::new(1_000_000);
    for _ in 0..40 {
        estimator.observe(100, 340);
    }
    let lead = |span| span - estimator.arm_at(0, span);
    assert!(lead(1_000) < 315);
    assert!(lead(25_000) >= 380);
    assert!((500..=550).contains(&lead(100_000)));
    for _ in 0..50 {
        estimator.observe(100, 100);
    }
    assert_eq!(100_000 - estimator.arm_at(0, 100_000), 0);
}

#[test]
fn idle_keeps_headroom_between_bursts_and_recovers_afterwards() {
    let mut timer = idle::IdleLatency::new(1_000_000);
    let lead = |timer: &idle::IdleLatency| 1000 - timer.arm_at(0, 1000);
    for _ in 0..32 {
        timer.observe(0, 100);
    }
    let steady = lead(&timer);
    for _ in 0..4 {
        timer.observe(0, 600);
        for _ in 0..3 {
            timer.observe(0, 100);
        }
        // The EWMA alone forgets most of a burst before the next late wake.
        assert!((350..=500).contains(&lead(&timer)));
        let before = lead(&timer);
        timer.observe(10, 9);
        assert_eq!(lead(&timer), before);
    }
    for _ in 0..48 {
        timer.observe(0, 100);
    }
    assert!(lead(&timer).abs_diff(steady) <= 4);
}
