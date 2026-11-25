//! Single-hart LoongArch firstcase user context. The kernel keeps a PLV0-only
//! identity window; PLV3 has only the two mappings installed by la_enter_user.
//! See the LoongArch Architecture Reference Manual, Vol. 1, §§5.4 and 7.5.
use crate::la_user_elf::{self, IMAGE_BASE, STACK_BASE, USER_REGION_BYTES};
use crate::platform;
use core::arch::global_asm;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, Ordering};

global_asm!(include_str!("la_user_cpu.S"), options(raw));

#[repr(align(16384))]
struct UserPage([u8; USER_REGION_BYTES]);

// Each mapping uses only the even 16 KiB page of a paired TLB entry.
const _: () = assert!(USER_REGION_BYTES == 16384);
const _: () = assert!(IMAGE_BASE.is_multiple_of(2 * USER_REGION_BYTES));
const _: () = assert!(STACK_BASE.is_multiple_of(2 * USER_REGION_BYTES));
static mut IMAGE: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut STACK: UserPage = UserPage([0; USER_REGION_BYTES]);
static STARTED: AtomicBool = AtomicBool::new(false);
static WROTE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn la_enter_user(
        entry: usize,
        sp: usize,
        image: usize,
        stack: usize,
        image_va: usize,
        stack_va: usize,
    ) -> !;
}

pub fn run(elf: &[u8]) -> ! {
    assert!(
        !STARTED.swap(true, Ordering::AcqRel),
        "firstcase already running"
    );
    // SAFETY: run owns these pages until the first ERTN. After that a single
    // user runs and Rust accesses them only during a synchronous system call.
    let user = unsafe {
        la_user_elf::prepare(
            elf,
            &mut *addr_of_mut!(IMAGE.0),
            &mut *addr_of_mut!(STACK.0),
        )
    }
    .unwrap_or_else(|reason| panic!("LoongArch user ELF: {reason}"));
    crate::println!(
        "[la-firstcase] user entry={:#x} sp={:#x}",
        user.entry,
        user.sp
    );
    // SAFETY: low-linked kernel addresses are guest physical addresses at boot;
    // these statics each reserve one aligned page for the life of the kernel.
    unsafe {
        la_enter_user(
            user.entry,
            user.sp,
            addr_of!(IMAGE) as usize,
            addr_of!(STACK) as usize,
            IMAGE_BASE,
            STACK_BASE,
        )
    }
}

/// PLV0 sees identity-mapped physical addresses, so it must translate a
/// validated user VA to this process's backing page before reading it.
fn sys_write(fd: usize, ptr: usize, len: usize, previous_plv: usize) -> isize {
    if fd != 1 && fd != 2 {
        return -9; // EBADF
    }
    if len == 0 {
        return 0;
    }
    for (base, backing) in [(IMAGE_BASE, addr_of!(IMAGE)), (STACK_BASE, addr_of!(STACK))] {
        let Some(offset) = ptr.checked_sub(base) else {
            continue;
        };
        if offset < USER_REGION_BYTES && len <= USER_REGION_BYTES - offset {
            if !WROTE.swap(true, Ordering::Relaxed) {
                crate::println!("[la-firstcase] syscall=write from_plv={}", previous_plv);
            }
            // SAFETY: the full range belongs to a readable mapped page, the
            // only user task is stopped in this trap, and the byte slice is
            // dropped before returning to it.
            let bytes =
                unsafe { core::slice::from_raw_parts(backing.cast::<u8>().add(offset), len) };
            for &byte in bytes {
                platform::console_putchar(byte);
            }
            return len as isize;
        }
    }
    -14 // EFAULT
}

#[unsafe(no_mangle)]
extern "C" fn la_user_dispatch(
    nr: usize,
    arg0: usize,
    arg1: usize,
    arg2: usize,
    plv: usize,
    cause: usize,
    pc: usize,
    badv: usize,
) -> isize {
    // PRMD.PPLV and ESTAT.Ecode are provided by the CPU on exception entry.
    assert!(
        plv == 3 && cause == 11,
        "user trap plv={plv} ecode={cause} pc={pc:#x} badv={badv:#x}"
    );
    match nr {
        64 => sys_write(arg0, arg1, arg2, plv),
        93 | 94 => {
            let status = arg0 as i32;
            crate::println!(
                "[la-firstcase] syscall=exit from_plv={} code={}",
                plv,
                status
            );
            platform::shutdown(status != 0)
        }
        _ => -38, // ENOSYS
    }
}
