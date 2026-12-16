// SPDX-License-Identifier: GPL-3.0-only
//! Four-page PLV3 block cache. Only reviewed straight-line instructions
//! are copied. All branch destinations stay in the window or trap to PLV0.
const TEMP: u32 = 21;
const EDGE: u32 = 0x002a_0000; // break 0
const STOP: u32 = EDGE + 1;
const WORDS: usize = 4096;

#[repr(C, align(4096))]
pub(crate) struct Block {
    pub(crate) words: [u32; WORDS],
    pub(crate) original: [usize; WORDS],
    source: [(usize, u32); WORDS],
    recorded: usize,
    used: usize,
    starts: [(usize, usize); 512],
    count: usize,
    side: usize,
    branches: [usize; WORDS],
}

impl Block {
    pub(crate) const EMPTY: Self = Self {
        words: [STOP; WORDS],
        original: [0; WORDS],
        source: [(0, 0); WORDS],
        recorded: 0,
        used: 0,
        starts: [(0, 0); 512],
        count: 0,
        side: WORDS,
        branches: [0; WORDS],
    };

    pub(crate) fn clear(&mut self) {
        self.used = 0;
        self.recorded = 0;
        self.count = 0;
        self.side = WORDS;
    }

    pub(crate) fn valid(&self, pc: usize, fetch: impl FnMut(usize) -> Option<u32>) -> bool {
        self.starts[..self.count]
            .iter()
            .any(|&(addr, _)| addr == pc)
            && self.unchanged(fetch)
    }

    pub(crate) fn unchanged(&self, mut fetch: impl FnMut(usize) -> Option<u32>) -> bool {
        self.source[..self.recorded]
            .iter()
            .all(|&(addr, w)| fetch(addr) == Some(w))
    }

    fn branch(&mut self, w: u32, pc: usize, target: usize) {
        self.side -= 1;
        self.words[self.side] = EDGE;
        self.original[self.side] = target;
        self.branches[self.side] = self.used;
        self.emit(
            (w & if w >> 26 >= 0x16 {
                0xfc00_03ff
            } else {
                0xfc00_03e0
            }) | (((self.side - self.used) as u32) << 10),
            pc,
        );
    }

    fn check_base(&mut self, base: u32, pc: usize) {
        self.emit(0x0045_0000 | (40 << 10) | base << 5 | TEMP, pc);
        self.side -= 1;
        self.original[self.side] = pc;
        self.words[self.side] = STOP;
        self.emit(
            0x4400_0000 | (((self.side - self.used) as u32) << 10) | TEMP << 5,
            pc,
        );
    }

    // Amortize one high-address check over eight iterations of a
    // scalar word search. No speculative loads or register reordering.
    fn scan(&mut self, pc: usize, fetch: &mut impl FnMut(usize) -> Option<u32>) -> Option<()> {
        if self.used + 64 >= self.side || self.recorded + 4 > WORDS {
            return None;
        }
        let first = fetch(pc)?;
        let before = first >> 22 == 11;
        if !before && first & !1023 != 0x2400_0000 {
            return None;
        }
        let code = [first, fetch(pc + 4)?, fetch(pc + 8)?, fetch(pc + 12)?];
        let [inc, load, cmp, back] = if before {
            code
        } else {
            [code[2], code[0], code[1], code[3]]
        };
        let base = load >> 5 & 31;
        let val = load & 31;
        if load & !1023 != 0x2400_0000
            || inc != 0x02c0_1000 | base << 5 | base
            || [0, TEMP].contains(&base)
            || [0, TEMP, base].contains(&val)
            || cmp >> 5 & 31 != val
        {
            return None;
        }
        let exit = if before {
            if cmp >> 26 != 0x10 || back & !31 != 0x5fff_f400 | val << 5 || back & 31 == TEMP {
                return None;
            }
            let off = ((((cmp << 16) | (cmp >> 10 & 65535)) << 11) as i32 >> 11) as isize;
            (pc + 8).wrapping_add_signed(off * 4)
        } else {
            if cmp >> 26 != 0x16 || cmp & 31 == TEMP || back != 0x47ff_f41f | val << 5 {
                return None;
            }
            (pc + 4).wrapping_add_signed((cmp >> 10) as i16 as isize * 4)
        };
        for (i, w) in code.into_iter().enumerate() {
            self.source[self.recorded] = (pc + 4 * i, w);
            self.recorded += 1;
        }
        let start = self.used;
        self.check_base(base, pc);
        for _ in 0..8 {
            if before {
                self.emit(inc, pc);
                self.emit(load, pc + 4);
                self.branch(cmp, pc + 8, exit);
            } else {
                self.emit(load, pc);
                self.branch(cmp, pc + 4, exit);
                self.emit(inc, pc + 8);
            }
            self.branch(back ^ (1 << 26), pc + 12, pc + 16);
        }
        self.emit(EDGE, pc);
        self.link(self.used - 1, start);
        Some(())
    }

