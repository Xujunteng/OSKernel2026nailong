// SPDX-License-Identifier: GPL-3.0-only
//! Linux 64-bit resource-limit ABI for the resources managed by the disk kernels.
#[derive(Clone, Copy)]
pub(crate) struct Limit {
    pub soft: usize,
    hard: usize,
}

impl Limit {
    pub(crate) const fn fixed(value: usize) -> Self {
        Self {
            soft: value,
            hard: value,
        }
    }

    pub(crate) fn update(&mut self, change: Option<Self>) -> Result<Self, isize> {
        let prior = *self;
        if let Some(next) = change {
            if next.soft > next.hard {
                return Err(-22);
            }
            if next.hard > self.hard {
                return Err(-1); // No suite task holds CAP_SYS_RESOURCE.
            }
            *self = next;
        }
        Ok(prior)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub fsize: Limit,
    pub stack: Limit,
    pub core: Limit,
    pub nofile: Limit,
    pub sigpending: Limit,
}

impl Limits {
    pub(crate) const fn new(stack: usize, nofile: usize, sigpending: usize) -> Self {
        Self {
            fsize: Limit::fixed(usize::MAX),
            stack: Limit::fixed(stack),
            core: Limit {
                soft: 0,
                hard: usize::MAX, // RLIM_INFINITY in the Linux LP64 ABI.
            },
            nofile: Limit::fixed(nofile),
            sigpending: Limit::fixed(sigpending),
        }
    }

    pub(crate) fn apply(&mut self, resource: u32, change: Option<Limit>) -> Result<Limit, isize> {
        let current = match resource {
            1 => &mut self.fsize,
            3 => &mut self.stack,
            4 => &mut self.core,
            7 => &mut self.nofile,
            11 => &mut self.sigpending,
            0..16 => return Err(-38),
            _ => return Err(-22),
        };
        current.update(change)
    }
}

pub(crate) fn syscall(
    id: usize,
    [a, b, c, d, ..]: [usize; 6],
    load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
    store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    update: impl FnOnce(i32, u32, Option<Limit>) -> Result<Limit, isize>,
) -> Result<(), isize> {
    let (pid, resource, new, old) = match id {
        163 => (0, a, 0, b),
        164 if b != 0 => (0, a, b, 0),
        164 => return Err(-14),
        261 => (a as i32, b, c, d),
        _ => unreachable!(),
    };
    // The two pointers may alias. Linux commits a valid change even when
    // copying the previous value back to userspace subsequently fails.
    let mut bytes = [0; 16];
    let change = if new == 0 {
        None
    } else {
        load(new, &mut bytes)?;
        Some(Limit {
            soft: usize::from_ne_bytes(bytes[..8].try_into().unwrap()),
            hard: usize::from_ne_bytes(bytes[8..].try_into().unwrap()),
        })
    };
    let prior = update(pid, resource as u32, change)?;
    if old != 0 || id == 163 {
        bytes[..8].copy_from_slice(&prior.soft.to_ne_bytes());
        bytes[8..].copy_from_slice(&prior.hard.to_ne_bytes());
        store(old, &bytes)?;
    }
    Ok(())
}
