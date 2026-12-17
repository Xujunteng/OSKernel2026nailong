// SPDX-License-Identifier: GPL-3.0-only
//! RV64 siginfo and pending records, used by both thread and process queues.
use super::{SIGCHLD, bit, load_user_bytes};
use alloc::collections::VecDeque;

#[derive(Clone, Copy, Default)]
pub(super) struct Event {
    pub signo: usize,
    pub code: i32,
    // Scheduler hint only. Never serialized into user siginfo.
    pub handoff: bool,
    errno: i32,
    // Linux LP64 siginfo union, offset 16. Its largest native member ends
    // at byte 48. The rest of the 128-byte userspace object is padding.
    fields: [u8; 32],
}

// RV64 asm-generic/siginfo.h: positive si_code ranges depend on the signal.
fn known_layout(signo: usize, code: i32) -> bool {
    let last_code = match signo {
        4 => 11,  // SIGILL
        7 => 5,   // SIGBUS
        8 => 15,  // SIGFPE
        11 => 10, // SIGSEGV
        31 => 2,  // SIGSYS
        _ => 6,   // SIGTRAP, SIGCHLD and the generic POLL codes
    };
    (-7..=last_code).contains(&code) || matches!(code, -60 | 128)
}

impl Event {
    pub fn new(signo: usize, code: i32, sender: usize) -> Self {
        let mut ev = Self {
            signo,
            code,
            ..Self::default()
        };
        ev.fields[..4].copy_from_slice(&(sender as i32).to_ne_bytes());
        ev
    }

    pub fn timer(n: crate::linux_posix_timers::Notice) -> Self {
        let mut ev = Self::new(n.signal, -2, n.id as usize); // SI_TIMER
        ev.fields[4..8].copy_from_slice(&n.overrun.to_ne_bytes());
        ev.fields[8..16].copy_from_slice(&n.value.to_ne_bytes());
        ev
    }

    pub fn from_user(signo: usize, address: usize) -> Result<Self, isize> {
        let mut wire = [0u8; 48];
        load_user_bytes(address, &mut wire)?;
        let code = i32::from_ne_bytes(wire[8..12].try_into().unwrap());
        if !known_layout(signo, code) {
            // Unknown layouts can be passed through only if no data would
            // be lost when padding the native record back to 128 bytes.
            let mut extra = [0u8; 80];
            load_user_bytes(address.checked_add(wire.len()).ok_or(-14isize)?, &mut extra)?;
            if extra.iter().any(|&byte| byte != 0) {
                return Err(-7);
            } // E2BIG
        }
        Ok(Self {
            handoff: false,
            signo, // the syscall argument supplies si_signo
            errno: i32::from_ne_bytes(wire[4..8].try_into().unwrap()),
            code,
            fields: wire[16..].try_into().unwrap(),
        })
    }

    pub fn child(pid: usize, status: i32, user: u64, system: u64) -> Self {
        let (code, status) = crate::linux_child_status::decode(status);
        let mut ev = Self::new(SIGCHLD, code, pid);
        ev.fields[8..12].copy_from_slice(&status.to_ne_bytes());
        ev.fields[16..24].copy_from_slice(&user.to_ne_bytes());
        ev.fields[24..32].copy_from_slice(&system.to_ne_bytes());
        ev
    }

    pub fn sigpoll(signo: usize, code: i32, band: i64, fd: i32) -> Self {
        let mut ev = Self {
            signo,
            code,
            ..Self::default()
        };
        ev.fields[0..8].copy_from_slice(&band.to_ne_bytes());
        ev.fields[8..12].copy_from_slice(&fd.to_ne_bytes());
        ev
    }

    pub fn info(self) -> [u8; 128] {
        let mut info = [0; 128];
        info[..4].copy_from_slice(&(self.signo as i32).to_ne_bytes());
        info[4..8].copy_from_slice(&self.errno.to_ne_bytes());
        info[8..12].copy_from_slice(&self.code.to_ne_bytes());
        info[16..48].copy_from_slice(&self.fields);
        info
    }
}

pub(super) enum Slot {
    Record(usize),
    Bare(usize),
}

#[derive(Default)]
pub(super) struct Pending {
    events: VecDeque<Event>,
    bare: u64, // signals pending without an allocated siginfo record
}

impl Pending {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.bare == 0
    }

    pub fn records(&self) -> usize {
        self.events.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Slot, Event)> + '_ {
        let mut bits = self.bare;
        let bare = core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let signo = bits.trailing_zeros() as usize + 1;
            bits &= bits - 1;
            Some((Slot::Bare(signo), Event::new(signo, 0, 0)))
        });
        self.events
            .iter()
            .copied()
            .enumerate()
            .map(|(i, e)| (Slot::Record(i), e))
            .chain(bare)
    }

    pub fn consume(&mut self, slot: Slot) {
        match slot {
            Slot::Record(i) => {
                self.events.remove(i);
            }
            Slot::Bare(signo) => self.bare &= !bit(signo),
        }
    }

    pub fn discard(&mut self, signo: usize) {
        self.events.retain(|e| e.signo != signo);
        self.bare &= !bit(signo);
    }

    /// Report a newly queued signal, including a newly set bare bit.
    pub fn push(&mut self, event: Event, room: bool) -> Result<bool, isize> {
        let signo = event.signo;
        let recorded = self.events.iter().any(|e| e.signo == signo);
        let pending = recorded || self.bare & bit(signo) != 0;
        if signo < 32 && pending {
            return Ok(false); // Standard signals keep the first pending record.
        }
        if signo != 9 && room && self.events.try_reserve(1).is_ok() {
            self.events.push_back(event);
            self.bare &= !bit(signo);
        } else if signo >= 32 && event.code != 0 {
            return Err(-11); // A queued real-time signal needs its own record.
        } else if !pending {
            self.bare |= bit(signo);
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
