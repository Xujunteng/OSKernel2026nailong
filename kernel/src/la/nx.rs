//! Optional single-hart workaround for PNX recursion on stock QEMU 9.2.1.
//! Handle scalar loads, stores and aligned AMOs. Never execute user code at
//! PLV0 or make user data executable, even transiently.
use super::{AddressSpace, Context, PAGE_SIZE};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

#[path = "nx_step.rs"]
mod nx_step;

struct Access {
    address: usize,
    width: usize,
    store: bool,
    signed: bool,
    float: bool,
}

fn decode(insn: u32, regs: &[usize; 32]) -> Option<Access> {
    let base = regs[((insn >> 5) & 31) as usize];
    // Normalize indexed and pointer-relative forms to their I12 equivalents.
    let (op, offset) = match insn >> 24 {
        0x28..=0x2b => (insn >> 22, ((insn as i32) << 10 >> 20) as usize),
        op @ 0x24..=0x27 => (
            0xa2 + ((op >> 1) & 1) + 4 * (op & 1),
            ((insn as i32) << 8 >> 16) as usize & !3,
        ),
        0x38 if insn & (7 << 15) == 0 => {
            let index = (insn >> 18) & 63;
            let op = match index {
                0..=10 => 0xa0 + index,
                12..=15 => [0xac, 0xae, 0xad, 0xaf][(index - 12) as usize],
                _ => return None,
            };
            (op, regs[((insn >> 10) & 31) as usize])
        }
        _ => return None,
    };
    let (width, store, signed, float) = match op {
        0xa0..=0xaa => (1 << (op & 3), op & 4 != 0, op < 0xa4, false),
        0xac..=0xaf => (4 << ((op >> 1) & 1), op & 1 != 0, false, true),
        _ => return None,
    };
    Some(Access {
        address: base.wrapping_add(offset),
        width,
        store,
        signed,
        float,
    })
}

// The *_DB encodings have the same operations with an additional fence.
// Use sequential consistency for both forms on this single-hart platform.
macro_rules! atomic_op {
    ($cell:expr, $op:expr, $value:expr, $signed:ty) => {{
        let cell = $cell;
        let val = $value;
        match $op {
            0 => cell.swap(val, SeqCst),
            1 => cell.fetch_add(val, SeqCst),
            2 => cell.fetch_and(val, SeqCst),
            3 => cell.fetch_or(val, SeqCst),
            4 => cell.fetch_xor(val, SeqCst),
            5 | 6 => cell
                .try_update(SeqCst, SeqCst, |old| {
                    let (a, b) = (old as $signed, val as $signed);
                    Some(if $op == 5 { a.max(b) } else { a.min(b) } as _)
                })
                .unwrap_or_else(|v| v),
            7 => cell.fetch_max(val, SeqCst),
            8 => cell.fetch_min(val, SeqCst),
            _ => unreachable!(),
        }
    }};
}

#[inline]
fn timer_pending() -> bool {
    let estat: usize;
    // SAFETY: read the current hart's interrupt status, no ACK.
    unsafe { core::arch::asm!("csrrd {}, 0x5", out(reg) estat, options(nostack)) };
    estat & crate::la::timer::IRQ != 0
}

