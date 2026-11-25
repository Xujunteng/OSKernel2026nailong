//! Single-hart LoongArch user context for serial disk programs. The kernel keeps a PLV0-only
//! identity window; PLV3 has only the two mappings installed by la_enter_user.
//! See the LoongArch Architecture Reference Manual, Vol. 1, §§5.4 and 7.5.
use crate::la_user_elf::{self, IMAGE_BASE, STACK_BASE, USER_REGION_BYTES};
use crate::platform;
use core::arch::global_asm;
use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

global_asm!(include_str!("la_user_cpu.S"), options(raw));

#[repr(align(16384))]
struct UserPage([u8; USER_REGION_BYTES]);

// Each mapping uses only the even 16 KiB page of a paired TLB entry.
const _: () = assert!(USER_REGION_BYTES == 16384);
const _: () = assert!(IMAGE_BASE.is_multiple_of(2 * USER_REGION_BYTES));
const _: () = assert!(STACK_BASE.is_multiple_of(2 * USER_REGION_BYTES));
static mut IMAGE: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut STACK: UserPage = UserPage([0; USER_REGION_BYTES]);
// Zero denotes the dispatcher. A positive PID owns both user pages until its exit.
static ACTIVE_PID: AtomicUsize = AtomicUsize::new(0);
static WROTE: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn la_enter_user(
        entry: usize,
        sp: usize,
        image: usize,
        stack: usize,
        image_va: usize,
        stack_va: usize,
    ) -> i32;
}

pub fn run(elf: &[u8], path: &str, pid: usize) -> i32 {
    assert!(
        pid != 0 && pid <= i32::MAX as usize,
        "invalid disk process PID"
    );
    assert_eq!(
        ACTIVE_PID.compare_exchange(0, pid, Ordering::AcqRel, Ordering::Acquire),
        Ok(0),
        "disk process already running"
    );
    WROTE.store(false, Ordering::Relaxed);
    // SAFETY: run owns these pages until the first ERTN. After that a single
    // user runs and Rust accesses them only during a synchronous system call.
    let user = unsafe {
        la_user_elf::prepare(
            elf,
            path,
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
    let code = unsafe {
        la_enter_user(
            user.entry,
            user.sp,
            addr_of!(IMAGE) as usize,
            addr_of!(STACK) as usize,
            IMAGE_BASE,
            STACK_BASE,
        )
    };
    ACTIVE_PID.store(0, Ordering::Release);
    code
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

// Two integer ABI return registers. a0 holds the syscall result/exit status;
// a1 selects user ERTN (0) or resumption of the saved kernel caller (1).
#[repr(C)]
struct TrapResult {
    value: isize,
    exited: usize,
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
) -> TrapResult {
    // PRMD.PPLV and ESTAT.Ecode are provided by the CPU on exception entry.
    assert!(
        plv == 3 && cause == 11,
        "user trap plv={plv} ecode={cause} pc={pc:#x} badv={badv:#x}"
    );
    let value = match nr {
        64 => sys_write(arg0, arg1, arg2, plv),
        93 | 94 => {
            let status = arg0 as i32;
            crate::println!(
                "[la-firstcase] syscall=exit from_plv={} code={}",
                plv,
                status
            );
            return TrapResult {
                value: status as isize,
                exited: 1,
            };
        }
        172 => {
            let pid = ACTIVE_PID.load(Ordering::Acquire);
            crate::println!("[la-firstcase] syscall=getpid from_plv={} pid={}", plv, pid);
            pid as isize
        }
        _ => -38, // ENOSYS
    };
    TrapResult { value, exited: 0 }
}
