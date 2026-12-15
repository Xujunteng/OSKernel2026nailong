// SPDX-License-Identifier: GPL-3.0-only
//! Copy execve input while the caller's address space is still active.
#[path = "linux_exec/shebang.rs"]
pub(crate) mod shebang;

extern crate alloc;
use alloc::borrow::Cow;

pub(crate) const CWD: (usize, usize) = ((-100isize) as usize, 0);
const MAX_BYTES: usize = 4096;

/// Preserve the caller's spelling for AT_EXECFN and interpreter arguments.
/// The initial file is looked up through the actual fd, never this string.
pub(crate) fn exec_name(fd: usize, path: &str) -> Cow<'_, str> {
    if fd == CWD.0 || path.starts_with('/') {
        Cow::Borrowed(path)
    } else if path.is_empty() {
        Cow::Owned(alloc::format!("/dev/fd/{fd}"))
    } else {
        Cow::Owned(alloc::format!("/dev/fd/{fd}/{path}"))
    }
}

impl shebang::ScriptHeaders {
    /// Only the first lookup is relative to execveat's fd. A script's
    /// interpreter uses ordinary execve lookup, including for nested scripts.
    pub(crate) fn resolve_at<'a, I>(
        &'a mut self,
        at: (usize, usize),
        path: &str,
        filename: &'a str,
        buffer: &mut [u8],
        mut load: impl FnMut((usize, usize), &str, &mut [u8]) -> Result<(usize, I), isize>,
    ) -> Result<(shebang::Executable<'a>, I), isize> {
        let mut identity = None;
        let image = self.resolve(filename, buffer, |name, out| {
            let (dir, lookup) = if identity.is_none() {
                (at, path)
            } else {
                (CWD, name)
            };
            let (size, id) = load(dir, lookup, out)?;
            identity = Some(id);
            Ok(size)
        })?;
        debug_assert!(!image.path.is_empty());
        Ok((image, identity.expect("resolved executable")))
    }
}

const MAX_STRINGS: usize = 32;
const EFAULT: isize = -14;
const E2BIG: isize = -7;

pub(crate) struct ExecInput {
    bytes: [u8; MAX_BYTES],
    // End offset just past each NUL. Entry zero records the executable path.
    ends: [usize; MAX_STRINGS + 1],
    argc: usize,
    envc: usize,
}

impl ExecInput {
    pub(crate) const EMPTY: Self = Self {
        bytes: [0; MAX_BYTES],
        ends: [0; MAX_STRINGS + 1],
        argc: 0,
        envc: 0,
    };

    pub(crate) fn capture_call(
        &mut self,
        id: usize,
        args: [usize; 6],
        read: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    ) -> Result<(usize, usize), isize> {
        if id == 281 {
            let flags = args[4] as u32 as usize;
            if flags & !(0x100 | 0x1000) != 0 {
                return Err(-22);
            }
            self.capture_path([args[1], args[2], args[3]], flags & 0x1000 != 0, read)?;
            Ok((args[0] as i32 as isize as usize, flags))
        } else {
            self.capture([args[0], args[1], args[2]], read)?;
            Ok(CWD)
        }
    }

    fn capture(
        &mut self,
        pointers: [usize; 3],
        read: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    ) -> Result<(), isize> {
        self.capture_path(pointers, false, read)
    }

    fn capture_path(
        &mut self,
        pointers: [usize; 3],
        allow_empty: bool,
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
    ) -> Result<(), isize> {
        let [path, argv, envp] = pointers;
        let mut strings = 0;
        self.argc = 0;
        self.envc = 0;
        if path == 0 {
            return Err(EFAULT);
        }
        self.ends[0] = copy_cstr(path, &mut self.bytes, -36, &mut read)?;
        let mut used = self.ends[0];
        if used == 1 && !allow_empty {
            return Err(-2);
        }
        // The existing VFS accepts UTF-8 paths. argv and envp are byte strings.
        core::str::from_utf8(&self.bytes[..used - 1]).map_err(|_| -22isize)?;
        for (vector, count) in [(argv, &mut self.argc), (envp, &mut self.envc)] {
            if vector == 0 {
                continue;
            }
            let mut slot = vector;
            loop {
                let mut word = [0u8; size_of::<usize>()];
                read(slot, &mut word)?;
                let addr = usize::from_ne_bytes(word);
                if addr == 0 {
                    break;
                }
                if strings == MAX_STRINGS {
                    return Err(E2BIG);
                }
                used += copy_cstr(addr, &mut self.bytes[used..], E2BIG, &mut read)?;
                strings += 1;
                self.ends[strings] = used;
                *count += 1;
                slot = slot.checked_add(word.len()).ok_or(EFAULT)?;
            }
        }
        Ok(())
    }