/// # Safety
/// Same single-hart ownership and backing lifetime as resume_for. Called
/// only on PLV3 PIL/PIS with BADI read before resuming any user context.
pub(super) unsafe fn handle(
    space: &AddressSpace<'_>,
    ctx: &mut Context,
    insn: u32,
    work: &mut usize,
) -> bool {
    let store = (ctx.estat >> 16) & 63 == 2;
    let Some(mapped) = space.data_byte(ctx.badv, store, true) else {
        return false;
    };
    let fault = |ctx: &mut Context, code: usize| {
        ctx.estat = (ctx.estat & !(63 << 16)) | (code << 16);
        false
    };
    let ptr = match mapped {
        Ok(address) => address.as_ptr(),
        Err(code) => return fault(ctx, code),
    };
    let rd = (insn & 31) as usize;
    if matches!(insn >> 24, 0x20 | 0x22) && !store {
        // SAFETY: same pinned mapping, verified PLV3 read above.
        return match unsafe { linked(space, ctx, insn, ptr) } {
            Ok(()) => true,
            Err(code) => fault(ctx, code),
        };
    }
    if let Some(op) = (insn >> 15).checked_sub(0x70c0).filter(|&op| op < 36) {
        // AMOs can first fault on either half of the read-modify-write.
        let width = if op & 1 == 0 { 4 } else { 8 };
        if ctx.regs[((insn >> 5) & 31) as usize] != ctx.badv || ctx.badv & (width - 1) != 0 {
            return fault(ctx, 9);
        }
        match space.data_byte(ctx.badv, !store, true) {
            Some(Ok(_)) => (),
            Some(Err(code)) => return fault(ctx, code),
            None => return false,
        }
        let op = (op % 18) / 2;
        let value = ctx.regs[((insn >> 10) & 31) as usize];
        // SAFETY: both permissions and natural alignment checked. User RAM
        // stays pinned and has no concurrent non-atomic access.
        let old = unsafe {
            if width == 4 {
                atomic_op!(AtomicU32::from_ptr(ptr.cast()), op, value as u32, i32) as i32 as usize
            } else {
                atomic_op!(AtomicU64::from_ptr(ptr.cast()), op, value as u64, i64) as usize
            }
        };
        if rd != 0 {
            ctx.regs[rd] = old;
        }
    } else {
        let Some(access) = decode(insn, &ctx.regs) else {
            return fault(ctx, 13); // Never retry an unhandled instruction indefinitely.
        };
        if access.store != store || access.address != ctx.badv {
            return fault(ctx, 9);
        }
        if let Err((address, code)) = unsafe { scalar(space, ctx, rd, ptr, access) } {
            ctx.badv = address;
            return fault(ctx, code);
        }
        // Bound work even for a backward branch. Revalidate every code
        // page transition and hand off unsupported operations to PLV3.
        let mut origin = ctx.pc;
        ctx.pc += 4;
        let Some(mut code) = space.instruction_page(origin) else {
            return true;
        };
        // Only valid while this hart owns the unchanged address space.
        // Keep read and write translations separate (NR / dirty / COW).
        // Hash on the base register to separate interleaved accesses
        // to stack and heap. Hits still require the full virtual page.
        let mut pages = [[None; 4]; 2];
        let mut text_pages = [None; 8];
        let mut scan = nx_step::Scan::default();
        const BUDGET: usize = 4096;
        let mut i = 1;
        while i < BUDGET {
            if i % 16 == 0 && timer_pending() {
                break;
            }
            if (ctx.pc ^ origin) >= PAGE_SIZE {
                let vpn = ctx.pc / PAGE_SIZE;
                let slot = &mut text_pages[vpn % 8];
                let Some(page) = slot
                    .filter(|(p, _)| *p == vpn)
                    .map(|(_, p)| p)
                    .or_else(|| space.instruction_page(ctx.pc))
                else {
                    break;
                };
                *slot = Some((vpn, page));
                code = page;
                origin = ctx.pc;
            }
            // SAFETY: origin is aligned, and step preserves alignment. Read
            // each instruction anew even when user text has a writable alias.
            let insn = unsafe { code.as_ptr().add(ctx.pc % PAGE_SIZE).cast::<u32>().read() };
            if !(0x24..=0x38).contains(&(insn >> 24)) {
                let Some(pc) = nx_step::step(insn, &mut ctx.regs, ctx.pc) else {
                    break;
                };
                ctx.pc = pc;
                i += 1;
                continue;
            }
            let Some(next) = decode(insn, &ctx.regs) else {
                break;
            };
            let offset = next.address % PAGE_SIZE;
            if offset + next.width > PAGE_SIZE {
                break;
            }
            let page = next.address - offset;
            let cached = &mut pages[next.store as usize][(insn as usize >> 5) & 3];
            let ptr = match *cached {
                Some((va, base)) if page == va => base,
                _ => {
                    // PLT/constant loads may read an executable page with
                    // PLV3 read access. Only emulate stores to dirty NX RAM.
                    let Some(Ok(base)) = space.data_byte(page, next.store, next.store) else {
                        break;
                    };
                    *cached = Some((page, base));
                    base
                }
            };
            if insn & !0x3ff == 0x2400_0000 && offset.is_multiple_of(4) {
                // SAFETY: both pages are pinned and read-only during this
                // operation. Never inspect words past either page boundary.
                let (text, data) = unsafe {
                    (
                        core::slice::from_raw_parts(code.as_ptr().cast::<u32>(), PAGE_SIZE / 4),
                        core::slice::from_raw_parts(
                            ptr.as_ptr().add(offset).cast::<u32>(),
                            (PAGE_SIZE - offset) / 4,
                        ),
                    )
                };
                let steps = scan.run(
                    text,
                    ctx.pc % PAGE_SIZE / 4,
                    &mut ctx.regs,
                    data,
                    BUDGET - i,
                    timer_pending,
                );
                if steps > 0 {
                    i += steps;
                    if timer_pending() {
                        break;
                    }
                    continue;
                }
            }
            if next.store {
                scan.invalidate(ptr.as_ptr() as usize + offset, next.width);
            }
            if next.store && insn >> 15 == 0x7020 && ptr != code {
                // SAFETY: distinct pinned physical pages, user execution is
                // stopped. Only inspect words in the checked executable page.
                // The checked dirty NX page is exclusively owned for the run.
                let (words, data) = unsafe {
                    let start = ctx.pc % PAGE_SIZE;
                    (
                        core::slice::from_raw_parts(
                            code.as_ptr().add(start).cast::<u32>(),
                            ((PAGE_SIZE - start) / 4).min(6),
                        ),
                        core::slice::from_raw_parts_mut(ptr.as_ptr(), PAGE_SIZE),
                    )
                };
                if let Some(delta) =
                    nx_step::byte_loop(words, &mut ctx.regs, page, data, BUDGET - i, timer_pending)
                {
                    i = BUDGET;
                    ctx.pc += delta;
                    break;
                }
            }
            // SAFETY: the checked user mapping covers the entire operation.
            let addr = unsafe { ptr.as_ptr().add(offset) };
            if unsafe { scalar(space, ctx, (insn & 31) as usize, addr, next) }.is_err() {
                break;
            }
            ctx.pc += 4;
            i += 1;
        }
        *work += i;
        return true;
    }
    ctx.pc += 4;
    true
}

