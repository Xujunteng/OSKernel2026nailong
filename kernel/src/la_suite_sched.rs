// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart FIFO scheduling and the Linux sched_attr ABI.
use super::{State, Task, Tasks, User, UserMemory};
use crate::linux_priority::{Request, checked_nice, child_nice};
use core::sync::atomic::{AtomicI64, Ordering::Relaxed};

const OTHER: u32 = 0;
const FIFO: u32 = 1;
const RESET_ON_FORK: u64 = 1;
const KNOWN_FLAGS: u64 = 0x7f;
const UTIL_CLAMP_FLAGS: u64 = 0x60;
const LEGACY_RESET_ON_FORK: u32 = 0x4000_0000;
const MIN_SIZE: usize = 48;
const ATTR_SIZE: usize = 56;
const MAX_SIZE: usize = 4096;

// Only the boot hart enqueues suite tasks. Separate counters let a task
// lowering its FIFO priority join the head of the destination priority.
static HEAD: AtomicI64 = AtomicI64::new(-1);
static TAIL: AtomicI64 = AtomicI64::new(0);

// Bound how long FIFO tasks can delay ordinary work on this single hart.
pub(super) struct RtWindow {
    period: u64,
    end: u64,
}

impl RtWindow {
    pub(super) fn new(now: u64, hz: u64) -> Self {
        let period = (hz / 50).max(20);
        Self {
            period,
            end: now.saturating_add(period),
        }
    }