    pub(crate) fn with_vectors<T>(&self, action: impl FnOnce(&str, &[&[u8]], &[&[u8]]) -> T) -> T {
        let path =
            core::str::from_utf8(&self.bytes[..self.ends[0] - 1]).expect("validated exec path");
        let mut entries: [&[u8]; MAX_STRINGS] = [&[]; MAX_STRINGS];
        for (i, entry) in entries[..self.argc + self.envc].iter_mut().enumerate() {
            *entry = &self.bytes[self.ends[i]..self.ends[i + 1] - 1];
        }
        action(
            path,
            &entries[..self.argc],
            &entries[self.argc..self.argc + self.envc],
        )
    }
}

fn copy_cstr(
    start: usize,
    dest: &mut [u8],
    too_long: isize,
    read: &mut impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
) -> Result<usize, isize> {
    for (index, byte) in dest.iter_mut().enumerate() {
        read(
            start.checked_add(index).ok_or(EFAULT)?,
            core::slice::from_mut(byte),
        )?;
        if *byte == 0 {
            return Ok(index + 1);
        }
    }
    Err(too_long)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_path_and_byte_vectors_and_stops_at_the_first_nul() {
        let mut user = [0u8; 128];
        user[1..6].copy_from_slice(b"echo\0");
        user[6..8].copy_from_slice(b"\xff\0");
        user[8..12].copy_from_slice(b"K=V\0");
        user[32..40].copy_from_slice(&6usize.to_ne_bytes());
        user[64..72].copy_from_slice(&8usize.to_ne_bytes());
        let mut input = ExecInput::EMPTY;
        let mut read = |p, out: &mut [u8]| {
            out.copy_from_slice(user.get(p..p + out.len()).ok_or(EFAULT)?);
            Ok(())
        };
        input.capture([1, 32, 64], &mut read).unwrap();
        input.with_vectors(|p, a, e| {
            assert_eq!(p, "echo");
            assert_eq!(a, &[b"\xff"]);
            assert_eq!(e, &[b"K=V"]);
        });
        assert_eq!(input.capture([1, 127, 0], &mut read), Err(EFAULT));
        assert_eq!(input.capture([0, 0, 0], &mut read), Err(EFAULT));
        input.capture([1, 0, 0], &mut read).unwrap();
        input.with_vectors(|_, a, e| assert!(a.is_empty() && e.is_empty()));
    }

    #[test]
    fn bounds_vectors_and_string_bytes_without_truncating() {
        let mut input = ExecInput::EMPTY;
        // Path at 8, empty arguments at 16 and a non-terminated vector at 32.
        let result = input.capture([8, 32, 0], |addr, buf| {
            match addr {
                8 => buf[0] = b'x',
                9 | 16 => buf[0] = 0,
                32.. if buf.len() == size_of::<usize>() => {
                    buf.copy_from_slice(&16usize.to_ne_bytes())
                }
                _ => return Err(EFAULT),
            }
            Ok(())
        });
        assert_eq!(result, Err(E2BIG));
        assert_eq!(
            input.capture([1, 0, 0], |_, buf| {
                buf.fill(b'x');
                Ok(())
            }),
            Err(-36)
        );
        assert_eq!(
            input.capture([1, 0, 0], |_, buf| {
                buf.fill(0);
                Ok(())
            }),
            Err(-2)
        );
    }
}
