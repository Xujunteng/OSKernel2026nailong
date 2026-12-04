// SPDX-License-Identifier: GPL-3.0-only
//! Per-thread LoongArch LP64 stack_t. The stack grows towards lower addresses.
use super::{User, UserMemory};

const DISABLE: u32 = 2;
const ONSTACK: u32 = 1;
const AUTODISARM: u32 = 1 << 31;
const MIN_SIZE: usize = 4096; // arch/loongarch/include/uapi/asm/signal.h
pub(super) const WIRE_SIZE: usize = 24;

#[derive(Clone, Copy)]
pub(super) struct AltStack {
    base: usize,
    flags: u32,
    size: usize,
}

impl AltStack {
    pub(super) const DISABLED: Self = Self {
        base: 0,
        flags: DISABLE,
        size: 0,
    };

    fn on_stack(self, sp: usize) -> bool {
        self.flags & AUTODISARM == 0 && sp > self.base && sp - self.base <= self.size
    }

    fn status(self, sp: usize) -> u32 {
        let mode = if self.size == 0 {
            DISABLE
        } else {
            u32::from(self.on_stack(sp)) * ONSTACK
        };
        mode | (self.flags & AUTODISARM)
    }

    pub(super) fn encode(self) -> [u8; WIRE_SIZE] {
        let mut bytes = [0; WIRE_SIZE];
        bytes[..8].copy_from_slice(&self.base.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.flags.to_le_bytes());
        bytes[16..].copy_from_slice(&self.size.to_le_bytes());
        bytes
    }

    pub(super) fn install(&mut self, bytes: &[u8; WIRE_SIZE], sp: usize) -> Result<(), isize> {
        if self.on_stack(sp) {
            return Err(-1);
        }
        let flags = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let size = usize::from_le_bytes(bytes[16..].try_into().unwrap());
        *self = match flags & !AUTODISARM {
            DISABLE => Self {
                flags,
                ..Self::DISABLED
            },
            0 | ONSTACK if size < MIN_SIZE => return Err(-12),
            0 | ONSTACK => Self {
                base: usize::from_le_bytes(bytes[..8].try_into().unwrap()),
                flags,
                size,
            },
            _ => return Err(-22),
        };
        Ok(())
    }

    pub(super) fn syscall(&mut self, new: usize, old: usize, sp: usize) -> Result<(), isize> {
        let previous = Self {
            flags: self.status(sp),
            ..*self
        };
        if new != 0 {
            let mut bytes = [0; WIRE_SIZE];
            UserMemory::load(new, &mut bytes)?;
            self.install(&bytes, sp)?;
        }
        if old != 0 {
            UserMemory::store(old, &previous.encode())?;
        }
        Ok(())
    }

    pub(super) fn frame_address(
        self,
        sp: usize,
        use_alt: bool,
        frame_size: usize,
    ) -> Option<usize> {
        let nested = self.on_stack(sp);
        let switch = use_alt && self.size != 0 && !nested;
        let top = if switch {
            self.base.checked_add(self.size)?
        } else {
            sp
        };
        let address = (top & !15).checked_sub(frame_size)?;
        // A nested frame must fit even when this particular handler lacks SA_ONSTACK.
        if (nested || switch) && address <= self.base {
            return None;
        }
        Some(address)
    }

    pub(super) fn after_delivery(&mut self) {
        if self.flags & AUTODISARM != 0 {
            *self = Self::DISABLED;
        }
    }
}
