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
    user_va_bits = const USER_VA_BITS,
    nx_probe = const cfg!(feature = "la-nx-hit-probe") as u8,
    nx_refill = const cfg!(all(feature = "la-nx-refill", not(feature = "la-nx-guard"))) as u8,
    nx_guard = const cfg!(feature = "la-nx-guard") as u8,
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    pub regs: [usize; 32],
    pub(crate) fp: [u64; 32],
    pub(crate) fcc: [u8; 8],
    pub(crate) fcsr: u32,
    pub pc: usize,
    badv: usize,
    estat: usize,
    plv: usize,
    user_enter: u64,
    user_leave: u64,
}

impl Context {
    pub const fn new(entry: usize, stack: usize) -> Self {
        let mut regs = [0; 32];
        regs[3] = stack;
        Self {
            regs,
            fp: [0; 32],
            fcc: [0; 8],
            fcsr: 0,
            pc: entry,
            badv: 0,
            estat: 0,
            plv: 0,
            user_enter: 0,
            user_leave: 0,
        }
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
pub unsafe fn resume_for(
    space: &AddressSpace<'_>,
    context: &mut Context,
    ticks: Option<usize>,
) -> Trap {
    debug_assert!(space.root().is_multiple_of(PAGE_SIZE));
    // SAFETY: the tables are live and isolated from PLV3 writes. One ASID is
    // shared by sequential callers, so there are no stale translations.
    unsafe {
        asm!("csrwr {root}, 0x19", "dbar 0", "invtlb 0, $zero, $zero", "ibar 0",
            root = inout(reg) space.root() => _, options(nostack));
        if let Some(interval) = ticks {
            super::timer::arm(interval);
        }
        let prmd = if ticks.is_some() { 7 } else { 3 };
        __la_enter(context, prmd);
        #[cfg(feature = "la-nx-guard")]
        {
            // Keep the timer running across internal data faults. Sum only
            // the PLV3 intervals for the scheduler's user CPU accounting.
            let mut elapsed = 0u64;
            while context.plv == 3 && matches!((context.estat >> 16) & 63, 1 | 2) {
                let instruction: usize;
                asm!("csrrd {}, 0x8", out(reg) instruction, options(nostack));
                if !nx::handle(space, context, instruction as u32) {
                    break;
                }
                elapsed = elapsed.wrapping_add(context.user_leave.wrapping_sub(context.user_enter));
                __la_enter(context, prmd);
            }
            context.user_enter = context.user_enter.wrapping_sub(elapsed);
        }
        if ticks.is_some() {
            super::timer::stop();
        }
        asm!(
            "csrwr $zero, 0x19",
            "invtlb 0, $zero, $zero",
            options(nostack)
        );
    }
    Trap {
        plv: context.plv,
        code: (context.estat >> 16) & 0x3f,
        badv: context.badv,
        pending: context.estat & 0x1fff,
    }
}
