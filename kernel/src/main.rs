//! Week-one bootstrap. Entry/BSS pattern adapted from rCore-Tutorial-v3/ch1,
//! commit 85fe952a04c4b671fef1beb2f470591ae7ea5123, GPL-3.0.
//! Modified 2026-11-16: boot protocol, self-checks and failure injection.
//! See THIRD_PARTY.md. This is a single-hart teaching baseline.
#![no_std]
#![no_main]
#![deny(warnings)]

use core::arch::global_asm;
use core::panic::PanicInfo;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

mod console;
#[cfg(all(feature = "disk-sector", target_arch = "riscv64"))]
mod disk_validation;
#[cfg(all(feature = "disk-readonly", target_arch = "riscv64"))]
mod ext4;
#[cfg(all(feature = "disk-sector", target_arch = "riscv64"))]
mod virtio_blk;

#[cfg(all(feature = "disk-sector", not(target_arch = "riscv64")))]
compile_error!("disk validation currently supports RISC-V QEMU virt only");
#[cfg(target_arch = "loongarch64")]
#[path = "loongarch64.rs"]
mod platform;
#[cfg(target_arch = "riscv64")]
#[path = "sbi.rs"]
mod platform;

#[cfg(target_arch = "riscv64")]
global_asm!(include_str!("entry.S"));
#[cfg(target_arch = "loongarch64")]
global_asm!(include_str!("entry-loongarch64.S"));
// Make rustc dep-info track layout edits, so Cargo relinks on linker-only changes.
// An anonymous unused constant adds no bytes to the kernel image.
#[cfg(target_arch = "riscv64")]
const _: &[u8] = include_bytes!("../linker.ld");
#[cfg(target_arch = "loongarch64")]
const _: &[u8] = include_bytes!("../linker-loongarch64.ld");

#[cfg(all(feature = "boot-panic", feature = "boot-hang"))]
compile_error!("boot-panic and boot-hang must be tested separately");

static mut BSS_PROBE: usize = 0;
static mut DATA_PROBE: usize = 0x4e41_494c_4f4e_4701;

unsafe extern "C" {
    static mut sbss: u8;
    static mut ebss: u8;
}

fn clear_bss() {
    let mut cursor = addr_of_mut!(sbss);
    let end = addr_of_mut!(ebss);
    while cursor < end {
        // SAFETY: the linker bounds the writable BSS; the active boot stack
        // is deliberately before sbss and must not be cleared here.
        unsafe {
            write_volatile(cursor, 0);
            cursor = cursor.add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_main(hart_id: usize, dtb: usize) -> ! {
    clear_bss();
    println!("[boot] rust_main hart={} dtb={:#x}", hart_id, dtb);
    println!("[boot] arch={}", platform::NAME);
    // SAFETY: boot is single-hart, and both probes are valid static storage.
    unsafe {
        assert_eq!(read_volatile(addr_of!(BSS_PROBE)), 0);
        assert_eq!(read_volatile(addr_of!(DATA_PROBE)), 0x4e41_494c_4f4e_4701);
    }
    println!("[boot] bss/data ok");

    #[cfg(feature = "boot-panic")]
    panic!("intentional boot-panic validation");

    #[cfg(not(feature = "boot-panic"))]
    {
        println!("[boot] ready");
        #[cfg(all(feature = "disk-sector", target_arch = "riscv64"))]
        disk_validation::run();
        #[cfg(feature = "boot-hang")]
        loop {
            core::hint::spin_loop();
        }
        #[cfg(not(feature = "boot-hang"))]
        platform::shutdown(false)
    }
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    println!("[boot] PANIC: {}", info);
    platform::shutdown(true)
}
