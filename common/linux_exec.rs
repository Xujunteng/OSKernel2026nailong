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

/// Offset in the reusable buffer, image, file identity and immutable backing key.
pub(crate) type CachedExec<T, I> = (usize, T, I, Option<(u32, usize)>);

#[derive(Clone, Copy)]
struct ExecSlot {
    inode: u32,
    size: usize,
    offset: usize,
}

/// Multi-slot read-only EXT4 binary cache packed inside the existing static
/// ELF buffer, keeping alternating shell/helper binaries (such as busybox,
/// tst_res and tst_ns_exec) hot without extra RAM or VirtIO re-reads.
pub(crate) struct ExecBufferCache {
    slots: [Option<ExecSlot>; 4],
    used: usize,
}

impl ExecBufferCache {
    // Keep enough tail space for dynamic linkers (PT_INTERP) and scripts.
    const SCRATCH_RESERVE: usize = 3 * 1024 * 1024;
    const MIN_CACHE_BYTES: usize = 16 * 1024;

    pub(crate) const EMPTY: Self = Self {
        slots: [None; 4],
        used: 0,
    };

    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn seeded(initial: Option<(u32, usize)>, buf_len: usize) -> Self {
        let mut cache = Self::EMPTY;
        if let Some((inode, size)) = initial
            && size >= Self::MIN_CACHE_BYTES
            && size.saturating_add(Self::SCRATCH_RESERVE) <= buf_len
        {
            cache.slots[0] = Some(ExecSlot {
                inode,
                size,
                offset: 0,
            });
            cache.used = (size + 15) & !15;
        }
        cache
    }

    pub(crate) fn clear(&mut self) {
        self.slots = [None; 4];
        self.used = 0;
    }

    pub(crate) fn used(&self) -> usize {
        self.used
    }

    // Slots are ordered by recent use. The bytes stay in place when a
    // program is reused, and may only belong to an immutable volume.
    pub(crate) fn find(&mut self, inode: u32, size: usize) -> Option<usize> {
        let index = self
            .slots
            .iter()
            .position(|entry| entry.is_some_and(|slot| (slot.inode, slot.size) == (inode, size)))?;
        self.slots[..=index].rotate_right(1);
        self.slots[0].map(|slot| slot.offset)
    }

    fn room(&self, len: usize, limit: usize) -> Option<usize> {
        // A slot can be at any offset. Skip each overlapping extent at
        // most once, even if the last read changed the recency order.
        let mut start = 0;
        while start <= limit.checked_sub(len)? {
            let Some(hit) = self
                .slots
                .iter()
                .flatten()
                .find(|s| s.offset < start + len && start < s.offset + s.size)
            else {
                return Some(start);
            };
            start = (hit.offset + hit.size).next_multiple_of(16);
        }
        None
    }

    /// Reserve space before reading. An error or a short read must not leave
    /// a stale key for any bytes which may have been overwritten.
    pub(crate) fn prepare_miss(
        &mut self,
        size: usize,
        buf_len: usize,
        cacheable: bool,
    ) -> Result<(usize, bool), isize> {
        if size > buf_len {
            return Err(-27);
        }
        let aligned = size.checked_next_multiple_of(16).ok_or(-27isize)?;
        let limit = buf_len.saturating_sub(Self::SCRATCH_RESERVE);
        if cacheable && size >= Self::MIN_CACHE_BYTES && aligned <= limit {
            let mut n = self.slots.iter().flatten().count();
            while n == self.slots.len() || self.room(aligned, limit).is_none() {
                n -= 1;
                self.slots[n] = None;
            }
            self.used = self
                .slots
                .iter()
                .flatten()
                .map(|s| (s.offset + s.size).next_multiple_of(16))
                .max()
                .unwrap_or(0);
            return Ok((
                self.room(aligned, limit).expect("space after eviction"),
                true,
            ));
        }
        // Keep scripts and writable images out of the cache. Do not let
        // cached data crowd out interpreter scratch on larger images.
        if self.used.saturating_add(aligned) > limit {
            self.clear();
        }
        Ok((self.used, false))
    }

    pub(crate) fn commit(&mut self, inode: u32, size: usize, offset: usize) {
        debug_assert!(self.slots.last().unwrap().is_none());
        self.slots.rotate_right(1);
        self.slots[0] = Some(ExecSlot {
            inode,
            size,
            offset,
        });
        self.used = self.used.max((offset + size).next_multiple_of(16));
    }
}