/// # Safety
/// `ptr` must point at the translated first byte of this access in `space`, with
/// the requested permission. Keep that page pinned while checking a possible
/// second page. The decoder must restrict the transfer to at most eight bytes.
#[inline]
unsafe fn scalar(
    space: &AddressSpace<'_>,
    ctx: &mut Context,
    rd: usize,
    ptr: *mut u8,
    access: Access,
) -> Result<(), (usize, usize)> {
    let address = access.address;
    let value = if access.float {
        ctx.fp[rd][0]
    } else {
        ctx.regs[rd] as u64
    };
    // SAFETY: caller checked the first byte. Unaligned operations are
    // confined to its backing page or split into two validated ranges.
    let value = unsafe {
        let remaining = PAGE_SIZE - address % PAGE_SIZE;
        if remaining < access.width {
            let next = address + remaining;
            let second = space
                .data_byte(next, access.store, false)
                .ok_or((next, if access.store { 2 } else { 1 }))?
                .map_err(|code| (next, code))?
                .as_ptr();
            let mut bytes = value.to_le_bytes();
            let tail = access.width - remaining;
            if access.store {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, remaining);
                core::ptr::copy_nonoverlapping(bytes.as_ptr().add(remaining), second, tail);
                return Ok(());
            }
            bytes.fill(0);
            core::ptr::copy_nonoverlapping(ptr, bytes.as_mut_ptr(), remaining);
            core::ptr::copy_nonoverlapping(second, bytes.as_mut_ptr().add(remaining), tail);
            u64::from_le_bytes(bytes)
        } else if access.store {
            match access.width {
                1 => ptr.write(value as u8),
                2 => ptr.cast::<u16>().write_unaligned(value as u16),
                4 => ptr.cast::<u32>().write_unaligned(value as u32),
                _ => ptr.cast::<u64>().write_unaligned(value),
            }
            return Ok(());
        } else {
            match access.width {
                1 => ptr.read() as u64,
                2 => ptr.cast::<u16>().read_unaligned() as u64,
                4 => ptr.cast::<u32>().read_unaligned() as u64,
                _ => ptr.cast::<u64>().read_unaligned(),
            }
        }
    };
    if access.float {
        ctx.fp[rd][0] = if access.width == 4 {
            value | 0xffff_ffff_0000_0000
        } else {
            value
        };
    } else if rd != 0 {
        let shift = if access.signed {
            64 - access.width * 8
        } else {
            0
        };
        ctx.regs[rd] = ((value << shift) as i64 >> shift) as usize;
    }
    Ok(())
}

fn pointer_address(insn: u32, regs: &[usize; 32]) -> usize {
    let offset = ((insn as i32) << 8 >> 16) as usize & !3;
    regs[((insn >> 5) & 31) as usize].wrapping_add(offset)
}

