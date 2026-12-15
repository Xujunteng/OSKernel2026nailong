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
    if (0x16..=0x19).contains(&op) {
        let condition = if op < 0x18 {
            j == regs[rd] // BEQ, BNE
        } else {
            (j as isize) < (regs[rd] as isize) // BLT, BGE
        };
        let offset = (insn >> 10) as i16 as isize * 4;
        return Some(if condition == (op & 1 == 0) {
            pc.wrapping_add_signed(offset)
        } else {
            next
        });
    }
    let imm = ((insn as i32) << 10 >> 20) as usize;
    let value = match insn >> 22 {
        0xa => j.wrapping_add(imm) as i32 as usize, // ADDI.W
        0xb => j.wrapping_add(imm),                 // ADDI.D
        _ if insn >> 15 == 0x81 => (j << ((insn >> 10) & 31)) as i32 as usize, // SLLI.W
        _ => return None,
    };
    if rd != 0 {
        regs[rd] = value;
    }
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(step(0x5000_0000, &mut regs, 16), None);
        assert_eq!(step(0x2800_0000, &mut regs, 16), None);
        assert_eq!(regs, saved);
    }
}
