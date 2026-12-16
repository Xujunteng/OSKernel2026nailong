// SPDX-License-Identifier: GPL-3.0-only
//! Local IPv4 multicast. No IGMP or multicast frames are sent to the NIC.
use super::Result;
use alloc::vec::Vec;

const LOOPBACK_IFINDEX: u32 = 1;
// Linux's default igmp_max_memberships, with storage allocated on demand.
const MAX_MEMBERSHIPS: usize = 20;

pub(super) fn is_group(addr: [u8; 4]) -> bool {
    addr[0] & 0xf0 == 0xe0
}

// Owned by the transport descriptor, shared by all references to the open
// file. Only the local interface is available, so 0 and lo have the same key.
#[derive(Default)]
pub(super) struct Memberships(Vec<[u8; 4]>);

impl Memberships {
    pub(super) fn contains(&self, group: [u8; 4]) -> bool {
        self.0.contains(&group)
    }

    pub(super) fn update(&mut self, group: [u8; 4], interface: u32, join: bool) -> Result<()> {
        if join && !is_group(group) {
            return Err(-22); // EINVAL
        }
        if !matches!(interface, 0 | LOOPBACK_IFINDEX) {
            return Err(if join { -19 } else { -99 }); // ENODEV / EADDRNOTAVAIL
        }
        if let Some(i) = self.0.iter().position(|addr| *addr == group) {
            if join {
                return Err(-98); // EADDRINUSE
            }
            self.0.swap_remove(i);
        } else {
            if !join {
                return Err(-99); // EADDRNOTAVAIL
            }
            if self.0.len() >= MAX_MEMBERSHIPS {
                return Err(-105); // ENOBUFS
            }
            self.0.try_reserve(1).map_err(|_| -105isize)?;
            self.0.push(group);
        }
        Ok(())
    }
}