    fn emit(&mut self, word: u32, pc: usize) {
        self.words[self.used] = word;
        self.original[self.used] = pc;
        self.used += 1;
    }

    // Materialize into the hidden register before the single commit to rd.
    // Every interruptible intermediate PC can therefore retry the source op.
    fn constant(&mut self, pc: usize, rd: u32, val: usize) {
        self.emit(0x1400_0000 | ((val as u32 >> 12) << 5) | TEMP, pc);
        self.emit(
            0x0380_0000 | ((val as u32 & 4095) << 10) | TEMP << 5 | TEMP,
            pc,
        );
        self.emit(
            0x1600_0000 | (((val >> 32) as u32 & 0xfffff) << 5) | TEMP,
            pc,
        );
        self.emit(
            0x0300_0000 | (((val >> 52) as u32) << 10) | TEMP << 5 | rd,
            pc,
        );
    }

    fn link(&mut self, slot: usize, to: usize) {
        let delta = (to as u32).wrapping_sub(slot as u32);
        self.words[slot] = 0x5000_0000 | ((delta & 0xffff) << 10) | ((delta >> 16) & 1023);
    }

    pub(crate) fn follow(
        &mut self,
        slot: usize,
        regs: &[usize; 32],
        fetch: impl FnMut(usize) -> Option<u32>,
    ) -> Option<usize> {
        if (slot >= self.used && slot < self.side) || self.words[slot] != EDGE {
            return None;
        }
        let pc = self.original[slot];
        let alternate = slot >= self.side
            && self.words[self.branches[slot]] >> 26 == 0x17
            && (self.words[self.branches[slot]] & 31) == TEMP;
        let to = self.compile(pc, regs, fetch, alternate)?;
        if slot >= self.side {
            let at = self.branches[slot];
            let w = self.words[at];
            let delta = (to as u32).wrapping_sub(at as u32);
            let upper = if w >> 26 < 0x16 {
                delta >> 16 & 31
            } else {
                w & 31
            };
            self.words[at] = (w & 0xfc00_03e0) | ((delta & 65535) << 10) | upper;
        } else {
            self.link(slot, to);
        }
        Some(to)
    }

    pub(crate) fn start(
        &mut self,
        pc: usize,
        regs: &[usize; 32],
        fetch: impl FnMut(usize) -> Option<u32>,
    ) -> Option<usize> {
        self.compile(pc, regs, fetch, false)
    }

