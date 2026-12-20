//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Implementation of [`TrapContext`]
use riscv::register::sstatus::{self, SPP, Sstatus};

#[derive(Clone, Copy)]
#[repr(C)]
///trap context structure containing sstatus, sepc and registers
pub struct TrapContext {
    /// general regs[0..31]
    pub x: [usize; 32],
    /// CSR sstatus      
    pub sstatus: Sstatus,
    /// CSR sepc
    pub sepc: usize,
    /// Addr of Page Table
    pub kernel_satp: usize,
    /// kernel stack
    pub kernel_sp: usize,
    /// Addr of trap_handler function
    pub trap_handler: usize,
    // RV64GC Linux user state, with the integer layout above kept stable for
    // the trampoline. Each task retains its own FP registers across scheduling.
    #[cfg(feature = "disk-suite")]
    pub(crate) fp: [u64; 32],
    #[cfg(feature = "disk-suite")]
    pub(crate) fcsr: u32,
    // S-mode only. Reset on every full return, including fork and sigreturn.
    #[cfg(feature = "disk-suite")]
    pub(crate) query: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) answer: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) remaining: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) system_ticks: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) inline_sp: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) inline_until: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) seek_fd: usize,
    #[cfg(feature = "disk-suite")]
    pub(crate) seek_off_ptr: usize,
}

#[cfg(feature = "disk-suite")]
const _: () = {
    assert!(core::mem::offset_of!(TrapContext, fp) == 37 * 8);
    assert!(core::mem::offset_of!(TrapContext, fcsr) == 69 * 8);
    assert!(core::mem::offset_of!(TrapContext, query) == 70 * 8);
    assert!(core::mem::offset_of!(TrapContext, answer) == 71 * 8);
    assert!(core::mem::offset_of!(TrapContext, remaining) == 72 * 8);
    assert!(core::mem::offset_of!(TrapContext, system_ticks) == 73 * 8);
    assert!(core::mem::offset_of!(TrapContext, inline_sp) == 74 * 8);
    assert!(core::mem::offset_of!(TrapContext, inline_until) == 75 * 8);
    assert!(core::mem::offset_of!(TrapContext, seek_fd) == 76 * 8);
    assert!(core::mem::offset_of!(TrapContext, seek_off_ptr) == 77 * 8);
};

impl TrapContext {
    ///set stack pointer to x_2 reg (sp)
    pub fn set_sp(&mut self, sp: usize) {
        self.x[2] = sp;
    }
    ///init app context
    pub fn app_init_context(
        entry: usize,
        sp: usize,
        kernel_satp: usize,
        kernel_sp: usize,
        trap_handler: usize,
    ) -> Self {
        let mut sstatus = sstatus::read();
        // set CPU privilege to User after trapping back
        sstatus.set_spp(SPP::User);
        let mut cx = Self {
            x: [0; 32],
            sstatus,
            sepc: entry,
            kernel_satp,
            kernel_sp,
            trap_handler,
            #[cfg(feature = "disk-suite")]
            fp: [0; 32],
            #[cfg(feature = "disk-suite")]
            fcsr: 0,
            #[cfg(feature = "disk-suite")]
            query: 0,
            #[cfg(feature = "disk-suite")]
            answer: 0,
            #[cfg(feature = "disk-suite")]
            remaining: 0,
            #[cfg(feature = "disk-suite")]
            system_ticks: 0,
            #[cfg(feature = "disk-suite")]
            inline_sp: 0,
            #[cfg(feature = "disk-suite")]
            inline_until: 0,
            #[cfg(feature = "disk-suite")]
            seek_fd: usize::MAX,
            #[cfg(feature = "disk-suite")]
            seek_off_ptr: 0,
        };
        cx.set_sp(sp);
        cx
    }
}
