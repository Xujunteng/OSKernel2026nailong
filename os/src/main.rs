//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! The main module and entrypoint
//!
//! Various facilities of the kernels are implemented as submodules. The most
//! important ones are:
//!
//! - [`trap`]: Handles all cases of switching from userspace to the kernel
//! - [`task`]: Task management
//! - [`syscall`]: System call handling and implementation
//! - [`mm`]: Address map using SV39
//! - [`sync`]:Wrap a static data structure inside it so that we are able to access it without any `unsafe`.
//!
//! The operating system also starts in this module. Kernel code starts
//! executing from `entry.asm`, after which [`rust_main()`] is called to
//! initialize various pieces of functionality. (See its source code for
//! details.)
//!
//! We then call [`task::run_tasks()`] and for the first time go to
//! userspace.

#![deny(missing_docs)]
#![deny(warnings)]
// Preserve the upstream teaching constructors without adding unused API.
#![allow(clippy::new_without_default)]
// 赛事 nightly 上用 Arc::try_new 在用户文件映射分配失败时返回 ENOMEM。
#![cfg_attr(feature = "disk-suite", feature(allocator_api))]
#![no_std]
#![no_main]

macro_rules! linker_symbol_addr {
    ($symbol:path) => {
        ($symbol as *const ()).addr()
    };
}

extern crate alloc;

#[macro_use]
extern crate bitflags;

use log::*;

#[path = "boards/qemu.rs"]
mod board;

#[macro_use]
mod console;
mod config;
mod device_tree;
#[cfg(feature = "disk-readonly")]
mod disk;
#[cfg(feature = "rv-entropy")]
#[cfg_attr(feature = "disk-suite", allow(dead_code))] // Used by the VFS integration.
mod entropy;
#[cfg(feature = "disk-suite")]
mod ipv4;
mod lang_items;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_altstack.rs"]
mod linux_altstack;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_child_status.rs"]
mod linux_child_status;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_core.rs"]
mod linux_core;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_credentials.rs"]
mod linux_credentials;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_exec.rs"]
mod linux_exec;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_posix_timers.rs"]
mod linux_posix_timers;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_priority.rs"]
mod linux_priority;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_process_abi.rs"]
mod linux_process_abi;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_realtime.rs"]
mod linux_realtime;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_rlimit.rs"]
mod linux_rlimit;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_sleep.rs"]
mod linux_sleep;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_time_abi.rs"]
mod linux_time_abi;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_times.rs"]
mod linux_times;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_wait.rs"]
mod linux_wait;
#[cfg(feature = "disk-suite")]
#[path = "../../common/linux_waitv.rs"]
mod linux_waitv;
mod loader;
mod logging;
pub mod mm;
#[cfg(any(feature = "net-platform", feature = "disk-suite"))]
mod net;
#[cfg(any(feature = "net-platform", feature = "disk-suite"))]
#[path = "../../common/net_wire.rs"]
mod net_wire;
#[cfg(feature = "net-platform")]
#[path = "../../common/net_wire_probe.rs"]
mod net_wire_probe;
#[cfg(feature = "disk-suite")]
#[path = "../../common/resident_signal.rs"]
mod resident_signal;
#[cfg(feature = "disk-suite")]
#[path = "../../common/rt_window.rs"]
mod rt_window;
mod sbi;
#[cfg(feature = "disk-firstcase")]
mod sha256;
#[cfg(feature = "disk-suite")]
#[path = "disk/suite.rs"]
mod suite;
pub mod sync;
pub mod syscall;
pub mod task;
pub mod timer;
pub mod trap;
#[path = "../../common/user_copy.rs"]
mod user_copy;

use core::arch::global_asm;

global_asm!(include_str!("entry.asm"));
#[cfg(feature = "disk-suite")]
global_asm!(include_str!("memory.S"));
global_asm!(include_str!(concat!(env!("OUT_DIR"), "/link_app.S")));
const _: &[u8] = include_bytes!("linker-qemu.ld");

#[cfg(any(
    all(feature = "boot-panic", feature = "boot-hang"),
    all(feature = "boot-panic", feature = "boot-fault"),
    all(feature = "boot-hang", feature = "boot-fault")
))]
compile_error!("boot-panic, boot-hang and boot-fault must be tested separately");
/// clear BSS segment
fn clear_bss() {
    unsafe extern "C" {
        safe fn sbss();
        safe fn ebss();
    }
    unsafe {
        core::slice::from_raw_parts_mut(
            linker_symbol_addr!(sbss) as *mut u8,
            linker_symbol_addr!(ebss) - linker_symbol_addr!(sbss),
        )
        .fill(0);
    }
}

