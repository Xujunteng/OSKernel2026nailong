//! Bounds and leaf permissions for user buffers in the ch5 Sv39 address space.

pub(crate) const VALID: u8 = 1 << 0;
pub(crate) const READ: u8 = 1 << 1;
pub(crate) const WRITE: u8 = 1 << 2;
pub(crate) const USER: u8 = 1 << 4;

// The lower half of Sv39 is reserved for the current ch5 user's mappings.
const USER_END: usize = 1 << 38;

/// Permission required by the kernel's access to a user buffer.
#[derive(Clone, Copy)]
pub(crate) enum UserAccess {
    /// Read bytes from the user's buffer, as in write(2).
    Read,
    /// Store bytes in the user's buffer, as in read(2).
    Write,
}

impl UserAccess {
    pub(crate) fn allows(self, flags: u8) -> bool {
        // A Sv39 writable leaf must be readable as well.
        let required = VALID
            | USER
            | READ
            | if matches!(self, Self::Write) {
                WRITE
            } else {
                0
            };
        flags & required == required
    }
}

pub(crate) fn user_buffer_end(start: usize, len: usize) -> Option<usize> {
    if len == 0 {
        return Some(start);
    }
    let end = start.checked_add(len)?;
    (end <= USER_END).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_untruncated_range_and_allows_empty_buffers() {
        assert_eq!(user_buffer_end(0x1fff, 2), Some(0x2001));
        assert_eq!(user_buffer_end(USER_END - 1, 1), Some(USER_END));
        assert_eq!(user_buffer_end(USER_END - 1, 2), None);
        assert_eq!(user_buffer_end(USER_END, 1), None);
        // The loader may map page zero for a fixed ELF, so require its PTE
        // permissions just as for every other low address.
        assert_eq!(user_buffer_end(0, 1), Some(1));
        assert_eq!(user_buffer_end(1, usize::MAX), None);
        assert_eq!(user_buffer_end(usize::MAX, 0), Some(usize::MAX));
    }

    #[test]
    fn requires_valid_user_leaf_with_directional_permission() {
        let read_only = VALID | USER | READ;
        assert!(UserAccess::Read.allows(read_only));
        assert!(!UserAccess::Write.allows(read_only));
        let read_write = read_only | WRITE;
        assert!(UserAccess::Read.allows(read_write));
        assert!(UserAccess::Write.allows(read_write));
        for flags in [
            USER | READ | WRITE,
            VALID | READ | WRITE,
            VALID | USER,
            VALID | USER | WRITE,
            VALID | USER | (1 << 3),
        ] {
            assert!(!UserAccess::Read.allows(flags));
            assert!(!UserAccess::Write.allows(flags));
        }
    }
}
