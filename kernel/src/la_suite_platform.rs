// SPDX-License-Identifier: GPL-3.0-only
//! LoongArch suite clock resolution and boot-hart affinity.

use super::{State, Tasks, User, UserMemory};

pub(super) fn clock_resolution(clock: i32, address: usize, hz: u64) -> Result<isize, isize> {
    let ns = match crate::linux_times::read_clock_id(clock) {
        0 | 5 | 11 => crate::la::rtc::unix_resolution_nanoseconds(),
        1..=4 | 6 | 7 => 1_000_000_000u64.div_ceil(hz),
        _ => return Err(-22),
    };
    if address != 0 {
        let mut ts = [0; 16];
        ts[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        ts[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
        UserMemory::store(address, &ts)?;
    }
    Ok(0)
}

impl Tasks<'_> {
    pub(super) fn affinity(&self, id: usize, args: [usize; 6]) -> Result<isize, isize> {
        const WORD: usize = size_of::<usize>();
        let tid = args[0] as i32;
        let length = args[1] as u32;
        let address = args[2];
        let reading = id == 123;
        if reading && (length.wrapping_mul(8) == 0 || !(length as usize).is_multiple_of(WORD)) {
            return Err(-22);
        }
        // Only the boot hart is online. Linux copies at most one mask word.
        let mut mask = [0; WORD];
        let bytes = (length as usize).min(WORD);
        if !reading && bytes != 0 {
            UserMemory::load(address, &mut mask[..bytes])?;
        }
        // The suite supervisor (PID 1) runs on the same hart.
        if !matches!(tid, 0 | 1)
            && !self
                .slots
                .iter()
                .any(|task| task.state != State::Free && task.id.pid == tid as usize)
        {
            return Err(-3);
        }
        if reading {
            UserMemory::store(address, &1usize.to_le_bytes())?;
            return Ok(WORD as isize);
        }
        if mask[0] & 1 == 0 {
            return Err(-22);
        }
        Ok(0)
    }
}
