// SPDX-License-Identifier: GPL-3.0-only
//! Register-only instructions between guarded data accesses.
/// Only commit decoded register operations. The caller checks the next
/// instruction address, including branch targets, before fetching again.
#[inline]
pub(crate) fn step(insn: u32, regs: &mut [usize; 32], pc: usize) -> Option<usize> {
    let rd = (insn & 31) as usize;
    let j = regs[((insn >> 5) & 31) as usize];
    let next = pc.wrapping_add(4);
    let op = insn >> 26;
    if (0x10..=0x11).contains(&op) || op == 0x14 {
        // BEQZ/BNEZ use I21, B uses I26. Both place imm[15:0] at bit 10.
        let shift = if op == 0x14 { 6 } else { 11 };
        let words = (insn << 16) | ((insn >> 10) & 0xffff);
        let delta = ((words << shift) as i32 >> shift) as isize * 4;
        return Some(if op == 0x14 || (j == 0) == (op == 0x10) {
            pc.wrapping_add_signed(delta)
        } else {
            next
        });
    }
    if (0x16..=0x1b).contains(&op) {
        let condition = match op {
            0x16 | 0x17 => j == regs[rd],
            0x18 | 0x19 => (j as isize) < (regs[rd] as isize),
            _ => j < regs[rd],
        };
        let offset = (insn >> 10) as i16 as isize * 4;
        return Some(if condition == (op & 1 == 0) {
            pc.wrapping_add_signed(offset)
        } else {
            next
        });
    }
    let imm = ((insn as i32) << 10 >> 20) as usize;
    let uimm = ((insn >> 10) & 0xfff) as usize;
    let k = regs[uimm & 31];
    let value = match insn >> 22 {
        0xa => j.wrapping_add(imm) as i32 as usize, // ADDI.W
        0xb => j.wrapping_add(imm),                 // ADDI.D
        0xd => j & uimm,
        0xe => j | uimm,
        0xf => j ^ uimm,
        _ if insn >> 25 == 0xa => ((insn << 7) & 0xffff_f000) as i32 as usize, // LU12I.W
        _ if insn >> 16 == 0x41 => j << (uimm & 63),                           // SLLI.D
        _ if insn >> 10 == 0x17 => j as i8 as usize,                           // EXT.W.B
        _ if insn >> 15 == 0x81 => (j << ((insn >> 10) & 31)) as i32 as usize, // SLLI.W
        _ => match insn >> 15 {
            0x20 => j.wrapping_add(k) as i32 as usize,
            0x21 => j.wrapping_add(k),
            0x22 => j.wrapping_sub(k) as i32 as usize,
            0x23 => j.wrapping_sub(k),
            0x29 => j & k,
            0x2a => j | k,
            0x2b => j ^ k,
            0x2d => j & !k,
            0x38 => j.wrapping_mul(k) as i32 as usize,
            _ => return None,
        },
    };
    if rd != 0 {
        regs[rd] = value;
    }
    Some(next)
}