// ERTN clears a hardware reservation. Execute short LL/SC sequences as a
// single transaction on the boot hart, never across a preemption point.
// A conditional branch can skip SC or lead to it. Save the first resolved
// branch as a fallback. Only commit instructions past it on a matching SC.
// Never speculate a memory effect or carry a reservation back to PLV3.
/// # Safety
/// Run with the faulting task stopped and its mappings stable. `ptr` must be the
/// readable translation of `ctx.badv` for the decoded LL width, with physical
/// alignment matching the virtual offset. Do not interleave non-atomic accesses.
unsafe fn linked(
    space: &AddressSpace<'_>,
    ctx: &mut Context,
    ll: u32,
    ptr: *mut u8,
) -> Result<(), usize> {
    let mut regs = ctx.regs;
    let word = ll >> 24 == 0x20;
    if pointer_address(ll, &regs) != ctx.badv || ctx.badv & (if word { 3 } else { 7 }) != 0 {
        return Err(9);
    }
    // SAFETY: caller checked read permission, address and alignment above.
    let old = unsafe {
        if word {
            AtomicU32::from_ptr(ptr.cast()).load(SeqCst) as i32 as usize
        } else {
            AtomicU64::from_ptr(ptr.cast()).load(SeqCst) as usize
        }
    };
    regs[(ll & 31) as usize] = old;
    let mut fallback = None;
    let mut next = ctx.pc + 4;
    for _ in 0..8 {
        regs[0] = 0;
        let pc = next;
        let Some(op) = space.instruction(pc) else {
            break;
        };
        next = pc + 4;
        let rd = (op & 31) as usize;
        let j = regs[((op >> 5) & 31) as usize];
        let k = regs[((op >> 10) & 31) as usize];
        if op >> 24 == (ll >> 24) + 1 && pointer_address(op, &regs) == ctx.badv {
            space.data_byte(ctx.badv, true, true).ok_or(13usize)??;
            // SAFETY: identical aligned location, write permission also
            // checked. CAS determines the actual SC success bit.
            let success = unsafe {
                if word {
                    AtomicU32::from_ptr(ptr.cast())
                        .compare_exchange(old as u32, regs[rd] as u32, SeqCst, SeqCst)
                        .is_ok()
                } else {
                    AtomicU64::from_ptr(ptr.cast())
                        .compare_exchange(old as u64, regs[rd] as u64, SeqCst, SeqCst)
                        .is_ok()
                }
            };
            regs[rd] = usize::from(success);
            regs[0] = 0;
            ctx.regs = regs;
            ctx.pc = pc + 4;
            return Ok(());
        }
        let branch = op >> 26;
        let condition = match branch {
            0x10 | 0x11 => {
                // BEQZ/BNEZ: split signed 21-bit displacement
                let imm = ((op & 31) << 16) | ((op >> 10) & 0xffff);
                Some((j == 0, ((imm as i32) << 11 >> 9) as isize))
            }
            0x16 | 0x17 => Some((j == regs[rd], (op >> 10) as i16 as isize * 4)),
            _ => None,
        };
        if let Some((equal, offset)) = condition {
            let taken = equal == (branch & 1 == 0);
            if taken {
                next = pc.wrapping_add_signed(offset);
            }
            // Either arm may leave the reservation without a store. If no
            // matching SC is found, resume PLV3 at the first resolved edge
            // and discard all speculative register changes after that edge.
            if fallback.is_none() {
                fallback = Some((next, regs));
            }
            // Bound work by executed instructions, not by bytes skipped
            // over a slow path. Each target is checked by instruction().
            if taken && offset <= 0 {
                break;
            }
            continue;
        }
        let imm = ((op as i32) << 10 >> 20) as usize;
        regs[rd] = match op >> 15 {
            0x81 => ((j as u32) << ((op >> 10) & 31)) as i32 as usize, // SLLI.W
            _ if op >> 22 == 0xa => j.wrapping_add(imm) as i32 as usize,
            _ if op >> 22 == 0xb => j.wrapping_add(imm),
            _ if op >> 22 == 0xe => j | (imm & 4095),
            0x20 => j.wrapping_add(k) as i32 as usize,
            0x21 => j.wrapping_add(k),
            0x22 => j.wrapping_sub(k) as i32 as usize,
            0x23 => j.wrapping_sub(k),
            0x29 => j & k,
            0x2a => j | k,
            0x2b => j ^ k,
            _ => break,
        };
    }
    if let Some((target, saved)) = fallback {
        ctx.regs = saved;
        ctx.pc = target;
        return Ok(());
    }
    Err(13)
}