    pub(super) fn advance(&mut self, now: u64) {
        if now >= self.end {
            let elapsed = now - self.end;
            self.end = now.saturating_add(self.period - elapsed % self.period);
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.end
    }

    pub(super) fn period(&self) -> u64 {
        self.period
    }

    pub(super) fn local_turn(&self) -> u64 {
        (self.period / 80).max(1)
    }

    /// Ordinary work gets the last 4 ms. Prefer ordinary threads sharing
    /// the competing RT task's address space in the first 2 ms.
    pub(super) fn phase(&self, now: u64) -> (bool, bool, u64) {
        let ordinary_start = self.end - self.period / 5;
        let preferred_end = self.end - self.period / 10;
        if now < ordinary_start {
            (false, false, ordinary_start)
        } else if now < preferred_end {
            (true, true, preferred_end)
        } else {
            (true, false, self.end)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scheduling {
    pub(super) priority: u32,
    // Ordinary time slices do not currently weight nice.
    pub(super) nice: i8,
    reset_on_fork: bool,
    order: i64,
}

impl Scheduling {
    pub(super) const NORMAL: Self = Self {
        priority: 0,
        nice: 0,
        reset_on_fork: false,
        order: 0,
    };

    fn policy(self) -> u32 {
        if self.priority == 0 { OTHER } else { FIFO }
    }

    pub(super) fn at_tail(&mut self) {
        if self.priority != 0 {
            self.order = TAIL.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn child(mut self) -> Self {
        self.nice = child_nice(self.nice, self.priority != 0, self.reset_on_fork);
        if self.reset_on_fork {
            return Self {
                nice: self.nice,
                ..Self::NORMAL
            };
        }
        self.at_tail();
        self
    }

    fn change(&mut self, policy: u32, priority: u32, reset_on_fork: bool) -> Result<(), isize> {
        match policy {
            OTHER if priority == 0 => (),
            FIFO if (1..=99).contains(&priority) => (),
            2 | 3 | 5 | 6 => return Err(-95),
            _ => return Err(-22),
        }
        let old = self.priority;
        self.priority = priority;
        self.reset_on_fork = reset_on_fork;
        if priority > old {
            self.at_tail();
        } else if priority != 0 && priority < old {
            self.order = HEAD.fetch_sub(1, Relaxed);
        }
        Ok(())
    }
}

impl Task {
    pub(super) fn has_fatal_signal(&self, shared: u64) -> bool {
        self.state.is_live() && self.signals.fatal(shared).is_some()
    }

    pub(super) fn make_ready(&mut self) {
        self.state = State::Ready;
        self.scheduling.at_tail();
    }
}

impl Tasks<'_> {
    pub(super) fn next_fifo_ready(&self) -> Option<usize> {
        self.used_slots()
            .filter(|&slot| self.slots[slot].scheduling.priority != 0 && self.runnable(slot))
            .min_by_key(|&slot| {
                let t = &self.slots[slot];
                (
                    core::cmp::Reverse(t.scheduling.priority),
                    t.scheduling.order,
                )
            })
    }

    fn priority_call(&mut self, id: usize, args: [usize; 6]) -> Result<isize, isize> {
        let caller = &self.slots[self.active];
        let cred = caller.credentials;
        let pgid = self.slots[caller.group].pgid as usize;
        let mut request = Request::new(id, args, caller.id.pid, pgid, &cred)?;
        request.visit_supervisor(1, &mut self.supervisor_nice);
        for slot in self.used_slots() {
            if self.slots[slot].state == State::Free {
                continue;
            }
            // setpgid and prlimit update the group leader, not worker copies.
            let leader = &self.slots[self.slots[slot].group];
            let (pgid, limit) = (leader.pgid as usize, leader.limits.nice.soft);
            let task = &mut self.slots[slot];
            request.visit(
                task.id.pid,
                pgid,
                &task.credentials,
                limit,
                &mut task.scheduling.nice,
            );
        }
        request.finish()
    }

    fn scheduling_slot(&self, pid: i32) -> Result<usize, isize> {
        match pid {
            0 => Ok(self.active),
            n if n > 0 => self
                .slots
                .iter()
                .position(|t| t.state != State::Free && t.id.pid == n as usize)
                .ok_or(-3),
            _ => Err(-22),
        }
    }

    pub(super) fn scheduler_call(&mut self, id: usize, args: [usize; 6]) -> Result<isize, isize> {
        let [target, address, bits, flags, ..] = args;
        let pid = target as i32;
        match id {
            140 | 141 => return self.priority_call(id, args),
            274 => {
                if address == 0 || pid < 0 || bits as u32 != 0 {
                    return Err(-22);
                }
                let b = load_attr(address)?;
                let u32_at = |start| u32::from_le_bytes(b[start..start + 4].try_into().unwrap());
                let policy = u32_at(4);
                let flags = u64::from_le_bytes(b[8..16].try_into().unwrap());
                if flags & !KNOWN_FLAGS != 0
                    || (flags & UTIL_CLAMP_FLAGS != 0 && u32_at(0) < ATTR_SIZE as u32)
                {
                    return Err(-22);
                }
                if flags & !RESET_ON_FORK != 0 {
                    return Err(-95);
                }
                let slot = self.scheduling_slot(pid)?;
                let task = &self.slots[slot];
                let mut next = task.scheduling;
                if policy == OTHER && u32_at(20) == 0 {
                    // sched_setattr reports permission failures as EPERM.
                    next.nice = checked_nice(
                        &self.slots[self.active].credentials,
                        &task.credentials,
                        self.slots[task.group].limits.nice.soft,
                        next.nice,
                        u32_at(16) as i32,
                    )
                    .map_err(|_| -1isize)?;
                }
                next.change(policy, u32_at(20), flags & RESET_ON_FORK != 0)?;
                self.slots[slot].scheduling = next;
            }
            275 => {
                let size = bits as u32 as usize;
                if address == 0
                    || pid < 0
                    || !(MIN_SIZE..=MAX_SIZE).contains(&size)
                    || flags as u32 != 0
                {
                    return Err(-22);
                }
                let scheduling = self.slots[self.scheduling_slot(pid)?].scheduling;
                let copied = size.min(ATTR_SIZE);
                let mut b = [0; ATTR_SIZE];
                b[..4].copy_from_slice(&(copied as u32).to_le_bytes());
                b[4..8].copy_from_slice(&scheduling.policy().to_le_bytes());
                b[8..16].copy_from_slice(&u64::from(scheduling.reset_on_fork).to_le_bytes());
                if scheduling.policy() == OTHER {
                    b[16..20].copy_from_slice(&i32::from(scheduling.nice).to_le_bytes());
                }
                b[20..24].copy_from_slice(&scheduling.priority.to_le_bytes());
                b[52..56].copy_from_slice(&1024u32.to_le_bytes());
                UserMemory::store(address, &b[..copied])?;
            }
            125 | 126 => {
                return match target as u32 {
                    FIFO | 2 => Ok(if id == 125 { 99 } else { 1 }),
                    OTHER | 3 | 5 | 6 => Ok(0),
                    _ => Err(-22),
                };
            }
            120 | 121 => {
                if id == 121 && address == 0 {
                    return Err(-22);
                }
                let scheduling = self.slots[self.scheduling_slot(pid)?].scheduling;
                if id == 120 {
                    let flags = if scheduling.reset_on_fork {
                        LEGACY_RESET_ON_FORK
                    } else {
                        0
                    };
                    return Ok((scheduling.policy() | flags) as isize);
                }
                UserMemory::store(address, &scheduling.priority.to_le_bytes())?;
            }
            118 | 119 => {
                let pointer = if id == 118 { address } else { bits };
                if pointer == 0 || pid < 0 || (id == 119 && (address as i32) < 0) {
                    return Err(-22);
                }
                let mut param = [0; 4];
                UserMemory::load(pointer, &mut param)?;
                let slot = self.scheduling_slot(pid)?;
                let scheduling = &mut self.slots[slot].scheduling;
                let (policy, reset) = if id == 118 {
                    (scheduling.policy(), scheduling.reset_on_fork)
                } else {
                    (
                        address as u32 & !LEGACY_RESET_ON_FORK,
                        address as u32 & LEGACY_RESET_ON_FORK != 0,
                    )
                };
                scheduling.change(policy, u32::from_le_bytes(param), reset)?;
            }
            _ => unreachable!(),
        }
        Ok(0)
    }
}

fn load_attr(address: usize) -> Result<[u8; ATTR_SIZE], isize> {
    let mut size = [0; 4];
    UserMemory::load(address, &mut size)?;
    let size = match u32::from_le_bytes(size) as usize {
        0 => MIN_SIZE,
        n => n,
    };
    let too_big = || -> Result<[u8; ATTR_SIZE], isize> {
        let _ = UserMemory::store(address, &(ATTR_SIZE as u32).to_le_bytes());
        Err(-7)
    };
    if !(MIN_SIZE..=MAX_SIZE).contains(&size) {
        return too_big();
    }
    if size > ATTR_SIZE {
        let mut scratch = [0; 64];
        for offset in (ATTR_SIZE..size).step_by(scratch.len()) {
            let count = (size - offset).min(scratch.len());
            let from = address.checked_add(offset).ok_or(-14isize)?;
            UserMemory::load(from, &mut scratch[..count])?;
            if scratch[..count].iter().any(|&byte| byte != 0) {
                return too_big();
            }
        }
    }
    let mut b = [0; ATTR_SIZE];
    UserMemory::load(address, &mut b[..size.min(ATTR_SIZE)])?;
    Ok(b)
}
