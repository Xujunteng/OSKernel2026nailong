// SPDX-License-Identifier: GPL-3.0-only
/// Decode the Linux wait status for waitid and SIGCHLD (si_code, si_status).
pub(crate) fn decode(wait_status: i32) -> (i32, i32) {
    let sig = wait_status & 127;
    if wait_status == 0xffff {
        (6, 18) // CLD_CONTINUED
    } else if wait_status & 0xff == 0x7f {
        (5, wait_status >> 8) // CLD_STOPPED
    } else if sig == 0 {
        (1, wait_status >> 8) // CLD_EXITED
    } else if wait_status & 0x80 != 0 {
        (3, sig) // CLD_DUMPED
    } else {
        (2, sig) // CLD_KILLED
    }
}
