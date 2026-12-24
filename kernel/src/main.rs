//! LoongArch kernel entry. Entry/BSS pattern adapted from rCore-Tutorial-v3/ch1,
//! commit 85fe952a04c4b671fef1beb2f470591ae7ea5123, GPL-3.0.
//! Modified 2026-11-16: boot protocol, self-checks and failure injection.
//! See THIRD_PARTY.md. This is a single-hart teaching baseline.
#![no_std]
#![no_main]
#![deny(warnings)]

use core::arch::global_asm;
use core::panic::PanicInfo;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

#[cfg(all(
    any(
        feature = "la-platform",
        feature = "la-entropy",
        feature = "net-platform",
        feature = "la-firstcase",
        all(feature = "la-disk", not(feature = "boot-hang"))
    ),
    not(any(feature = "boot-panic", feature = "boot-fault"))
))]
mod la;

#[cfg(feature = "la-suite")]
extern crate alloc;
#[cfg(feature = "la-suite")]
#[path = "../../os/src/ipv4.rs"]
mod ipv4;
#[cfg(feature = "la-suite")]
use la::net;
#[cfg(feature = "la-suite")]
mod la_heap;
#[cfg(feature = "la-suite")]
#[path = "../../os/src/sync/up.rs"]
mod sync;

mod console;
#[cfg(any(
    feature = "la-firstcase",
    all(
        feature = "la-disk",
        not(any(feature = "boot-panic", feature = "boot-fault", feature = "boot-hang"))
    )
))]
mod la_disk;
#[cfg(feature = "la-firstcase")]
mod la_firstcase;
#[cfg(feature = "la-suite")]
mod la_signals;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_syslog.rs"]
mod la_syslog;
#[cfg(feature = "la-suite")]
mod la_timex;
#[cfg(feature = "la-firstcase")]
mod la_user_cpu;
#[cfg(feature = "la-firstcase")]
mod la_user_elf;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_altstack.rs"]
mod linux_altstack;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_core.rs"]
mod linux_core;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_credentials.rs"]
mod linux_credentials;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_exec.rs"]
mod linux_exec;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_posix_timers.rs"]
mod linux_posix_timers;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_priority.rs"]
mod linux_priority;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_process_abi.rs"]
mod linux_process_abi;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_realtime.rs"]
mod linux_realtime;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_rlimit.rs"]
mod linux_rlimit;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_sleep.rs"]
mod linux_sleep;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_time_abi.rs"]
mod linux_time_abi;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_times.rs"]
mod linux_times;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_vm.rs"]
mod linux_vm;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_wait.rs"]
mod linux_wait;
#[cfg(feature = "la-suite")]
#[path = "../../common/linux_waitv.rs"]
mod linux_waitv;
#[cfg(any(feature = "net-platform", feature = "la-suite"))]
#[path = "../../common/net_wire.rs"]
mod net_wire;
#[cfg(feature = "net-platform")]
#[path = "../../common/net_wire_probe.rs"]
mod net_wire_probe;
#[cfg(target_arch = "loongarch64")]
#[path = "loongarch64.rs"]
mod platform;
#[cfg(feature = "la-suite")]
#[path = "../../common/resident_signal.rs"]
mod resident_signal;
#[cfg(feature = "la-suite")]
#[path = "../../common/rt_window.rs"]
mod rt_window;
#[cfg(feature = "la-firstcase")]
#[path = "../../os/src/sha256.rs"]
mod sha256;
#[cfg(feature = "la-suite")]
#[path = "../../os/src/disk/suite.rs"]
mod suite;
#[cfg(feature = "la-suite")]
#[path = "../../common/user_copy.rs"]
mod user_copy;
#[cfg(feature = "la-suite")]
use la_disk::ext4;
#[cfg(feature = "la-suite")]
#[path = "../../os/src/disk/vfs.rs"]
mod vfs;
#[cfg(not(target_arch = "loongarch64"))]
compile_error!("The RV ch5 kernel is built from os/: use make build");

#[cfg(target_arch = "loongarch64")]
global_asm!(include_str!("entry-loongarch64.S"));
#[cfg(all(target_arch = "loongarch64", feature = "la-suite"))]
global_asm!(include_str!("memory.S"));
// Make rustc dep-info track layout edits, so Cargo relinks on linker-only changes.
// An anonymous unused constant adds no bytes to the kernel image.
#[cfg(target_arch = "loongarch64")]
const _: &[u8] = include_bytes!("../linker-loongarch64.ld");

#[cfg(any(
    all(feature = "boot-panic", feature = "boot-hang"),
    all(feature = "boot-panic", feature = "boot-fault"),
    all(feature = "boot-hang", feature = "boot-fault")
))]
compile_error!("boot-panic, boot-hang and boot-fault must be tested separately");

