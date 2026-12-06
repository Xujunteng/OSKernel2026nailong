// SPDX-License-Identifier: GPL-3.0-only
//! Linux LP64 alternate signal stacks on architectures with downward-growing stacks.

const DISABLE: u32 = 2;
const ONSTACK: u32 = 1;
const AUTODISARM: u32 = 1 << 31;
pub(crate) const WIRE_SIZE: usize = 24;

#[derive(Clone, Copy)]
pub(crate) struct AltStack<const MIN_SIZE: usize> {
    base: usize,
    flags: u32,
    size: usize,
}

impl<const MIN_SIZE: usize> AltStack<MIN_SIZE> {
    pub(crate) const DISABLED: Self = Self {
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

    pub(crate) fn encode(self) -> [u8; WIRE_SIZE] {
        let mut bytes = [0; WIRE_SIZE];
        bytes[..8].copy_from_slice(&self.base.to_le_bytes());
        bytes[8..12].copy_from_slice(&self.flags.to_le_bytes());
        bytes[16..].copy_from_slice(&self.size.to_le_bytes());
        bytes
    }

    pub(crate) fn install(&mut self, bytes: &[u8; WIRE_SIZE], sp: usize) -> Result<(), isize> {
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

    pub(crate) fn syscall(
        &mut self,
        new: usize,
        old: usize,
        sp: usize,
        load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
        store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    ) -> Result<(), isize> {
        let previous = Self {
            flags: self.status(sp),
            ..*self
        };
        if new != 0 {
            let mut bytes = [0; WIRE_SIZE];
            load(new, &mut bytes)?;
            self.install(&bytes, sp)?;
        }
        if old != 0 {
            store(old, &previous.encode())?;
        }
        Ok(())
    }

    pub(crate) fn frame_address(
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
        let address = top.checked_sub(frame_size)? & !15;
        // A nested frame must fit even when this particular handler lacks SA_ONSTACK.
        if (nested || switch) && address <= self.base {
            return None;
        }
        Some(address)
    }

    pub(crate) fn after_delivery(&mut self) {
        if self.flags & AUTODISARM != 0 {
            *self = Self::DISABLED;
        }
    }
}
