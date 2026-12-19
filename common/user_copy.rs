// SPDX-License-Identifier: GPL-3.0-only
//! Scalar copies between validated user pages and kernel RAM.
//! Page walkers own permission checks, COW and lifetime management.

/// # Safety
/// The ranges must be valid, initialized at the source, disjoint and
/// stable throughout the operation. Never use for device registers.
#[inline]
pub(crate) unsafe fn copy(src: *const u8, dst: *mut u8, len: usize) {
    let mut off = 0;
    if len >= 128 && src.cast::<u64>().is_aligned() && dst.cast::<u64>().is_aligned() {
        // Handle partial pages too. A page-aligned pipe and a page+16
        // malloc buffer still admit aligned transfers on both sides.
        let end = len & !63;
        while off < end {
            // SAFETY: each full cache line is inside both ranges. Fixed
            // word stores prevent lowering the loop back to byte memcpy.
            unsafe {
                let from = src.add(off).cast::<u64>();
                let to = dst.add(off).cast::<u64>();
                for i in 0..8 {
                    to.add(i).write_volatile(from.add(i).read());
                }
            }
            off += 64;
        }
    }
    if off < len {
        // SAFETY: byte alignment suffices for the remaining disjoint ranges.
        unsafe { src.add(off).copy_to_nonoverlapping(dst.add(off), len - off) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[repr(align(4096))]
    struct Aligned([u8; 8192]);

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
