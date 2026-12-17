// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the same nice, credential and process-limit code as both ports.
#[allow(dead_code)]
#[path = "../common/linux_credentials.rs"]
mod linux_credentials;
#[path = "../common/linux_priority.rs"]
mod linux_priority;
#[allow(dead_code)]
#[path = "../common/linux_rlimit.rs"]
mod linux_rlimit;

use linux_credentials::{CAP_SYS_NICE, Credentials};
use linux_priority::{Request, checked_nice, child_nice};
use linux_rlimit::{Limit, Limits};

fn user(uid: usize) -> Credentials {
    let mut c = Credentials::ROOT;
    c.syscall(
        146,
        [uid, 0, 0, 0, 0, 0],
        11,
        |_, _| Err(-14),
        |_, _| Err(-14),
        |_| None,
    )
    .unwrap();
    c
}

#[test]
fn linux_int_arguments_clamp_and_return_the_raw_priority() {
    let root = Credentials::ROOT;
    let mut nice = 0;
    for (which, who) in [(0, 11), (1, 7), (2, 0)] {
        for value in core::iter::once(i32::MIN).chain(-21..=20).chain([i32::MAX]) {
            let high = 1usize << 32;
            let args = [which | high, who | high, value as u32 as usize, 0, 0, 0];
            let mut set = Request::new(140, args, 11, 7, &root).unwrap();
            set.visit(11, 7, &root, 0, &mut nice);
            assert_eq!(set.finish(), Ok(0));
            let mut get = Request::new(141, [which, 0, 0, 0, 0, 0], 11, 7, &root).unwrap();
            get.visit(11, 7, &root, 0, &mut nice);
            assert_eq!(get.finish(), Ok(20 - value.clamp(-20, 19) as isize));
        }
    }
}

#[test]
fn bad_selector_and_missing_ids_leave_all_targets_unchanged() {
    let root = Credentials::ROOT;
    let mut nice = 4;
    for id in [140, 141] {
        for which in [usize::MAX, 3] {
            assert!(matches!(
                Request::new(id, [which, 0, 0, 0, 0, 0], 11, 7, &root),
                Err(-22)
            ));
        }
        for which in 0..=2 {
            for who in [usize::MAX, 88] {
                let mut call = Request::new(id, [which, who, 0, 0, 0, 0], 11, 7, &root).unwrap();
                call.visit(11, 7, &root, 0, &mut nice);
                assert_eq!(call.finish(), Err(-3));
                assert_eq!(nice, 4);
            }
        }
    }
}

#[test]
fn zero_means_caller_thread_group_or_real_uid_and_get_takes_best() {
    let mut caller = user(42);
    caller.uid.effective = 43;
    let peer = user(43);
    for (which, who, best) in [(0, 0, 7), (0, 12, 4), (1, 0, -2), (2, 0, -5), (2, 43, -2)] {
        let mut get = Request::new(141, [which, who, 0, 0, 0, 0], 11, 7, &caller).unwrap();
        for (tid, pgid, cred, mut nice) in [
            (11, 7, &caller, 7),
            (12, 7, &caller, 4),
            (15, 7, &peer, -2),
            (16, 8, &caller, -5),
        ] {
            get.visit(tid, pgid, cred, 0, &mut nice);
        }
        assert_eq!(get.finish(), Ok(20 - best));
    }
}

#[test]
fn denied_boost_and_foreign_supervisor_have_different_errors() {
    let caller = user(65534);
    let mut nice = 0;
    let mut supervisor = 0;
    for (which, who, errno) in [(0, 0, -13), (1, 0, -13), (0, 1, -1)] {
        let args = [which, who, (-2i32) as usize, 0, 0, 0];
        let mut set = Request::new(140, args, 11, 7, &caller).unwrap();
        set.visit_supervisor(1, &mut supervisor);
        set.visit(11, 7, &caller, 0, &mut nice);
        assert_eq!(set.finish(), Err(errno));
        assert_eq!((nice, supervisor), (0, 0));
    }
}

#[test]
fn group_denials_do_not_mask_errors_or_roll_back_other_threads() {
    let caller = user(42);
    let mut values = [1, 2, 3, 4];
    let mut set = Request::new(140, [1, 0, 9, 0, 0, 0], 11, 7, &caller).unwrap();
    set.visit(11, 7, &caller, 0, &mut values[0]);
    set.visit(12, 7, &user(43), 0, &mut values[1]);
    set.visit(13, 7, &caller, 0, &mut values[2]);
    set.visit(14, 8, &caller, 0, &mut values[3]);
    assert_eq!(set.finish(), Err(-1));
    assert_eq!(values, [9, 2, 9, 4]);

    let root = Credentials::ROOT;
    let mut set = Request::new(140, [2, 42, 6, 0, 0, 0], 1, 1, &root).unwrap();
    set.visit(11, 7, &caller, 0, &mut values[0]);
    set.visit(12, 7, &user(43), 0, &mut values[1]);
    set.visit(14, 8, &caller, 0, &mut values[3]);
    assert_eq!(set.finish(), Ok(0));
    assert_eq!(values, [6, 2, 9, 6]);
}

#[test]
fn effective_uid_capability_and_target_limit_are_distinct() {
    let caller = user(42);
    let mut target = user(43);
    assert_eq!(checked_nice(&caller, &target, 40, 0, -2), Err(-1));
    target.uid.effective = 42;
    assert_eq!(checked_nice(&caller, &target, 0, 0, 1), Ok(1));
    assert_eq!(checked_nice(&caller, &target, 0, 1, 1), Ok(1));
    assert_eq!(checked_nice(&caller, &target, 0, 0, -2), Err(-13));
    assert_eq!(checked_nice(&caller, &Credentials::ROOT, 0, 0, -2), Err(-1));
    let mut limits = Limits::new(1, 1, 1, 1);
    assert_eq!(limits.apply(13, None, false).unwrap().soft, 0);
    assert!(matches!(
        limits.apply(13, Some(Limit::fixed(22)), false),
        Err(-1)
    ));
    limits.apply(13, Some(Limit::fixed(22)), true).unwrap();
    assert_eq!(
        checked_nice(&caller, &target, limits.nice.soft, 0, -2),
        Ok(-2)
    );
    assert_eq!(
        checked_nice(&caller, &target, limits.nice.soft, 0, -3),
        Err(-13)
    );
    let mut reduced = Credentials::ROOT;
    reduced.effective &= !CAP_SYS_NICE;
    assert_eq!(checked_nice(&reduced, &reduced, 0, 0, -1), Err(-13));
    reduced.permitted &= !CAP_SYS_NICE;
    assert_eq!(checked_nice(&reduced, &Credentials::ROOT, 0, 0, 1), Err(-1));
    let mut privileged = caller;
    privileged.effective = CAP_SYS_NICE;
    privileged.permitted = CAP_SYS_NICE;
    assert_eq!(
        checked_nice(&privileged, &Credentials::ROOT, 0, 0, -20),
        Ok(-20)
    );
}

#[test]
fn reset_on_fork_only_drops_boosts_or_resets_fifo() {
    for nice in -20..=19 {
        assert_eq!(child_nice(nice, false, false), nice);
        assert_eq!(child_nice(nice, true, false), nice);
        assert_eq!(child_nice(nice, false, true), nice.max(0));
        assert_eq!(child_nice(nice, true, true), 0);
    }
}
