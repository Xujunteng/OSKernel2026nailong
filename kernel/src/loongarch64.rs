//! Minimal QEMU virt UART/GED platform probe, 2026-11-16, GPL-3.0-only.
//! Addresses and semantics checked in QEMU v8.2.2's official sources:
//! include/hw/pci-host/ls7a.h, hw/acpi/generic_event_device.c, and
//! tests/tcg/loongarch64/system/boot.S. No external implementation copied.
//! Physical addressing, PLV0 and one hart only; see docs/background-alignment.md.
use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

pub const NAME: &str = "loongarch64";
const UART: usize = 0x1fe0_01e0;
const GED_SLEEP_CONTROL: usize = 0x100e_001c;

#[cfg(feature = "boot-fault")]
pub fn inject_fault() -> ! {
    // SAFETY: intentional INE, handled by EENTRY on the emergency stack.
    unsafe { asm!(".word 0", options(noreturn)) }
}

pub fn console_putchar(byte: u8) {
    // SAFETY: QEMU virt maps a byte-wide 16550 UART here. The probe runs
    // without translation or interrupts; no other hart uses the device.
    unsafe {
        while read_volatile((UART + 5) as *const u8) & 0x20 == 0 {
            core::hint::spin_loop();
        }
        write_volatile(UART as *mut u8, byte);
        asm!("dbar 0", options(nostack));
    }
}

pub fn shutdown(_failure: bool) -> ! {
    // GED has no failure exit status; the smoke runner must inspect PANIC
    // output as well as the process status, including on this architecture.
    // SAFETY: byte-wide sleep control: SLP_TYP=5, SLP_EN=1 requests poweroff.
    unsafe {
        write_volatile(GED_SLEEP_CONTROL as *mut u8, 0x34);
        asm!("dbar 0", options(nostack));
    }
    // MMIO poweroff is asynchronous: returning from the store is expected.
    // Do not print a spurious panic while QEMU processes its shutdown request.
    loop {
        // SAFETY: no work remains; the supervisor will timeout a failed reset.
        unsafe { asm!("idle 0", options(nostack)) };
    }
}
