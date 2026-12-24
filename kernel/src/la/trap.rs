//! Synchronous PLV3 entry and exception return on the boot hart.
use super::mm::{AddressSpace, PAGE_SIZE, USER_VA_BITS};
use core::arch::{asm, global_asm};
use core::mem::offset_of;

#[cfg(feature = "la-nx-guard")]
#[path = "nx.rs"]
mod nx;

global_asm!(include_str!("trap.S"),
    fp = const offset_of!(Context, fp),
    fcc = const offset_of!(Context, fcc),
    fcsr = const offset_of!(Context, fcsr),
    pc = const offset_of!(Context, pc),
    badv = const offset_of!(Context, badv),
    estat = const offset_of!(Context, estat),
    plv = const offset_of!(Context, plv),
    account_cpu = const cfg!(feature = "la-suite") as u8,
    user_enter = const offset_of!(Context, user_enter),
    user_leave = const offset_of!(Context, user_leave),
    seek_fd = const offset_of!(Context, seek_fd),
    seek_off_ptr = const offset_of!(Context, seek_off_ptr),
    seek_rem = const offset_of!(Context, seek_rem),
    user_va_bits = const USER_VA_BITS,
    nx_probe = const cfg!(feature = "la-nx-hit-probe") as u8,
    nx_refill = const cfg!(all(feature = "la-nx-refill", not(feature = "la-nx-guard"))) as u8,
    nx_guard = const cfg!(feature = "la-nx-guard") as u8,
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    pub regs: [usize; 32],
    // LSX aliases the scalar FPRs. A handler or a prebuilt library can
    // overwrite either half even when kernel codegen disables LSX.
    pub(crate) fp: [[u64; 2]; 32],
    pub(crate) fcc: [u8; 8],
    pub(crate) fcsr: u32,
    pub pc: usize,
    badv: usize,
    estat: usize,
    plv: usize,
    user_enter: u64,
    user_leave: u64,
    pub(crate) seek_fd: usize,
    pub(crate) seek_off_ptr: usize,
    pub(crate) seek_rem: usize,
}

impl Context {
    pub const fn new(entry: usize, stack: usize) -> Self {
        let mut regs = [0; 32];
        regs[3] = stack;
        Self {
            regs,
            fp: [[0; 2]; 32],
            fcc: [0; 8],
            fcsr: 0,
            pc: entry,
            badv: 0,
            estat: 0,
            plv: 0,
            user_enter: 0,
            user_leave: 0,
            seek_fd: usize::MAX,
            seek_off_ptr: 0,
            seek_rem: 0,
        }
    }

    /// Counter sampled by the trap entry before saving the user registers.
    #[cfg(feature = "la-suite")]
    pub(crate) fn trap_ticks(&self) -> u64 {
        self.user_leave
    }

