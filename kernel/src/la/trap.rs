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
    user_va_bits = const USER_VA_BITS,
);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    pub regs: [usize; 32],
    fp: [u64; 32],
    fcc: [u8; 8],
    fcsr: u32,
    pub pc: usize,
    badv: usize,
    estat: usize,
    plv: usize,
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
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Trap {
    pub plv: usize,
    pub code: usize,
    pub badv: usize,
}

unsafe extern "C" {
    fn __la_enter(context: *mut Context);
}

/// Enter PLV3 and return to the kernel caller on the next synchronous trap.
///
/// # Safety
/// Paging must be initialized and the context and address space must belong to
/// the caller, on the boot hart, with no concurrent use of the user mappings.
/// Entry and SP must satisfy the loaded program's ABI. Interrupts stay masked.
pub unsafe fn resume(space: &AddressSpace<'_>, context: &mut Context) -> Trap {
    debug_assert!(space.root().is_multiple_of(PAGE_SIZE));
    // SAFETY: the tables are live and isolated from PLV3 writes. One ASID is
    // shared by sequential callers, so there are no stale translations.
    unsafe {
        asm!("csrwr {root}, 0x19", "dbar 0", "invtlb 0, $zero, $zero", "ibar 0",
            root = inout(reg) space.root() => _, options(nostack));
        __la_enter(context);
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
    }
}