impl shebang::ScriptHeaders {
    /// Only the first lookup is relative to execveat's fd. A script's
    /// interpreter uses ordinary execve lookup, including for nested scripts.
    #[allow(dead_code)]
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

    // 区分调用方指定的起始目录和后续解释器查找。解析可执行文件时的身份
    // 决定能否复用缓存，不能把主文件的缓存键用于解释器字节。
    /// Cached sibling of `resolve_at`: each lookup may hit an existing offset
    /// in `buffer` without re-reading or evicting other cached binaries.
    pub(crate) fn resolve_at_cached<'a, I>(
        &'a mut self,
        at: (usize, usize),
        path: &str,
        filename: &'a str,
        buffer: &mut [u8],
        mut load: impl FnMut((usize, usize), &str, &mut [u8]) -> Result<CachedExec<usize, I>, isize>,
    ) -> Result<CachedExec<shebang::Executable<'a>, I>, isize> {
        let mut identity = None;
        let mut key = None;
        let (offset, image) = self.resolve_ranges(filename, buffer, |name, out| {
            let (dir, lookup) = if identity.is_none() {
                (at, path)
            } else {
                (CWD, name)
            };
            let (off, size, id, ro_key) = load(dir, lookup, out)?;
            identity = Some(id);
            key = ro_key;
            Ok((off, size))
        })?;
        debug_assert!(!image.path.is_empty());
        Ok((offset, image, identity.expect("resolved executable"), key))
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

    /// Read vector pointers at their exact width. The string reader scans
    /// readable page fragments up to the first NUL and returns its offset,
    /// or ENAMETOOLONG if the terminator does not fit in the supplied slice.
    pub(crate) fn capture_call(
        &mut self,
        id: usize,
        args: [usize; 6],
        mut read: impl FnMut(usize, &mut [u8]) -> Result<(), isize>,
        mut read_string: impl FnMut(usize, &mut [u8]) -> Result<usize, isize>,
    ) -> Result<(usize, usize), isize> {
        let (at, [path, argv, envp]) = if id == 281 {
            let flags = args[4] as u32 as usize;
            if flags & !(0x100 | 0x1000) != 0 {
                return Err(-22);
            }
            (
                (args[0] as i32 as isize as usize, flags),
                [args[1], args[2], args[3]],
            )
        } else {
            (CWD, [args[0], args[1], args[2]])
        };
        // 路径、参数和环境都指向旧地址空间。先按字节保存字符串，后续换页表时只使用内核副本。
        let mut strings = 0;
        self.argc = 0;
        self.envc = 0;
        if path == 0 {
            return Err(EFAULT);
        }
        self.ends[0] = copy_cstr(path, &mut self.bytes, -36, &mut read_string)?;
        let mut used = self.ends[0];
        if used == 1 && at.1 & 0x1000 == 0 {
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
                // 两组向量共用条数上限。越界时报告 E2BIG，截断会让新程序收到一组不完整的参数。
                if strings == MAX_STRINGS {
                    return Err(E2BIG);
                }
                used += copy_cstr(addr, &mut self.bytes[used..], E2BIG, &mut read_string)?;
                strings += 1;
                self.ends[strings] = used;
                *count += 1;
                slot = slot.checked_add(word.len()).ok_or(EFAULT)?;
            }
        }
        Ok(at)
    }

    /// The job supervisor may supply a private temporary directory when the
    /// initial caller left TMPDIR unset. Never displace arguments or env vars.
    #[cfg(any(test, feature = "ltp-job-groups"))]
    pub(crate) fn default_tmpdir(
        &mut self,
        take: impl FnOnce(bool) -> Option<alloc::string::String>,
    ) {
        let n = self.argc + self.envc;
        let start = self.ends[n];
        let eligible = n < MAX_STRINGS
            && self.bytes.len() - start >= 31
            && !(self.argc..n)
                .any(|i| self.bytes[self.ends[i]..self.ends[i + 1]].starts_with(b"TMPDIR="));
        let Some(item) = take(eligible) else {
            return;
        };
        if !eligible {
            return;
        }
        let end = start + item.len();
        if end >= self.bytes.len() {
            return;
        }
        self.bytes[start..end].copy_from_slice(item.as_bytes());
        self.bytes[end] = 0;
        self.envc += 1;
        self.ends[n + 1] = end + 1;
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
    read_string: &mut impl FnMut(usize, &mut [u8]) -> Result<usize, isize>,
) -> Result<usize, isize> {
    if dest.is_empty() {
        return Err(too_long);
    }
    let len = match read_string(start, dest) {
        Err(-36) => return Err(too_long),
        result => result?,
    };
    // Both architecture readers copy the payload only. Account for the
    // terminator even on an empty argument or the final byte of the budget.
    *dest.get_mut(len).ok_or(too_long)? = 0;
    Ok(len + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_cache_reuses_cold_slots_without_overwriting_an_active_image() {
        let mut cache = ExecBufferCache::EMPTY;
        let len = ExecBufferCache::MIN_CACHE_BYTES;
        let total = ExecBufferCache::SCRATCH_RESERVE + 4 * len;
        for i in 0..4 {
            let (at, store) = cache.prepare_miss(len, total, true).unwrap();
            assert!(store);
            assert_eq!(at, i * len);
            cache.commit(i as u32, len, at);
        }
        assert_eq!(cache.find(0, len), Some(0));
        let (at, store) = cache.prepare_miss(len - 1, total, false).unwrap();
        assert!(!store);
        assert_eq!(at, 0);
        assert_eq!(cache.used(), 0);

        for i in 0..4 {
            let (at, _) = cache.prepare_miss(len, total, true).unwrap();
            cache.commit(i, len, at);
        }
        assert_eq!(cache.find(0, len), Some(0));
        let (at, store) = cache.prepare_miss(len, total, true).unwrap();
        assert!(store);
        assert_eq!(at, len);
        // Simulate a failed read. The overwritten image must stay invalid.
        assert_eq!(cache.find(1, len), None);
        assert_eq!(cache.find(0, len), Some(0));
        assert_eq!(cache.find(0, len + 1), None);
        assert_eq!(cache.find(3, len), Some(3 * len));
        let (at, store) = cache.prepare_miss(2 * len - 3, total, true).unwrap();
        assert!(store);
        assert_eq!(at, len);
        cache.commit(10, 2 * len - 3, at);
        assert_eq!(cache.find(2, len), None);
        assert_eq!(cache.find(0, len), Some(0));
        assert_eq!(cache.find(3, len), Some(3 * len));
        assert_eq!(cache.used(), 4 * len);
        assert_eq!(cache.prepare_miss(total + 1, total, true), Err(-27));
    }

    // Model a readable prefix followed by an unmapped page. Count calls to
    // the string reader independently from exact-width vector loads.
    fn capture(
        input: &mut ExecInput,
        user: &[u8],
        id: usize,
        args: [usize; 6],
        strings: &mut Vec<usize>,
    ) -> Result<(usize, usize), isize> {
        input.capture_call(
            id,
            args,
            |addr, out| {
                assert_eq!(out.len(), size_of::<usize>());
                let end = addr.checked_add(out.len()).ok_or(EFAULT)?;
                out.copy_from_slice(user.get(addr..end).ok_or(EFAULT)?);
                Ok(())
            },
            |addr, out| {
                strings.push(addr);
                let src = user.get(addr..).ok_or(EFAULT)?;
                let available = src.len().min(out.len());
                let Some(len) = src[..available].iter().position(|&b| b == 0) else {
                    return Err(if available < out.len() { EFAULT } else { -36 });
                };
                out[..len].copy_from_slice(&src[..len]);
                Ok(len)
            },
        )
    }

    #[test]
    fn scratch_environment_is_only_a_default() {
        let mut input = ExecInput::EMPTY;
        input.bytes[..2].copy_from_slice(b"x\0");
        input.ends[0] = 2;
        input.default_tmpdir(|ok| {
            assert!(ok);
            Some("TMPDIR=/custom".into())
        });
        input.default_tmpdir(|ok| {
            assert!(!ok);
            None
        });
        input.with_vectors(|_, _, env| assert_eq!(env, &[b"TMPDIR=/custom"]));
        input.envc = MAX_STRINGS;
        input.default_tmpdir(|ok| {
            assert!(!ok);
            None
        });
    }

    #[test]
    fn copies_path_and_byte_vectors_and_stops_at_the_first_nul() {
        let mut user = [0u8; 128];
        user[1..6].copy_from_slice(b"echo\0");
        user[6..8].copy_from_slice(b"\xff\0");
        user[8..12].copy_from_slice(b"K=\xfe\0");
        user[32..40].copy_from_slice(&6usize.to_ne_bytes());
        user[64..72].copy_from_slice(&8usize.to_ne_bytes());
        let mut input = ExecInput::EMPTY;
        let mut strings = Vec::new();
        let args = [1, 32, 64, 0, 0, 0];
        assert_eq!(capture(&mut input, &user, 221, args, &mut strings), Ok(CWD));
        assert_eq!(strings, [1, 6, 8]);
        input.with_vectors(|p, a, e| {
            assert_eq!(p, "echo");
            assert_eq!(a, &[b"\xff"]);
            assert_eq!(e, &[b"K=\xfe"]);
        });
        for args in [[1, 127, 0, 0, 0, 0], [0; 6]] {
            assert_eq!(
                capture(&mut input, &user, 221, args, &mut strings),
                Err(EFAULT)
            );
        }
        capture(&mut input, &user, 221, [1, 0, 0, 0, 0, 0], &mut strings).unwrap();
        input.with_vectors(|_, a, e| assert!(a.is_empty() && e.is_empty()));
    }

    #[test]
    fn page_end_nul_and_fault_before_terminator() {
        let mut input = ExecInput::EMPTY;
        let mut user = [0u8; 8192];
        user[1..3].copy_from_slice(b"x\0");
        user[8..16].copy_from_slice(&4094usize.to_ne_bytes());
        user[4094..4098].copy_from_slice(b"a\0b\0");
        let args = [1, 8, 0, 0, 0, 0];
        let mut strings = Vec::new();
        capture(&mut input, &user[..4096], 221, args, &mut strings).unwrap();
        input.with_vectors(|_, a, _| assert_eq!(a, &[b"a"]));
        user[4095] = b'a';
        assert_eq!(
            capture(&mut input, &user[..4096], 221, args, &mut strings),
            Err(EFAULT)
        );
        capture(&mut input, &user, 221, args, &mut strings).unwrap();
        input.with_vectors(|_, a, _| assert_eq!(a, &[b"aab"]));
        assert_eq!(strings, [1, 4094, 1, 4094, 1, 4094]);
    }

    #[test]
    fn bounds_vectors_and_string_bytes_without_truncating() {
        let mut input = ExecInput::EMPTY;
        let mut user = [0u8; MAX_BYTES + 64];
        user[1] = b'x';
        let mut strings = Vec::new();
        let args = [1, 8, 0, 0, 0, 0];
        for i in 1..=MAX_STRINGS {
            user[i * 8..i * 8 + 8].copy_from_slice(&2usize.to_ne_bytes());
        }
        capture(&mut input, &user, 221, args, &mut strings).unwrap();
        input.with_vectors(|_, a, _| assert_eq!(a.len(), MAX_STRINGS));
        let extra = (MAX_STRINGS + 1) * 8;
        user[extra..extra + 8].copy_from_slice(&2usize.to_ne_bytes());
        assert_eq!(
            capture(&mut input, &user, 221, args, &mut strings),
            Err(E2BIG)
        );

        user[8..16].copy_from_slice(&32usize.to_ne_bytes());
        user[16..24].fill(0);
        let last = 32 + MAX_BYTES - 3;
        user[32..last].fill(b'a');
        capture(&mut input, &user, 221, args, &mut strings).unwrap();
        input.with_vectors(|_, a, _| assert_eq!(a[0].len(), MAX_BYTES - 3));
        user[last] = b'a';
        assert_eq!(
            capture(&mut input, &user, 221, args, &mut strings),
            Err(E2BIG)
        );
        user[1..=MAX_BYTES].fill(b'x');
        assert_eq!(
            capture(&mut input, &user, 221, args, &mut strings),
            Err(-36)
        );
    }

    #[test]
    fn execveat_validates_flags_before_reading_and_only_decodes_the_path() {
        let mut input = ExecInput::EMPTY;
        let mut strings = Vec::new();
        let mut args = [7, 1, 0, 0, 0x200, 0];
        assert_eq!(capture(&mut input, &[], 281, args, &mut strings), Err(-22));
        assert!(strings.is_empty());
        args[4] = 0;
        assert_eq!(
            capture(&mut input, &[0, 0], 281, args, &mut strings),
            Err(-2)
        );
        args[4] = 0x1000;
        assert_eq!(
            capture(&mut input, &[0, 0], 281, args, &mut strings),
            Ok((7, 0x1000))
        );
        assert_eq!(
            capture(&mut input, &[0, 0xff, 0], 281, args, &mut strings),
            Err(-22)
        );
    }
}