    #[cfg(feature = "la-suite")]
    pub fn last_user_ticks(&self) -> u64 {
        self.user_leave.wrapping_sub(self.user_enter)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Trap {
    pub plv: usize,
    pub code: usize,
    pub badv: usize,
    pub pending: usize,
}

impl Trap {
    pub fn is_timer(&self) -> bool {
        self.code == 0 && self.pending & super::timer::IRQ != 0
    }
}

unsafe extern "C" {
    fn __la_enter(context: *mut Context, prmd: usize);
}

/// Invalidate a single non-global pair installed in the current ASID.
/// # Safety
/// Only the boot hart may call this, with PLV3 paused, the original
/// PGDL active and exactly one changed non-global data leaf.
#[cfg(feature = "la-suite")]
unsafe fn invalidate_pair(va: usize) {
    let asid: usize;
    // SAFETY: page-table writes precede the invalidation. Use the full
    // fallback for an unfamiliar ASID width, as on a normal root change.
    unsafe {
        asm!("csrrd {}, 0x18", out(reg) asid, options(nostack));
        if (asid >> 16) & 0xff == 10 {
            asm!("dbar 0", "invtlb 0x5, {tag}, {va}", "ibar 0",
                tag = in(reg) asid & 0x3ff, va = in(reg) va, options(nostack));
        } else {
            asm!(
                "dbar 0",
                "invtlb 0, $zero, $zero",
                "ibar 0",
                options(nostack)
            );
        }
    }
}

/// Enter PLV3 and return to the kernel caller on the next synchronous trap.
///
/// # Safety
/// Paging must be initialized and the context and address space must belong to
/// the caller, on the boot hart, with no concurrent use of the user mappings.
/// Entry and SP must satisfy the loaded program's ABI. With a timer quantum,
/// PLV3 IRQ entry is enabled and a pending timer interrupt returns to the caller.
/// The saved PC in that case is the interrupted instruction.
#[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
pub unsafe fn resume(space: &AddressSpace<'_>, context: &mut Context) -> Trap {
    unsafe { resume_for(space, context, None) }
}

/// Enter PLV3 with an optional boot-hart timer quantum in ticks.
///
/// # Safety
/// Caller must own the context, live user mappings and boot-hart timer, with
/// kernel interrupts disabled and entry and SP satisfying the user's ABI.
#[cfg(not(feature = "la-suite"))]
pub unsafe fn resume_for(
    space: &AddressSpace<'_>,
    context: &mut Context,
    ticks: Option<usize>,
) -> Trap {
    if let Some(interval) = ticks {
        super::timer::arm(interval);
    }
    // SAFETY: the same entry contract applies. Return on the first syscall.
    let event = unsafe { enter(space, context, ticks.is_some(), |_, _, _| None) };
    if ticks.is_some() {
        super::timer::stop();
    }
    event
}

/// # Safety
/// As for resume_for. An inline handler must not block, switch tasks, edit
/// translations or alter interrupt state. None leaves the call untouched.
/// Only the data fault handler can replace one non-global data leaf. It
/// must not change any mapping on failure. The inline handler must drop
/// cached translations before using any of them when its flag is true.
// Keep this hot PLV3 return loop in its own frame. Inlining it into the
// much larger dispatcher slowed ordinary reads and writes in the batch.
#[cfg(feature = "la-suite")]
#[inline(never)]
pub(crate) unsafe fn resume_until(
    space: &mut AddressSpace<'_>,
    context: &mut Context,
    timer: &mut super::timer::DispatchTimer,
    deadline: u64,
    fault: impl FnMut(&mut AddressSpace<'_>, usize, bool) -> bool,
    inline: impl FnMut(&AddressSpace<'_>, &mut Context, bool) -> Option<usize>,
) -> Trap {
    timer.arm_until(deadline);
    // SAFETY: the suite owns the timer and mappings through the whole batch.
    let event = unsafe { enter(space, context, true, fault, inline) };
    // A synchronous exception may also report a pending timer interrupt.
    if event.pending & super::timer::IRQ != 0 {
        timer.cancel();
    }
    event
}

/// # Safety
/// As for resume_until. The caller arms and acknowledges the timer.
unsafe fn enter(
    #[cfg(feature = "la-suite")] space: &mut AddressSpace<'_>,
    #[cfg(not(feature = "la-suite"))] space: &AddressSpace<'_>,
    context: &mut Context,
    timed: bool,
    #[cfg(feature = "la-suite")] mut fault: impl FnMut(&mut AddressSpace<'_>, usize, bool) -> bool,
    mut inline: impl FnMut(&AddressSpace<'_>, &mut Context, bool) -> Option<usize>,
) -> Trap {
    debug_assert!(space.root().is_multiple_of(PAGE_SIZE));
    // The boot hart is the only ASID owner. PLV0 uses direct windows
    // with PGDL detached. Reuse translations only for an unchanged
    // address space. A rebuilt table at the same address starts dirty.
    #[cfg(feature = "la-suite")]
    static mut TAGS: super::mm::Asids = super::mm::Asids::NEW;
    unsafe {
        #[cfg(feature = "la-suite")]
        {
            // Only the boot CPU issues ASIDs, with interrupts masked.
            let csr: usize;
            asm!("csrrd {csr}, 0x18",csr=out(reg) csr, options(nostack));
            let tags = &mut *core::ptr::addr_of_mut!(TAGS);
            let (tag, flush) = tags.enter(space, context.pc, (csr >> 16) & 0xff);
            if flush {
                asm!("dbar 0", "invtlb 0, $zero, $zero", options(nostack));
            }
            if let Some(tag) = tag {
                asm!("dbar 0", "csrwr {tag}, 0x18", tag=inout(reg) tag=>_,options(nostack));
            }
        }
        asm!("csrwr {root}, 0x19", "dbar 0", "ibar 0",
            root = inout(reg) space.root() => _, options(nostack));
        #[cfg(feature = "la-nx-guard")]
        asm!("csrwr $zero, 0x33", options(nostack));
        let prmd = if timed { 7 } else { 3 };
        // Preserve the original quantum across short, nonblocking calls.
        // Bound the batch even with no pending interrupt. Charge only the
        // PLV3 intervals as user CPU time and retain the last trap verbatim.
        // The prebuilt core/alloc (including memset) can use LSX even
        // with -lsx on this crate. Preserve both halves before any Rust
        // handler runs, including a fault retry in a vectorized loop.
        if timed && !cfg!(feature = "la-nx-guard") {
            context.seek_fd = usize::MAX;
            context.seek_off_ptr = 0;
            context.seek_rem = 4096;
            __la_enter(context, prmd);
            let mut elapsed = 0u64;
            let mut changed = false;
            #[cfg(feature = "la-suite")]
            let mut faults = 0;
            // 内层循环限制一次进入可以连续处理的异常数，缺页另有更小的预算。
            // 计时中断与非用户态异常优先退出，交给外层统一分派。
            for _ in 0..4096 {
                if context.plv != 3 || context.estat & super::timer::IRQ != 0 {
                    break;
                }
                let code = (context.estat >> 16) & 63;
                match code {
                    #[cfg(feature = "la-suite")]
                    1 | 2 | 4 if faults < 32 && fault(space, context.badv, code != 1) => {
                        // No syscall result, PC advance or register edits on a fault.
                        // PLV3 can retry only after the old hardware pair is gone.
                        // 补页后先让旧的成对 TLB 项失效。保留异常现场，下一次进入用户态重试原指令。
                        invalidate_pair(context.badv);
                        changed = true;
                        faults += 1;
                    }
                    11 => {
                        // Signal delivery saves the continuation. Sigreturn may
                        // replace it. Only a miss replays the original syscall.
                        let pc = context.pc;
                        context.pc += 4;
                        let Some(value) = inline(space, context, core::mem::take(&mut changed))
                        else {
                            context.pc = pc;
                            break;
                        };
                        context.regs[4] = value;
                    }
                    _ => break,
                }
                elapsed = elapsed.wrapping_add(context.user_leave.wrapping_sub(context.user_enter));
                __la_enter(context, prmd);
            }
            context.seek_fd = usize::MAX;
            context.seek_off_ptr = 0;
            context.seek_rem = 0;
            context.user_enter = context.user_enter.wrapping_sub(elapsed);
        } else {
            __la_enter(context, prmd);
        }
        #[cfg(feature = "la-nx-guard")]
        {
            // Keep the timer running across internal data faults. Sum only
            // the PLV3 intervals for the scheduler's user CPU accounting.
            let mut elapsed = 0u64;
            let mut work = 0;
            let mut fresh = true;

            // A translated load/store may just have brought in a lazy page.
            // Try that PC once per dispatch, even if the access spans pages.
            // This is only a hint. Revalidate the whole block below.
            let mut retry = RETRY.swap(usize::MAX, core::sync::atomic::Ordering::Relaxed);
            while context.plv == 3 && matches!((context.estat >> 16) & 63, 1 | 2) {
                let resume = timed && context.pc == retry;
                retry = usize::MAX;
                if !resume {
                    let instruction: usize;
                    asm!("csrrd {}, 0x8", out(reg) instruction, options(nostack));
                    if !nx::handle(space, context, instruction as u32, &mut work) {
                        break;
                    }
                }
                elapsed = elapsed.wrapping_add(context.user_leave.wrapping_sub(context.user_enter));
                // Building a window costs more than interpreting short
                // bursts between syscalls. Wait for four batches' worth
                // of work in one dispatch, including repeated short loops.
                const HOT_WORK: usize = 4 * 4096;
                if timed && (resume || work >= HOT_WORK) {
                    work = 0;
                    if native(space, context, prmd, &mut elapsed, &mut fresh) {
                        break;
                    }
                }
                __la_enter(context, prmd);
            }
            context.user_enter = context.user_enter.wrapping_sub(elapsed);
        }
        asm!("csrwr $zero, 0x19", options(nostack));
        // Like file calls, nanosleep and clock_nanosleep normally resume
        // at pc + 4. IDLE by itself does not invalidate user translations.
        // Re-entry still checks root, mapping changes and continuation PC.
        // In particular restore a cold TLB on signal setup and return:
        // QEMU 9.2.1 can recurse on a hot fetch from an NX data page.
        if cfg!(feature = "la-suite")
            && !cfg!(feature = "la-nx-guard")
            && context.plv == 3
            && (context.estat >> 16) & 63 == 11
            && match context.regs[11] {
                // Straight-line, same-page continuations only. Signal
                // delivery changes the PC and requires a fresh tag.
                22 | 72 | 73 | 99 | 113 | 134 | 135 | 172 | 178 | 199 | 220 | 260 | 441 => {
                    context.pc % PAGE_SIZE < PAGE_SIZE - 4
                }
                35..=38 | 45..=49 | 56..=71 | 78..=83 | 101 | 115 | 285 | 291 => true,
                _ => false,
            }
        {
            #[cfg(feature = "la-suite")]
            space.allow_continuation(context.pc.wrapping_add(4));
        } else {
            #[cfg(not(feature = "la-suite"))]
            asm!("invtlb 0, $zero, $zero", options(nostack));
        }
    }
    Trap {
        plv: context.plv,
        code: (context.estat >> 16) & 0x3f,
        badv: context.badv,
        pending: context.estat & 0x1fff,
    }
}

#[cfg(feature = "la-nx-guard")]
#[path = "nx_block.rs"]
mod nx_block;

#[cfg(feature = "la-nx-guard")]
static RETRY: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(usize::MAX);
#[cfg(feature = "la-nx-guard")]
/// Run hot code only at PLV3 with the caller's timer still armed.
/// Returns true on interrupt. Otherwise restart at the exact user PC.
/// # Safety
/// Same single-hart and mapping lifetime as resume_for.
unsafe fn native(
    space: &AddressSpace<'_>,
    ctx: &mut Context,
    prmd: usize,
    elapsed: &mut u64,
    fresh: &mut bool,
) -> bool {
    const BASE: usize = 1 << 45;
    // SAFETY: one boot hart, no interrupts at PLV0. This buffer is never
    // writable at PLV3, and only its four-page code array is mapped while running.
    static mut BLOCK: nx_block::Block = nx_block::Block::EMPTY;
    let block = unsafe { &mut *core::ptr::addr_of_mut!(BLOCK) };

    let mut pages = [None; 32];
    let mut fetch = |pc: usize| {
        if pc & 3 != 0 {
            return None;
        }
        let va = pc & !(PAGE_SIZE - 1);
        let slot = &mut pages[(va / PAGE_SIZE) % 32];
        let ptr = match *slot {
            Some((tag, p)) if tag == va => p,
            _ => {
                let p = space.immutable_text(pc)?;
                *slot = Some((va, p));
                p
            }
        };
        // SAFETY: aligned, validated, immutable user code.
        Some(unsafe { ptr.as_ptr().add(pc - va).cast::<u32>().read() })
    };
    // Ordinary code can modify mixed-permission text between windows.
    // Always recheck bytes and permissions. Within a dispatch a new
    // basic block can join the current graph even on an entry miss.
    let reusable = if *fresh {
        block.valid(ctx.pc, &mut fetch)
    } else {
        block.unchanged(&mut fetch)
    };
    if !reusable {
        block.clear();
    }
    *fresh = false;
    let Some(mut at) = block.start(ctx.pc, &ctx.regs, &mut fetch) else {
        *fresh = true;
        return false;
    };
    let temp = ctx.regs[21];
    let leaf = block.words.as_ptr() as usize | super::mm::PTE_VALID_USER as usize;
    // SAFETY: invalidate both ways on entry and exit. SAVE3 is only
    // active while the checked block is the sole PLV3 control-flow graph.
    unsafe {
        asm!("csrwr {leaf}, 0x33","invtlb 0, $zero, $zero",leaf=inout(reg) leaf=>_,options(nostack));
        #[cfg(feature = "la-nx-hit-probe")]
        WINDOW_USED.store(true, core::sync::atomic::Ordering::Relaxed);
        loop {
            ctx.pc = BASE + at * 4;
            asm!("dbar 0", "ibar 0", options(nostack));
            __la_enter(ctx, prmd);
            // The final interrupt already contributes its own user interval.
            if (ctx.estat >> 16) & 63 != 0 {
                *elapsed = elapsed.wrapping_add(ctx.user_leave.wrapping_sub(ctx.user_enter));
            }
            let slot = (ctx.pc - BASE) / 4;
            ctx.pc = block.original[slot];
            if (ctx.estat >> 16) & 63 != 12 {
                break;
            }
            let Some(next) = block.follow(slot, &ctx.regs, &mut fetch) else {
                break;
            };
            at = next;
        }
        asm!(
            "csrwr $zero, 0x33",
            "invtlb 0, $zero, $zero",
            "ibar 0",
            options(nostack)
        );
    }
    if matches!(ctx.estat >> 16 & 63, 1 | 2) {
        RETRY.store(ctx.pc, core::sync::atomic::Ordering::Relaxed);
    }
    ctx.regs[21] = temp;
    // All other exits retry at the exact original PC under normal guard.
    (ctx.estat >> 16) & 63 == 0
}

#[cfg(all(feature = "la-nx-hit-probe", feature = "la-nx-guard"))]
pub(super) static WINDOW_USED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
