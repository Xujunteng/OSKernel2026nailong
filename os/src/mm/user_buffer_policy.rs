//! Address-range and Sv39 leaf rules for syscall buffers. No physical memory access.
// SPDX-License-Identifier: GPL-3.0-only

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UserBufferError;

/// Data access to a user page, from the kernel's perspective.
#[derive(Clone, Copy)]
pub(crate) enum UserAccess {
    Read,
    Write,
}

impl UserAccess {
    pub(crate) fn allowed(self, valid: bool, user: bool, readable: bool, writable: bool) -> bool {
        // A writable Sv39 PTE without R is reserved. R also excludes
        // execute-only pages and page-table pointers when reading data.
        valid && user && readable && (matches!(self, Self::Read) || writable)
    }
}

/// Check the raw address before VirtAddr truncates it to 39 bits.
pub(crate) fn checked_end(
    addr: usize,
    len: usize,
    user_end: usize,
) -> Result<usize, UserBufferError> {
    if len == 0 {
        return Ok(addr);
    }
    let end = addr.checked_add(len).ok_or(UserBufferError)?;
    if addr == 0 || end > user_end {
        return Err(UserBufferError);
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_limit_and_empty_buffers() {
        let limit = 1usize << 38;
        assert_eq!(checked_end(limit - 1, 1, limit), Ok(limit));
        assert_eq!(checked_end(limit - 1, 2, limit), Err(UserBufferError));
        assert_eq!(checked_end(limit, 1, limit), Err(UserBufferError));
        assert_eq!(checked_end(usize::MAX, 1, limit), Err(UserBufferError));
        assert_eq!(checked_end(0, 1, limit), Err(UserBufferError));
        assert_eq!(checked_end(0, 0, limit), Ok(0));
        assert_eq!(checked_end(usize::MAX, 0, limit), Ok(usize::MAX));
    }

    #[test]
    fn user_leaf_permissions() {
        use UserAccess::{Read, Write};
        assert!(Read.allowed(true, true, true, false));
        assert!(!Write.allowed(true, true, true, false));
        for access in [Read, Write] {
            assert!(access.allowed(true, true, true, true));
            assert!(!access.allowed(false, true, true, true));
            assert!(!access.allowed(true, false, true, true));
            assert!(!access.allowed(true, true, false, true));
            assert!(!access.allowed(true, true, false, false));
        }
    }
}
