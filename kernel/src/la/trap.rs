//! Synchronous PLV3 entry and exception return on the boot hart.
use super::mm::{AddressSpace, PAGE_SIZE, USER_VA_BITS};
use core::arch::{asm, global_asm};
use core::mem::offset_of;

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
    nx_refill = const cfg!(feature = "la-nx-refill") as u8,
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
#[cfg(not(feature = "la-suite"))]
pub unsafe fn resume_for(
    space: &AddressSpace<'_>,
    context: &mut Context,
    ticks: Option<usize>,
) -> Trap {
    if let Some(interval) = ticks {
        super::timer::arm(interval);
    }
    // SAFETY: the caller owns the mappings, context and boot timer.
    let event = unsafe { enter(space, context, ticks.is_some()) };
    if ticks.is_some() {
        super::timer::stop();
    }
    event
}

/// Resume a suite task without extending its existing absolute deadline.
///
/// # Safety
/// The caller owns the boot hart, active mappings, context and timer.
/// Kernel interrupts remain disabled until the next user entry.
#[cfg(feature = "la-suite")]
pub(crate) unsafe fn resume_until(
    space: &AddressSpace<'_>,
    context: &mut Context,
    timer: &mut super::timer::DispatchTimer,
    deadline: u64,
) -> Trap {
    timer.arm_until(deadline);
    // SAFETY: the suite exclusively owns this hart and stopped user task.
    let event = unsafe { enter(space, context, true) };
    // A synchronous exception can also report a pending timer IRQ.
    if event.pending & super::timer::IRQ != 0 {
        timer.cancel();
    }
    event
}

unsafe fn enter(space: &AddressSpace<'_>, context: &mut Context, timed: bool) -> Trap {
    debug_assert!(space.root().is_multiple_of(PAGE_SIZE));
    #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
    let task = core::ptr::from_ref(context).addr();
    // SAFETY: the sole hart uses one suite page-table root. PLV0 accesses
    // memory via direct windows with PGDL cleared. Flush before PLV3 unless
    // this is an unchanged, same-context syscall continuation. The first
    // entry and every page-table edit force a flush, even on root reuse.
    unsafe {
        #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
        if !space.can_resume(task, context.pc) {
            asm!("dbar 0", "invtlb 0, $zero, $zero", options(nostack));
        }
        asm!("csrwr {root}, 0x19", "dbar 0", "ibar 0",
            root = inout(reg) space.root() => _, options(nostack));
        __la_enter(context, if timed { 7 } else { 3 });
        asm!("csrwr $zero, 0x19", options(nostack));
        #[cfg(not(all(feature = "la-suite", feature = "la-nx-refill")))]
        asm!("invtlb 0, $zero, $zero", options(nostack));
    }
    #[cfg(all(feature = "la-suite", feature = "la-nx-refill"))]
    if context.plv == 3 {
        space.trapped(task, context.pc, context.regs[11], context.estat);
    }
    Trap {
        plv: context.plv,
        code: (context.estat >> 16) & 0x3f,
        badv: context.badv,
        pending: context.estat & 0x1fff,
    }
}