/// Execute a counted group of STX.B streams with a shared unit stride.
/// Only the induction register changes. Keep the order even for overlapping
/// streams. Return the PC delta, or None to run the normal scalar path.
pub(crate) fn byte_loop(
    words: &[u32],
    regs: &mut [usize; 32],
    base: usize,
    page: &mut [u8],
    budget: usize,
    mut pending: impl FnMut() -> bool,
) -> Option<usize> {
    let n = words.iter().take_while(|&&w| w >> 15 == 0x7020).count();
    if !(1..=4).contains(&n) {
        return None;
    }
    let inc = *words.get(n)?;
    let branch = *words.get(n + 1)?;
    let idx = inc & 31;
    let limit = branch & 31;
    // ADDI.D idx,idx,1 and BNE idx,limit,first_store
    if idx == 0
        || idx == limit
        || inc != (0x02c0_0400 | idx << 5 | idx)
        || branch >> 26 != 0x17
        || (branch >> 5) & 31 != idx
        || (branch >> 10) as i16 != -(n as i16 + 1)
    {
        return None;
    }
    let i = idx as usize;
    let width = n + 2;
    let mut count = (budget / width).min(regs[limit as usize].wrapping_sub(regs[i]));
    let mut stores = [(0, 0); 4];
    for (&word, slot) in words[..n].iter().zip(&mut stores) {
        let (d, j, k) = (word & 31, (word >> 5) & 31, (word >> 10) & 31);
        if d == idx || (j == idx) == (k == idx) {
            return None;
        }
        let addr = regs[j as usize].wrapping_add(regs[k as usize]);
        let offset = addr.checked_sub(base)?;
        count = count.min(page.len().checked_sub(offset)?);
        *slot = (offset, regs[d as usize] as u8);
    }
    if count < 2 {
        return None;
    }
    let mut done = 0;
    while done < count && !pending() {
        let end = (done + 16 / width).min(count);
        for k in done..end {
            for &(offset, value) in &stores[..n] {
                page[offset + k] = value;
            }
        }
        done = end;
    }
    regs[i] = regs[i].wrapping_add(done);
    Some(if regs[i] == regs[limit as usize] {
        width * 4
    } else {
        0
    })
}

