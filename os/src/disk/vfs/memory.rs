// SPDX-License-Identifier: GPL-3.0-only
//! Physical 4 KiB pages owned by the disk runner's allocators. Fixed kernel,
//! ELF, stack and page-table storage never enters either allocator.
use core::fmt;

/// Counts are physical pages, not mapping references. Shared memory includes
/// RAM files and shared-anonymous pages; both also count as cached on Linux.
#[derive(Clone, Copy, Default)]
pub(crate) struct MemoryPages {
    pub total: usize,
    pub free: usize,
    pub shared: usize,
    pub cached: usize,
}

impl MemoryPages {
    pub(super) fn plus(self, other: Self) -> Self {
        Self {
            total: self.total + other.total,
            free: self.free + other.free,
            shared: self.shared + other.shared,
            cached: self.cached + other.cached,
        }
    }

    pub(super) fn write_meminfo(self, out: &mut impl fmt::Write) -> fmt::Result {
        let kib = super::ram::BLOCK / 1024;
        // RAM files must retain their content; disk mapping pages remain
        // pinned until unmapped. Neither is reclaimable under pressure.
        write!(
            out,
            "MemTotal: {} kB\nMemFree: {} kB\nMemAvailable: {} kB\n\
             Buffers: 0 kB\nCached: {} kB\nSwapCached: 0 kB\n\
             SwapTotal: 0 kB\nSwapFree: 0 kB\nShmem: {} kB\nSReclaimable: 0 kB\n",
            self.total * kib,
            self.free * kib,
            self.free * kib,
            self.cached * kib,
            self.shared * kib
        )
    }

    #[cfg(any(target_arch = "loongarch64", test))]
    pub(crate) fn sysinfo(self, uptime: u64, procs: u16) -> [u8; 112] {
        // Linux LP64 struct sysinfo. A zeroed buffer also initializes every
        // padding byte, absent swap/highmem, and untracked load averages.
        let mut bytes = [0; 112];
        bytes[..8].copy_from_slice(&uptime.to_le_bytes());
        bytes[32..40].copy_from_slice(&(self.total as u64).to_le_bytes());
        bytes[40..48].copy_from_slice(&(self.free as u64).to_le_bytes());
        bytes[48..56].copy_from_slice(&(self.shared as u64).to_le_bytes());
        bytes[80..82].copy_from_slice(&procs.to_le_bytes());
        bytes[104..108].copy_from_slice(&(super::ram::BLOCK as u32).to_le_bytes());
        bytes
    }
}
