// SPDX-License-Identifier: GPL-3.0-only
//! Copies between validated user pages and kernel RAM.
//! Page walkers own permission checks, COW and lifetime management.

/// # Safety
/// The ranges must be valid, initialized at the source, disjoint and
/// stable throughout the operation. Never use for device registers.
#[inline]
pub(crate) unsafe fn copy(src: *const u8, dst: *mut u8, len: usize) {
    if cfg!(all(target_arch = "loongarch64", target_os = "none")) {
        // SAFETY: LA 的通用 memcpy 同时处理对齐大块、任意错位和页尾。
        unsafe { src.copy_to_nonoverlapping(dst, len) };
        return;
    }
    let mut off = 0;
    if len >= 128 && src.cast::<u64>().is_aligned() && dst.cast::<u64>().is_aligned() {
        // Handle partial pages too. A page-aligned pipe and a page+16
        // malloc buffer still admit aligned transfers on both sides.
        // Group loads ahead of stores. Alternating accesses to two pages
        // with the same offset can repeatedly displace each translation.
        const STEP: usize = if cfg!(target_arch = "riscv64") {
            128
        } else {
            64
        };
        let end = len & !(STEP - 1);
        while off < end {
            // SAFETY: each complete chunk is inside both ranges. Fixed
            // word stores prevent lowering the loop back to byte memcpy.
            unsafe {
                let from = src.add(off).cast::<u64>();
                let to = dst.add(off).cast::<u64>();
                let words: [u64; STEP / 8] = core::array::from_fn(|i| from.add(i).read_volatile());
                for (i, v) in words.into_iter().enumerate() {
                    to.add(i).write_volatile(v);
                }
            }
            off += STEP;
        }
    }
    if off < len {
        // SAFETY: byte alignment suffices for the remaining disjoint ranges.
        unsafe { src.add(off).copy_to_nonoverlapping(dst.add(off), len - off) };
    }
}

/// Prepare a bounded transfer without holding a borrow of the pipe or RAM.
/// No translation or page faults are permitted during the returned callback.
///
/// # Safety
/// resolve must supply a resident mapping permitting the access direction.
/// Until the last callback invocation, pages must stay pinned and disjoint
/// from all the passed blocks. Call only on the active, stopped user task.
#[cfg_attr(target_arch = "riscv64", allow(dead_code))] // The boot-only RV image builds user_copy without a VFS.
pub(crate) unsafe fn page_stream(
    address: usize,
    len: usize,
    to_user: bool,
    mut resolve: impl FnMut(usize, usize) -> Option<*mut u8>,
) -> Option<impl FnMut(usize, &mut [u8; 4096])> {
    const PAGE: usize = 4096;
    if len == 0 || len > 16 * PAGE || !len.is_multiple_of(PAGE) {
        return None;
    }
    let end = address.checked_add(len)?;
    // A 64 KiB buffer can span up to 17 discontiguous mappings.
    let mut pages = [core::ptr::null_mut(); 17];
    let first = PAGE - address % PAGE;
    let mut at = address;
    // 先解析全部片段，再构造复制回调。末页解析失败时还没有搬运任何一块，
    // 调用方可以从头选择其他传输方式。
    for slot in &mut pages {
        let n = (PAGE - at % PAGE).min(end - at);
        *slot = resolve(at, n)?;
        at += n;
        if at == end {
            break;
        }
    }
    Some(move |index: usize, buffer: &mut [u8; PAGE]| {
        assert!(index < len / PAGE);
        let move_bytes = |user: *mut u8, bytes: &mut [u8]| unsafe {
            if to_user {
                copy(bytes.as_ptr(), user, bytes.len());
            } else {
                copy(user, bytes.as_mut_ptr(), bytes.len());
            }
        };
        // Only the first resolution starts at the exact user pointer.
        // Every following page pointer starts at its aligned base.
        // index 按传输块计数。若用户地址不对齐，每块都横跨两张用户页，
        // 第一段长度始终为 first，后一段从下一页的页首开始。
        let start = if index == 0 {
            pages[0]
        } else {
            // SAFETY: non-final pages are fully resolved up to this
            // starting offset plus the leading fragment's length.
            unsafe { pages[index].add(address % PAGE) }
        };
        move_bytes(start, &mut buffer[..first]);
        if first < PAGE {
            move_bytes(pages[index + 1], &mut buffer[first..]);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[repr(align(4096))]
    struct Aligned([u8; 8192]);

    #[test]
    fn page_stream_validates_every_fragment_before_copying() {
        const P: usize = 4096;
        const N: usize = 16 * P;
        let mut storage = vec![0xab; N + P];
        let mut blocks = vec![[0u8; P]; 16];
        for (i, byte) in blocks.iter_mut().flatten().enumerate() {
            *byte = (i * 31 + i / 97) as u8;
        }
        // Consecutive virtual pages are backed by frames in reverse order.
        for offset in [0, 1, 16, 128, P - 1] {
            storage.fill(0xab);
            let base = storage.as_mut_ptr();
            let resolve = |addr: usize, count: usize| {
                assert!(count > 0 && addr % P + count <= P);
                Some(base.wrapping_add((16 - addr / P) * P + addr % P))
            };
            // SAFETY: storage is disjoint from blocks and remains allocated
            // and exclusively accessed by the callback until its last use.
            let mut output = unsafe { page_stream(offset, N, true, resolve) }.unwrap();
            for (i, block) in blocks.iter_mut().enumerate() {
                output(i, block);
            }
            let mut scratch = [0; P];
            let mut input = unsafe { page_stream(offset, N, false, resolve) }.unwrap();
            for (i, block) in blocks.iter().enumerate() {
                input(i, &mut scratch);
                assert_eq!(&scratch, block);
            }
            let bytes = storage
                .chunks_exact(P)
                .rev()
                .flatten()
                .copied()
                .collect::<Vec<_>>();
            assert_eq!(bytes[offset..offset + N], *blocks.as_flattened());
            assert!(
                bytes[..offset]
                    .iter()
                    .chain(&bytes[offset + N..])
                    .all(|b| *b == 0xab)
            );
        }
        for (at, len) in [(0, 0), (1, P - 1), (0, N + P), (usize::MAX - 1, P)] {
            assert!(unsafe { page_stream(at, len, true, |_, _| panic!()) }.is_none());
        }
        let base = storage.as_mut_ptr();
        let mut count = 0;
        let missing_tail = |addr: usize, _: usize| {
            count += 1;
            (addr < N).then_some(base.wrapping_add(addr))
        };
        assert!(unsafe { page_stream(16, N, true, missing_tail) }.is_none());
        assert_eq!(count, 17);
    }

    #[test]
    fn exact_ranges_for_aligned_partial_and_unaligned_transfers() {
        let a = Aligned(core::array::from_fn(|n| (n * 37 + n / 71) as u8));
        for (s, d) in [(0, 0), (0, 16), (16, 0), (1, 1), (4, 8), (8, 7), (4095, 13)] {
            for n in [
                0, 1, 7, 8, 63, 64, 127, 128, 129, 251, 256, 4080, 4095, 4096,
            ] {
                let mut b = Aligned([0xab; 8192]);
                // SAFETY: separate arrays with room for every offset/length.
                unsafe { copy(a.0.as_ptr().add(s), b.0.as_mut_ptr().add(d), n) };
                assert_eq!(&a.0[s..s + n], &b.0[d..d + n]);
                assert!(b.0[..d].iter().chain(&b.0[d + n..]).all(|c| *c == 0xab));
            }
        }
    }
}