/// the rust entry-point of os
#[unsafe(no_mangle)]
#[cfg_attr(
    any(feature = "boot-panic", feature = "boot-fault", feature = "boot-hang"),
    allow(unreachable_code)
)]
pub fn rust_main(hart_id: usize, dtb_pa: usize) -> ! {
    clear_bss();
    println!("[boot] rust_main hart={} dtb={:#x}", hart_id, dtb_pa);
    println!("[boot] arch=riscv64");
    println!("[boot] baseline=rcore-ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1");
    #[cfg(feature = "boot-fault")]
    unsafe {
        core::arch::asm!(".word 0", options(noreturn));
    }
    #[cfg(feature = "boot-panic")]
    panic!("intentional boot-panic validation");
    println!("[boot] ready");
    #[cfg(feature = "boot-hang")]
    {
        println!("[boot] injected hang");
        loop {
            core::hint::spin_loop();
        }
    }
    logging::init();
    // 先从设备树确定可用内存上界和时钟频率，后续页帧分配和定时换算都依赖这两个值。
    device_tree::init(dtb_pa, hart_id);
    #[cfg(feature = "disk-suite")]
    println!(
        "[boot] monotonic ticks={} frequency={}",
        timer::get_time(),
        timer::frequency()
    );
    info!("[kernel] Hello, world!");
    mm::init();
    mm::remap_test();
    #[cfg(all(feature = "rv-entropy", not(feature = "disk-suite")))]
    entropy::verify();
    #[cfg(feature = "net-platform")]
    {
        net_wire_probe::boot_probe();
        net::probe();
    }
    #[cfg(feature = "disk-readonly")]
    {
        if let Err(error) = disk::init() {
            println!("[disk] initialization failed: {:?}", error);
            sbi::shutdown(true);
        }
    }
    #[cfg(all(feature = "disk-readonly", not(feature = "disk-firstcase")))]
    if let Err(error) = disk::validate_sector() {
        println!("[disk] sector read failed: {:?}", error);
        sbi::shutdown(true);
    }
    #[cfg(feature = "dual-block-probe")]
    {
        use disk::block::Unit::{Auxiliary, Primary};
        disk::block::verify(
            disk::open_block(Primary, 0).expect("primary test volume"),
            disk::open_block(Auxiliary, 0).expect("auxiliary test volume"),
            disk::open_block(Auxiliary, 1).expect("auxiliary MBR partition"),
        )
        .expect("dual block probe");
    }
    #[cfg(all(feature = "disk-readonly", not(feature = "disk-suite")))]
    if let Err(error) = disk::validate_sample() {
        println!("[disk] sample read failed: {:?}", error);
        sbi::shutdown(true);
    }
    // 比赛配置从这里转入盘内用例调度。下方 run_default 只在未启用
    // disk-suite 时编译，排查正式镜像的脚本入口应沿前一条路径。
    #[cfg(feature = "disk-suite")]
    task::disk_suite::run();
    #[cfg(not(feature = "disk-suite"))]
    run_default();
}

#[cfg(not(feature = "disk-suite"))]
fn run_default() -> ! {
    #[cfg(all(feature = "disk-firstcase", not(feature = "disk-two-cases")))]
    {
        const PATH: &str = "/musl/basic/write";
        // Bounded input buffer is freed before entering the first user process.
        let mut bytes = alloc::vec![0u8; 1024 * 1024];
        let count = match disk::read_file(PATH, &mut bytes) {
            Ok(count) => count,
            Err(error) => {
                println!("[firstcase] disk read rejected: {:?}", error);
                sbi::shutdown(true);
            }
        };
        // Hash the exact file slice passed to the loader, excluding unused capacity.
        let elf = &bytes[..count];
        print!(
            "[firstcase] loaded path={} bytes={} sha256=",
            PATH,
            elf.len()
        );
        for byte in sha256::digest(elf) {
            print!("{:02x}", byte);
        }
        println!("");
        if let Err(error) = task::add_firstcase(elf, PATH) {
            println!("[firstcase] ELF rejected: {}", error);
            sbi::shutdown(true);
        }
        drop(bytes);
        println!("#### OS COMP TEST GROUP START basic-musl ####");
    }
    #[cfg(feature = "disk-two-cases")]
    task::disk_batch::start();
    #[cfg(not(feature = "disk-firstcase"))]
    task::add_initproc();
    println!("after initproc!");
    trap::init();
    //trap::enable_interrupt();
    trap::enable_timer_interrupt();
    loader::list_apps();
    task::run_tasks()
}

/// Fatal early exception diagnostic; ch5 trap initialization later owns stvec.
#[unsafe(no_mangle)]
pub extern "C" fn boot_exception(cause: usize, pc: usize, addr: usize, sp: usize) -> ! {
    println!(
        "[boot] PANIC: exception arch=riscv64 cause={:#x} pc={:#x} addr={:#x} sp={:#x}",
        cause, pc, addr, sp
    );
    sbi::shutdown(true)
}
