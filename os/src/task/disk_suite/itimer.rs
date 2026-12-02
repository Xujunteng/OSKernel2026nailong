// SPDX-License-Identifier: GPL-3.0-only
//! Linux ITIMER_REAL: one monotonic interval timer per process, shared by its threads.
use super::{current_task, signals};
use crate::{disk, mm::copy_to_user, sync::UPSafeCell, timer};
use alloc::vec::Vec;

#[derive(Clone, Copy)]
struct Timer {
    tgid: usize,
    deadline: usize,
    interval: usize,
    awaiting_signal: bool,
}

// SAFETY: all timer mutations run on the boot hart; no borrow crosses a context switch.
static TIMERS: UPSafeCell<Vec<Timer>> = unsafe { UPSafeCell::new(Vec::new()) };

pub(crate) fn next() -> Option<usize> {
    TIMERS
        .exclusive_access()
        .iter()
        .filter(|t| !t.awaiting_signal)
        .map(|t| t.deadline)
        .min()
}

pub(crate) fn cancel(tgid: usize) {
    TIMERS.exclusive_access().retain(|t| t.tgid != tgid);
}

pub(crate) fn clear() {
    TIMERS.exclusive_access().clear();
}

fn advance(t: &mut Timer, now: usize) {
    // Keep the initial phase. Standard SIGALRM coalesces across missed periods.
    let periods = (now.saturating_sub(t.deadline) / t.interval).saturating_add(1);
    t.deadline = t
        .deadline
        .saturating_add(periods.saturating_mul(t.interval));
    t.awaiting_signal = false;
}

pub(super) fn consumed(tgid: usize) {
    if let Some(t) = TIMERS
        .exclusive_access()
        .iter_mut()
        .find(|t| t.tgid == tgid && t.awaiting_signal)
    {
        advance(t, timer::get_time());
        crate::sbi::set_timer_earlier(t.deadline);
    }
}

pub(crate) fn expire() {
    let now = timer::get_time();
    loop {
        let mut timers = TIMERS.exclusive_access();
        let Some(index) = timers
            .iter()
            .position(|t| !t.awaiting_signal && t.deadline <= now)
        else {
            return;
        };
        let tgid = timers[index].tgid;
        if timers[index].interval == 0 {
            timers.swap_remove(index);
        } else {
            // Rearm a periodic timer when the process consumes the signal, so
            // a blocked signal cannot drive repeated hardware interrupts.
            timers[index].awaiting_signal = true;
        }
        drop(timers);
        if !signals::raise_alarm(tgid) {
            consumed(tgid);
        }
    }
}

fn read_timer(address: usize, hz: usize) -> Result<(usize, usize), isize> {
    if address == 0 {
        return Ok((0, 0));
    } // Linux treats setitimer(NULL) as a disarm.
    let mut wire = [0u8; 32];
    disk::load_user_bytes(address, &mut wire)?;
    let mut ticks = [0; 2];
    for (dst, tv) in ticks.iter_mut().zip(wire.as_chunks::<16>().0) {
        let sec = i64::from_ne_bytes(tv[..8].try_into().unwrap());
        let us = i64::from_ne_bytes(tv[8..].try_into().unwrap());
        if sec < 0 || !(0..1_000_000).contains(&us) {
            return Err(-22);
        }
        let value = sec as u128 * hz as u128 + (us as u128 * hz as u128).div_ceil(1_000_000);
        *dst = usize::try_from(value).unwrap_or(usize::MAX);
    }
    Ok((ticks[0], ticks[1]))
}

pub(crate) fn syscall(id: usize, [which, address, old, ..]: [usize; 6]) -> isize {
    match which as i32 {
        0 => (),
        1 | 2 => return -95, // CPU-time interval timers are not implemented.
        _ => return -22,
    }
    let set = id == 103;
    let hz = timer::frequency();
    let new = if set {
        match read_timer(address, hz) {
            Ok(new) => Some(new),
            Err(error) => return error,
        }
    } else {
        None
    };
    let task = current_task().unwrap();
    let tgid = task.tgid();
    let now = timer::get_time();
    let mut timers = TIMERS.exclusive_access();
    let old_timer = timers.iter().position(|t| t.tgid == tgid);
    let out = if set { old } else { address };
    if !set || out != 0 {
        let mut wire = [0u8; 32];
        if let Some(i) = old_timer {
            let t = timers[i];
            let remaining = if t.awaiting_signal {
                0
            } else {
                t.deadline.saturating_sub(now)
            };
            for (tv, ticks) in wire
                .as_chunks_mut::<16>()
                .0
                .iter_mut()
                .zip([t.interval, remaining])
            {
                tv[..8].copy_from_slice(&(ticks / hz).to_ne_bytes());
                let micros = ((ticks % hz) as u128 * 1_000_000 / hz as u128) as u64;
                tv[8..].copy_from_slice(&micros.to_ne_bytes());
            }
        }
        if copy_to_user(
            task.inner_exclusive_access().get_user_token(),
            out as *mut u8,
            &wire,
        )
        .is_none()
        {
            return -14;
        }
    }
    if let Some((interval, value)) = new {
        if let Some(i) = old_timer {
            timers.swap_remove(i);
        }
        if value != 0 {
            if timers.try_reserve(1).is_err() {
                return -12;
            }
            let deadline = now.saturating_add(value);
            timers.push(Timer {
                tgid,
                deadline,
                interval,
                awaiting_signal: false,
            });
            crate::sbi::set_timer_earlier(deadline);
        }
    }
    0
}
