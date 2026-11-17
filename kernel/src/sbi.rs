//! SBI calls: legacy console putchar and SBI v0.2 System Reset extension.
//! Interface follows rCore ch1's console_putchar/shutdown boundary; rewritten
//! 2026-11-16 without sbi-rt. See THIRD_PARTY.md and docs/research.md.
use core::arch::asm;

pub const NAME: &str = "riscv64";

#[cfg(feature = "boot-fault")]
pub fn inject_fault() -> ! {
    // SAFETY: intentional illegal instruction, handled by our fatal boot vector.
    unsafe { asm!(".word 0", options(noreturn)) }
}

pub fn console_putchar(byte: u8) {
    // SAFETY: OpenSBI provides legacy console extension 0x1. No memory is
    // passed; a0/a1 are declared clobbered and remaining registers preserved.
    unsafe {
        asm!("ecall", inlateout("a0") usize::from(byte) => _,
             inlateout("a1") 0usize => _, in("a6") 0usize, in("a7") 1usize);
    }
}

pub fn shutdown(failure: bool) -> ! {
    // SAFETY: SRST (0x53525354), function 0, type 0 (shutdown), reason 0/1.
    unsafe {
        asm!("ecall", inlateout("a0") 0usize => _,
             inlateout("a1") usize::from(failure) => _,
             in("a6") 0usize, in("a7") 0x5352_5354usize);
    }
    // A returning reset is a firmware failure; never print a success result.
    crate::println!("[boot] PANIC: SBI reset returned");
    loop {
        // SAFETY: interrupts are disabled and there is no further work.
        unsafe { asm!("wfi") };
    }
}
