// SPDX-License-Identifier: GPL-3.0-only
//! Wall-clock and POSIX timer ABI checks with a controlled tick source.
extern crate alloc;
#[path = "../common/linux_posix_timers.rs"]
mod linux_posix_timers;
#[path = "../common/linux_realtime.rs"]
mod linux_realtime;
#[path = "../common/linux_sleep.rs"]
mod linux_sleep;