static mut BSS_PROBE: usize = 0;
static mut DATA_PROBE: usize = 0x4e41_494c_4f4e_4701;

unsafe extern "C" {
    static mut sbss: u8;
    static mut ebss: u8;
}

fn clear_bss() {
    let mut cursor = addr_of_mut!(sbss);
    let end = addr_of_mut!(ebss);
    // The official image has over 160 MiB of BSS. Avoid a byte store
    // and a loop branch for every byte before the first user dispatch.
    // SAFETY: the linker places the active stack before [sbss, ebss).
    // Use only aligned complete words, and never round ebss upwards.
    unsafe {
        while cursor < end && !cursor.cast::<usize>().is_aligned() {
            write_volatile(cursor, 0);
            cursor = cursor.add(1);
        }
        while (end as usize).saturating_sub(cursor as usize) >= size_of::<usize>() {
            write_volatile(cursor.cast::<usize>(), 0);
            cursor = cursor.add(size_of::<usize>());
        }
        while cursor < end {
            write_volatile(cursor, 0);
            cursor = cursor.add(1);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_main(hart_id: usize, dtb: usize) -> ! {
    clear_bss();
    #[cfg(feature = "la-suite")]
    la_heap::init();
    println!("[boot] rust_main hart={} dtb={:#x}", hart_id, dtb);
    println!("[boot] arch={}", platform::NAME);
    // SAFETY: boot is single-hart, and both probes are valid static storage.
    unsafe {
        assert_eq!(read_volatile(addr_of!(BSS_PROBE)), 0);
        assert_eq!(read_volatile(addr_of!(DATA_PROBE)), 0x4e41_494c_4f4e_4701);
    }
    println!("[boot] bss/data ok");

    #[cfg(feature = "boot-fault")]
    platform::inject_fault();

    #[cfg(feature = "boot-panic")]
    panic!("intentional boot-panic validation");

    #[cfg(not(any(feature = "boot-panic", feature = "boot-fault")))]
    {
        // 此时仍能直接访问启动时传入的物理地址，须在启用分页前读完设备树中的启动信息。
        // la-suite 在启动阶段利用传入的设备树初始化随机种子和用户映像池。
        // 追踪首个用户程序的内存来源时，从这里继续到 init_image_pool。
        #[cfg(feature = "la-suite")]
        // SAFETY: direct physical addressing is still active. QEMU reserves
        // the 1 MiB below the kernel exclusively for its boot device tree.
        unsafe {
            la::entropy::init_fdt_seed(dtb);
            la_user_cpu::init_image_pool(dtb);
        }
        #[cfg(any(
            feature = "la-platform",
            feature = "la-entropy",
            feature = "net-platform",
            feature = "la-firstcase",
            all(feature = "la-disk", not(feature = "boot-hang"))
        ))]
        la::init();
        #[cfg(all(feature = "la-platform", not(feature = "la-firstcase")))]
        la::verify();
        #[cfg(all(feature = "la-entropy", not(feature = "la-firstcase")))]
        la::entropy::verify();
        #[cfg(feature = "net-platform")]
        {
            net_wire_probe::boot_probe();
            la::net::probe();
        }
        println!("[boot] ready");
        #[cfg(feature = "dual-block-probe")]
        {
            use la_disk::block::Unit::{Auxiliary, Primary};
            la_disk::block::verify(
                la_disk::open_block(Primary, 0).expect("primary test volume"),
                la_disk::open_block(Auxiliary, 0).expect("auxiliary test volume"),
                la_disk::open_block(Auxiliary, 1).expect("auxiliary MBR partition"),
            )
            .expect("dual block probe");
        }
        #[cfg(feature = "boot-hang")]
        {
            println!("[boot] injected hang");
            loop {
                core::hint::spin_loop();
            }
        }
        #[cfg(all(not(feature = "boot-hang"), feature = "la-firstcase"))]
        la_firstcase::run();
        #[cfg(all(
            feature = "la-disk",
            not(any(feature = "boot-hang", feature = "la-firstcase"))
        ))]
        la_disk::verify();
        #[cfg(not(any(feature = "boot-hang", feature = "la-firstcase")))]
        platform::shutdown(false)
    }
}

/// Fatal startup-only diagnostic; not a user-context/syscall trap handler.
#[unsafe(no_mangle)]
pub extern "C" fn boot_exception(cause: usize, pc: usize, addr: usize, sp: usize) -> ! {
    println!(
        "[boot] PANIC: exception arch={} cause={:#x} pc={:#x} addr={:#x} sp={:#x}",
        platform::NAME,
        cause,
        pc,
        addr,
        sp
    );
    platform::shutdown(true)
}

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    println!("[boot] PANIC: {}", info);
    platform::shutdown(true)
}
