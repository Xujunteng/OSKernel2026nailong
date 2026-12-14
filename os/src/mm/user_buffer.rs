//! Bounds and leaf permissions for user buffers in the ch5 Sv39 address space.

pub(crate) const VALID: u8 = 1 << 0;
pub(crate) const READ: u8 = 1 << 1;
pub(crate) const WRITE: u8 = 1 << 2;
pub(crate) const USER: u8 = 1 << 4;

// The lower half of Sv39 is reserved for the current ch5 user's mappings.
pub(crate) const USER_END: usize = 1 << 38;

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

/// Reason a bounded user string could not be read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UserStringError {
    /// The address range or a page on the path is unreadable.
    Fault,
    /// No terminator fits in the supplied buffer.
    TooLong,
}

#[cfg(test)]
pub(crate) fn read_c_string(
    start: usize,
    destination: &mut [u8],
    mut read_byte: impl FnMut(usize) -> Option<u8>,
) -> Result<&[u8], UserStringError> {
    for (offset, byte) in destination.iter_mut().enumerate() {
        let address = start.checked_add(offset).ok_or(UserStringError::Fault)?;
        user_buffer_end(address, 1).ok_or(UserStringError::Fault)?;
        let value = read_byte(address).ok_or(UserStringError::Fault)?;
        if value == 0 {
            return Ok(&destination[..offset]);
        }
        *byte = value;
    }
    Err(UserStringError::TooLong)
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

    #[test]
    fn string_stops_at_nul_and_can_cross_a_readable_page_boundary() {
        let start = 0x0ffe;
        let data = b"demo\0";
        let mut destination = [0; 8];
        let bytes = read_c_string(start, &mut destination, |address| {
            data.get(address - start).copied()
        });
        assert_eq!(bytes, Ok(&b"demo"[..]));

        let short = read_c_string(start, &mut destination, |address| match address - start {
            0 => Some(b'x'),
            1 => Some(0),
            _ => panic!("read after terminator"),
        });
        assert_eq!(short, Ok(&b"x"[..]));
    }

    #[test]
    fn string_distinguishes_an_unreadable_byte_from_missing_terminator() {
        let start = 0x0fff;
        let mut destination = [0; 4];
        assert_eq!(
            read_c_string(start, &mut destination, |address| {
                (address == start).then_some(b'x')
            }),
            Err(UserStringError::Fault)
        );
        assert_eq!(
            read_c_string(start, &mut destination, |_| Some(b'x')),
            Err(UserStringError::TooLong)
        );
        assert_eq!(
            read_c_string(USER_END, &mut destination, |_| panic!("outside user range")),
            Err(UserStringError::Fault)
        );
    }
}