    fn compile(
        &mut self,
        mut pc: usize,
        regs: &[usize; 32],
        mut fetch: impl FnMut(usize) -> Option<u32>,
        alternate: bool,
    ) -> Option<usize> {
        if !alternate
            && let Some(&(_, at)) = self.starts[..self.count]
                .iter()
                .find(|&&(addr, _)| addr == pc)
        {
            return Some(at);
        }
        if self.count == self.starts.len() || self.used + 16 >= self.side {
            return None;
        }
        let start = self.used;
        let entry = pc;
        if self.scan(pc, &mut fetch).is_some() {
            self.starts[self.count] = (entry, start);
            self.count += 1;
            return Some(start);
        }
        while self.used + 16 < self.side {
            let Some(w) = fetch(pc) else { break };
            if self.recorded == WORDS {
                break;
            }
            self.source[self.recorded] = (pc, w);
            self.recorded += 1;
            let rd = w & 31;
            let j = (w >> 5) & 31;
            let k = (w >> 10) & 31;
            let op = w >> 26;
            let next = pc + 4;
            match op {
                0x10 | 0x11 | 0x16..=0x1b => {
                    let short = op >= 0x16;
                    if j == TEMP || (short && rd == TEMP) {
                        break;
                    }
                    let delta = if short {
                        (w >> 10) as i16 as isize
                    } else {
                        ((((w << 16) | (w >> 10 & 65535)) << 11) as i32 >> 11) as isize
                    };
                    self.branch(w, pc, pc.wrapping_add_signed(delta * 4));
                }
                0x14 | 0x15 => {
                    let off = (((w << 16 | (w >> 10 & 65535)) << 6) as i32 >> 6) as isize;
                    if op == 0x15 {
                        self.constant(pc, 1, next);
                    }
                    self.emit(EDGE, pc.wrapping_add_signed(off * 4));
                    break;
                }
                0x13 => {
                    if j == TEMP || rd == TEMP {
                        break;
                    }
                    if self.used != start {
                        self.emit(EDGE, pc);
                        break;
                    }
                    let base = regs[j as usize];
                    let target = base.wrapping_add_signed((w >> 10) as i16 as isize * 4);
                    if target & 3 != 0 || target >= (1 << 39) {
                        break;
                    }
                    // Predict, but never copy an indirect branch. On a miss,
                    // fall back with both the link and source untouched.
                    self.constant(pc, TEMP, base);
                    self.branch(0x5c00_0000 | j << 5 | TEMP, pc, pc);
                    if rd != 0 {
                        self.constant(pc, rd, next);
                    }
                    self.emit(EDGE, target);
                    break;
                }
                _ if rd == TEMP => break,
                _ if (0xc..=0xf).contains(&(w >> 25)) => {
                    let shift = [2, 12, 12, 18][(w >> 25 & 3) as usize];
                    let off = ((w << 7) as i32 >> 12) as isize;
                    let value = pc.wrapping_add_signed(off << shift);
                    self.constant(pc, rd, if w >> 25 == 0xd { value & !4095 } else { value });
                }
                _ if matches!(w >> 25, 10 | 11) => self.emit(w, pc),
                _ if j == TEMP => break,
                _ if matches!(w >> 24, 0x24..=0x2b)
                    || (w >> 24 == 0x38 && w & (7 << 15) == 0 && (w >> 18 & 63) <= 10) =>
                {
                    // Hide the private high RX window even from explicit loads.
                    // I12/I14 displacements cannot bridge the gap to 2^45.
                    let base = if w >> 24 == 0x38 {
                        if k == TEMP {
                            break;
                        }
                        self.emit(0x0010_8000 | k << 10 | j << 5 | TEMP, pc);
                        TEMP
                    } else {
                        j
                    };
                    self.check_base(base, pc);
                    self.emit(w, pc);
                }
                _ if matches!(w >> 22, 8..=15)
                    || matches!(w >> 16, 0x40..=0x41 | 0x44..=0x45 | 0x48..=0x49)
                    || matches!(w >> 10, 4..=0x17)
                    || matches!(w >> 22, 2 | 3)
                    || w >> 21 == 3
                    || (matches!(w >> 17, 2 | 3 | 4 | 6 | 7 | 22) && k != TEMP)
                    || (matches!(w >> 15, 0x20..=0x3f) && k != TEMP) =>
                {
                    self.emit(w, pc)
                }
                _ => break,
            }
            pc = next;
        }
        if start == self.used {
            return None;
        }
        if self.words[self.used - 1] != EDGE {
            self.emit(STOP, pc);
        }
        self.starts[self.count] = (entry, start);
        self.count += 1;
        Some(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dest(w: u32, slot: usize) -> usize {
        let delta = match w >> 26 {
            0x10 | 0x11 => ((((w & 31) << 16) | (w >> 10 & 65535)) << 11) as i32 >> 11,
            0x14 => ((((w & 1023) << 16) | (w >> 10 & 65535)) << 6) as i32 >> 6,
            _ => (w >> 10) as i16 as i32,
        };
        slot.wrapping_add_signed(delta as isize)
    }

    #[test]
    fn branch_edges_only_link_checked_words() {
        let mut b = Block::EMPTY;
        let r = [0; 32];
        for test in [
            0x4000_0080u32,
            0x4400_0080,
            0x5800_0083,
            0x5c00_0083,
            0x6c00_0083,
        ] {
            b.clear();
            let program = |pc| match pc {
                0x1000 => Some(0x02c0_0484),
                0x1004 => Some(test | (0xffff << 10) | if test >> 26 < 0x16 { 31 } else { 0 }),
                _ => None,
            };
            let at = b.start(0x1000, &r, program).unwrap();
            assert_eq!(b.words[at + 2], STOP);
            let edge = dest(b.words[at + 1], at + 1);
            assert_eq!(b.original[edge], 0x1000);
            assert_eq!(b.follow(edge, &r, program), Some(at));
            assert_eq!(dest(b.words[at + 1], at + 1), at);
            assert_eq!(b.words[at + 1], program(0x1004).unwrap());
        }
    }

    #[test]
    fn no_unchecked_transfer_or_exposed_scratch() {
        let mut b = Block::EMPTY;
        let mut r = [0; 32];
        r[1] = 0x4000;
        for w in [
            0x002b0000, 0x002a0000, 0x06483800, 0x28c00015, 0x28c002a1, 0x0010d422, 0x4c0002a0,
            0x4c000035,
        ] {
            assert!(b.start(0x1000, &r, |_| Some(w)).is_none(), "{w:x}");
        }
        let at = b.start(0x1000, &r, |_| Some(0x4c000020)).unwrap();
        let miss = dest(b.words[at + 4], at + 4);
        assert_eq!(b.words[miss], EDGE);
        assert_eq!(b.original[miss], 0x1000);
        assert_eq!(b.words[at + 5], EDGE);
        assert_eq!(b.original[at + 5], 0x4000);
        assert_eq!(b.follow(at + 5, &r, |_| None), None);
        r[1] = 0x5000;
        let more = b.follow(miss, &r, |_| Some(0x4c000020)).unwrap();
        assert_eq!(dest(b.words[at + 4], at + 4), more);
        assert_eq!(b.original[more + 5], 0x5000);
        assert!(more > at);
        assert!(b.words[..b.used].iter().all(|w| w >> 26 != 0x13));
    }

    #[test]
    fn memory_and_page_limits() {
        let mut b = Block::EMPTY;
        let at = b
            .start(0xffc, &[0; 32], |pc| (pc == 0xffc).then_some(0x28c00024))
            .unwrap();
        let fail = dest(b.words[at + 1], at + 1);
        assert_eq!(b.words[fail], STOP);
        assert_eq!(b.original[fail], 0xffc);
        assert_eq!(b.words[at + 2], 0x28c00024);
        assert_eq!(b.words[at + 3], STOP);
        assert_eq!(b.original[at + 3], 0x1000);
        b.clear();
        b.start(0x1000, &[0; 32], |_| Some(0x40000080)).unwrap();
        assert!(b.used <= b.side);
        assert_eq!(b.words[b.used - 1], STOP);
    }

    #[test]
    fn changed_text_or_permissions_invalidate_the_window() {
        let mut b = Block::EMPTY;
        let code = |pc| (pc == 0x1000).then_some(0x02c0_0484);
        b.start(0x1000, &[0; 32], code).unwrap();
        assert!(b.valid(0x1000, code));
        assert!(!b.valid(0x1004, code));
        assert!(!b.valid(0x1000, |_| None));
        assert!(!b.valid(0x1000, |_| Some(0x02c0_0485)));
        b.clear();
        assert!(!b.valid(0x1000, code));
    }

    #[test]
    fn scan_exits_keep_the_original_pc_and_do_not_load_ahead() {
        for code in [
            [0x02c012f7, 0x240002ec, 0x40001180, 0x5ffff585],
            [0x240002ec, 0x58001185, 0x02c012f7, 0x47fff59f],
        ] {
            let mut b = Block::EMPTY;
            let read = |pc: usize| code.get((pc - 0x1000) / 4).copied();
            b.start(0x1000, &[0; 32], read).unwrap();
            assert_eq!(b.recorded, 4);
            for i in 0..8 {
                let at = 2 + i * 4;
                assert_eq!(b.original[at..at + 4], [0x1000, 0x1004, 0x1008, 0x100c]);
                let taken = at + if code[0] >> 22 == 11 { 2 } else { 1 };
                assert_eq!(
                    b.original[dest(b.words[taken], taken)],
                    b.original[taken] + 16
                );
                assert_eq!(b.original[dest(b.words[at + 3], at + 3)], 0x1010);
            }
            assert_eq!(dest(b.words[b.used - 1], b.used - 1), 0);
            b.clear();
            assert!(
                b.scan(0x1000, &mut |pc| if pc == 0x100c { None } else { read(pc) })
                    .is_none()
            );
            assert_eq!(b.used, 0);
        }
    }

    #[test]
    fn page_isolation_and_cache_capacity() {
        let mut b = Block::EMPTY;
        assert_eq!(b.words.len() * 4, 4 * 4096);
        assert_eq!(core::mem::offset_of!(Block, words), 0);
        assert_eq!(core::mem::align_of::<Block>(), 4096);
        let r = [0; 32];
        b.start(0x1000, &r, |_| Some(0x28c00024)).unwrap();
        assert!(b.used <= b.side);
        assert_eq!(b.words[b.used - 1], STOP);
        assert!(b.start(0x4000, &r, |_| Some(0x28c00024)).is_none());
    }
}
