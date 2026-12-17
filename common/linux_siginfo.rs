// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 queued signal data. The syscall supplies the actual signal number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct QueuedInfo {
    pub code: i32,
    pub errno: i32,
    pub fields: [u8; 32],
}

// Linux asm-generic/siginfo.h: positive si_code ranges depend on the signal.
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

impl QueuedInfo {
    pub(crate) fn from_user(
        signo: usize,
        address: usize,
        load: impl Fn(usize, &mut [u8]) -> Result<(), isize>,
    ) -> Result<Self, isize> {
        let mut wire = [0u8; 48];
        load(address, &mut wire)?;
        let code = i32::from_ne_bytes(wire[8..12].try_into().unwrap());
        if !known_layout(signo, code) {
            // Unknown layouts can be passed through only if no data would
            // be lost when padding the native record back to 128 bytes.
            let mut extra = [0u8; 80];
            load(address.checked_add(wire.len()).ok_or(-14isize)?, &mut extra)?;
            if extra.iter().any(|&byte| byte != 0) {
                return Err(-7);
            } // E2BIG
        }
        Ok(Self {
            errno: i32::from_ne_bytes(wire[4..8].try_into().unwrap()),
            code,
            fields: wire[16..].try_into().unwrap(),
        })
    }
}