/// Fold complete iterations of a word scan. The two comparisons test for
/// zero and an invariant register, in either order. Stop *before* the first
/// matching load so the scalar path handles its exact branch and pointer.
/// Each completed cycle returns to the same load after four instructions.
pub(crate) fn scan(
    code: &[u32],
    pc: usize,
    regs: &mut [usize; 32],
    data: &[u32],
    budget: usize,
    mut pending: impl FnMut() -> bool,
) -> usize {
    let Some(&[load, cmp, third, ..]) = code.get(pc..) else {
        return 0;
    };
    let value = load & 31;
    let base = (load >> 5) & 31;
    if load & !0x3ff != 0x2400_0000
        || value == 0
        || base == 0
        || value == base
        || (cmp >> 5) & 31 != value
    {
        return 0;
    }
    let inc = 0x02c0_1000 | (base << 5) | base;
    let key = match cmp >> 26 {
        // ADDI.D; LDPTR.W; BEQZ; BNE back to ADDI.D
        0x10 if pc > 0 && code[pc - 1] == inc && third & !31 == (0x5fff_f400 | value << 5) => {
            third & 31
        }
        // LDPTR.W; BEQ; ADDI.D; BNEZ back to LDPTR.W
        0x16 if third == inc && code.get(pc + 3) == Some(&(0x47ff_f41f | value << 5)) => cmp & 31,
        _ => return 0,
    };
    if key == base || key == value {
        return 0;
    }
    let target = regs[key as usize];
    let mut done = 0;
    for &word in data.iter().take(budget / 4) {
        if done & 15 == 0 && pending() {
            break;
        }
        let word = word as i32 as usize;
        if word == 0 || word == target {
            break;
        }
        regs[value as usize] = word;
        done += 4;
    }
    regs[base as usize] = regs[base as usize].wrapping_add(done);
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_preserves_the_stop_iteration_and_sign_extension() {
        let code = [0x02c0_12f7, 0x2400_02ec, 0x4000_1180, 0x5fff_f585];
        let mut r = [0; 32];
        r[23] = 0x1000;
        r[5] = 7;
        let words = [1, 2, 3, u32::MAX, 7, 0];
        let mut polls = 0;
        assert_eq!(
            scan(&code, 1, &mut r, &words, 100, || {
                polls += 1;
                polls > 1
            }),
            16
        );
        assert_eq!(r[12], usize::MAX);
        assert_eq!(r[23], 0x1010);
        let saved = r;
        assert_eq!(scan(&code, 1, &mut r, &words[4..], 100, || false), 0);
        assert_eq!(r, saved);
        assert_eq!(scan(&code, 1, &mut r, &words[5..], 100, || false), 0);
        assert_eq!(r, saved);
    }

    #[test]
    fn scan_checks_aliases_page_and_instruction_budget() {
        let code = [0x2400_008c, 0x5800_1185, 0x02c0_1084, 0x47ff_f59f];
        let mut r = [0; 32];
        r[5] = usize::MAX;
        let words = [9, 10, 11, u32::MAX];
        assert_eq!(scan(&code, 0, &mut r, &words, 11, || false), 8);
        assert_eq!(r[4], 8);
        assert_eq!(r[12], 10);
        assert_eq!(scan(&code, 0, &mut r, &words[2..], 100, || false), 4);
        assert_eq!(scan(&code, 0, &mut r, &words[..2], 100, || false), 8);
        let saved = r;
        for (slot, bad) in [
            (0, 0x2400_0084),
            (1, 0x5800_1184),
            (2, 0x02c0_0c84),
            (3, 0x47ff_f19f),
        ] {
            let mut changed = code;
            changed[slot] = bad;
            assert_eq!(scan(&changed, 0, &mut r, &words, 100, || false), 0);
        }
        assert_eq!(scan(&code[..3], 0, &mut r, &words, 100, || false), 0);
        assert_eq!(r, saved);
    }

    #[test]
    fn byte_loop_stops_at_timer_budget_page_and_limit() {
        // stx.b t3,t2,t6; stx.b t3,t2,t5; addi.d t2,t2,1; bne t2,t4,-12
        let words = [0x3810_49cf, 0x3810_45cf, 0x02c0_05ce, 0x5fff_f5d0];
        let mut r = [0usize; 32];
        r[15..=18].copy_from_slice(&[0xab, 12, 0x1008, 0x1000]);
        let mut page = [0; 16];
        let mut polls = 0;
        assert_eq!(
            byte_loop(&words, &mut r, 0x1000, &mut page, 128, || {
                polls += 1;
                polls == 2
            }),
            Some(0)
        );
        assert_eq!(r[14], 4);
        assert_eq!(
            page,
            [
                0xab, 0xab, 0xab, 0xab, 0, 0, 0, 0, 0xab, 0xab, 0xab, 0xab, 0, 0, 0, 0
            ]
        );
        assert_eq!(
            byte_loop(&words, &mut r, 0x1000, &mut page, 11, || false),
            Some(0)
        );
        assert_eq!(r[14], 6);
        assert_eq!(
            byte_loop(&words, &mut r, 0x1000, &mut page, 128, || false),
            Some(0)
        );
        assert_eq!(r[14], 8);
        assert_eq!(page, [0xab; 16]);
        r[17] = 0x1003;
        assert_eq!(
            byte_loop(&words, &mut r, 0x1000, &mut page, 128, || false),
            Some(16)
        );
        assert_eq!(r[14], 12);
    }

    #[test]
    fn ambiguous_byte_loops_fall_back_without_writing() {
        let mut r = [0usize; 32];
        r[15..=18].copy_from_slice(&[0xab, 12, 0x1008, 0x1000]);
        let saved = r;
        let mut page = [0; 16];
        for w in [
            [0x3810_49ce, 0x02c0_05ce, 0x5fff_f9d0], // value changes
            [0x3810_39cf, 0x02c0_05ce, 0x5fff_f9d0], // double stride
            [0x3810_49cf, 0x02c0_09ce, 0x5fff_f9d0], // +2
            [0x3810_49cf, 0x02c0_05ce, 0x5fff_f5d0], // different target
            [0x3810_49cf, 0x02c0_05ce, 0x5fff_f9ce], // compare to self
        ] {
            assert_eq!(
                byte_loop(&w, &mut r, 0x1000, &mut page, 128, || false),
                None
            );
        }
        assert_eq!(page, [0; 16]);
        assert_eq!(r, saved);
    }
    // Instruction words assembled with LoongArch GNU as.
    #[test]
    fn split_offsets_and_unsigned_branches() {
        let mut regs = [0; 32];
        assert_eq!(step(0x43ff_fc9f, &mut regs, 0), Some(usize::MAX - 3));
        assert_eq!(step(0x4400_0880, &mut regs, 16), Some(20));
        assert_eq!(step(0x53ff_fbff, &mut regs, 16), Some(8));
        assert_eq!(step(0x5000_0001, &mut regs, 0), Some(1 << 18));
        assert_eq!(step(0x4000_0010, &mut regs, 1 << 22), Some(0));
        regs[4] = usize::MAX;
        assert_eq!(step(0x43ff_fc9f, &mut regs, 16), Some(20));
        assert_eq!(step(0x4400_0880, &mut regs, 16), Some(24));
        assert_eq!(step(0x6bff_f485, &mut regs, 16), Some(20));
        assert_eq!(step(0x6c00_1085, &mut regs, 16), Some(32));
    }

    #[test]
    fn integer_registers_follow_la64_widths() {
        let mut regs = [0; 32];
        regs[4] = 0x7fff_ffff;
        regs[5] = 2;
        for (insn, result) in [
            (0x0010_1486, 0xffff_ffff_8000_0001),
            (0x0010_9486, 0x8000_0001),
            (0x001c_1486, usize::MAX - 1),
            (0x1500_0006, 0xffff_ffff_8000_0000),
            (0x037f_fc86, 4095),
            (0x03ff_fc86, 0x7fff_f000),
            (0x0041_fc86, 1 << 63),
            (0x0000_5c86, usize::MAX),
        ] {
            assert_eq!(step(insn, &mut regs, 8), Some(12));
            assert_eq!(regs[6], result);
        }
        regs[4] = 1 << 32;
        for (insn, result) in [
            (0x0011_1486, usize::MAX - 1),
            (0x0011_9486, 0xffff_fffe),
            (0x0015_1486, 0x1_0000_0002),
            (0x0014_9486, 0),
            (0x0015_9486, 0x1_0000_0002),
            (0x0016_9486, 0x1_0000_0000),
            (0x03bf_fc86, 0x1_0000_0fff),
        ] {
            assert_eq!(step(insn, &mut regs, 8), Some(12));
            assert_eq!(regs[6], result);
        }
    }

    #[test]
    fn word_arithmetic_sign_extends_and_preserves_zero() {
        let mut regs = [0; 32];
        let add = (0xa << 22) | (0xfff << 10);
        assert_eq!(step(add | 2, &mut regs, 4), Some(8));
        assert_eq!(regs[2], usize::MAX);
        assert_eq!(step(add, &mut regs, 8), Some(12));
        assert_eq!(regs[0], 0);
        assert_eq!(
            step((0xb << 22) | (1 << 10) | (2 << 5) | 2, &mut regs, 8),
            Some(12)
        );
        assert_eq!(regs[2], 0);
        regs[3] = 0x4000_0000;
        assert_eq!(
            step((0x81 << 15) | (1 << 10) | (3 << 5) | 3, &mut regs, 12),
            Some(16)
        );
        assert_eq!(regs[3], (-2147483648isize) as usize);
    }

    #[test]
    fn only_take_the_selected_path() {
        let mut regs = [0; 32];
        regs[2] = usize::MAX;
        let back = (0xfffe << 10) | (2 << 5);
        assert_eq!(step((0x18 << 26) | back, &mut regs, 16), Some(8));
        assert_eq!(step((0x19 << 26) | back, &mut regs, 16), Some(20));
        assert_eq!(step((0x16 << 26) | back, &mut regs, 16), Some(20));
        assert_eq!(step((0x17 << 26) | back, &mut regs, 16), Some(8));
        let saved = regs;
        assert_eq!(step(0, &mut regs, 16), None);
        assert_eq!(step(0x4c00_0020, &mut regs, 16), None);
        assert_eq!(step(0x2800_0000, &mut regs, 16), None);
        assert_eq!(regs, saved);
    }
}
