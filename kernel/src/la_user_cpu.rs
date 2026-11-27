//! Connect the serial disk runner to the shared LoongArch 4 KiB user mappings
//! and synchronous trap entry. The ELF loader and syscall policy stay here.
use crate::la::mm::{AddressSpace, PAGE_SIZE, Table};
use crate::la::trap::{self, Context, Trap};
use crate::la_user_elf::{self, IMAGE_BASE, STACK_BASE, USER_REGION_BYTES};
use crate::platform;
use core::ptr::{NonNull, addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[repr(align(16384))]
struct UserPage([u8; USER_REGION_BYTES]);

const _: () = assert!(USER_REGION_BYTES.is_multiple_of(PAGE_SIZE));
static mut IMAGE: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut STACK: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut TABLES: [Table; 4] = [const { Table::EMPTY }; 4];
// Zero denotes the dispatcher. A positive PID owns the image and stack until exit.
static ACTIVE_PID: AtomicUsize = AtomicUsize::new(0);
static WROTE: AtomicBool = AtomicBool::new(false);

#[cfg(not(feature = "la-suite"))]
pub fn run(elf: &[u8], path: &str, pid: usize) -> i32 {
    match try_run(elf, path, &[], pid, |_, _| None) {
        Ok(Stop::Exit(code)) => code,
        Ok(Stop::Fault) => panic!("LoongArch disk user fault"),
        Err(reason) => panic!("LoongArch user ELF: {reason}"),
    }
}

pub enum Stop {
    Exit(i32),
    Fault,
}

pub fn try_run(
    elf: &[u8],
    path: &str,
    args: &[&str],
    pid: usize,
    mut filesystem: impl FnMut(usize, [usize; 6]) -> Option<isize>,
) -> Result<Stop, &'static str> {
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
            args,
            &mut *addr_of_mut!(IMAGE.0),
            &mut *addr_of_mut!(STACK.0),
            PAGE_SIZE,
        )
    };
    let user = match user {
        Ok(user) => user,
        Err(reason) => {
            ACTIVE_PID.store(0, Ordering::Release);
            return Err(reason);
        }
    };
    crate::println!(
        "[la-firstcase] user entry={:#x} sp={:#x}",
        user.entry,
        user.sp
    );
    // SAFETY: the active PID owns the static aligned pages. The fixture's
    // single load segment is RWE; the separate stack is writable and NX.
    let space = unsafe {
        let mut space = AddressSpace::new(&mut *addr_of_mut!(TABLES)).expect("LA user tables");
        for (base, backing, executable) in [
            (IMAGE_BASE, addr_of_mut!(IMAGE).cast::<u8>(), true),
            (STACK_BASE, addr_of_mut!(STACK).cast::<u8>(), false),
        ] {
            for offset in (0..USER_REGION_BYTES).step_by(PAGE_SIZE) {
                let page = NonNull::new(backing.add(offset)).unwrap();
                space
                    .map_user(base + offset, page, true, executable)
                    .expect("LA user mapping");
            }
        }
        space
    };
    let mut context = Context::new(user.entry, user.sp);
    let mut getpid_from_plv = None;
    #[cfg(feature = "la-suite")]
    let mut first_enosys = None;
    let stop = loop {
        // SAFETY: this hart exclusively owns the context and address space,
        // and the platform was initialized before dispatching disk programs.
        let event = unsafe { trap::resume(&space, &mut context) };
        assert_eq!(event.plv, 3, "trap did not come from PLV3");
        if event.code != 11 {
            crate::println!(
                "\n[la-firstcase] user fault ecode={} pc={:#x} badv={:#x}",
                event.code,
                context.pc,
                event.badv
            );
            break Stop::Fault;
        }
        let id = context.regs[11];
        // LoongArch a0–a5 are r4–r9. a7 (r11) is the syscall selector.
        let args = context.regs[4..10].try_into().unwrap();
        let outcome = if let Some(value) = filesystem(id, args) {
            TrapResult {
                value,
                exited: false,
            }
        } else {
            la_user_dispatch(&context, &event, &mut getpid_from_plv)
        };
        if outcome.exited {
            break Stop::Exit(outcome.value as i32);
        }
        #[cfg(feature = "la-suite")]
        if outcome.value == -38 {
            first_enosys.get_or_insert(context.regs[11]);
        }
        context.pc += 4;
        context.regs[4] = outcome.value as usize;
    };
    // Keep kernel diagnostics outside the guest's test output frame.
    if let Some(plv) = getpid_from_plv {
        crate::println!("[la-firstcase] syscall=getpid from_plv={} pid={}", plv, pid);
    }
    ACTIVE_PID.store(0, Ordering::Release);
    #[cfg(feature = "la-suite")]
    if let Some(id) = first_enosys {
        crate::println!("[c-suite] first enosys {}", id);
    }
    Ok(stop)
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

struct TrapResult {
    value: isize,
    exited: bool,
}

fn la_user_dispatch(
    context: &Context,
    trap: &Trap,
    getpid_from_plv: &mut Option<usize>,
) -> TrapResult {
    let plv = trap.plv;
    let value = match context.regs[11] {
        64 => sys_write(context.regs[4], context.regs[5], context.regs[6], plv),
        93 | 94 => {
            let status = context.regs[4] as i32;
            crate::println!(
                "[la-firstcase] syscall=exit from_plv={} code={}",
                plv,
                status
            );
            return TrapResult {
                value: status as isize,
                exited: true,
            };
        }
        172 => {
            *getpid_from_plv = Some(plv);
            ACTIVE_PID.load(Ordering::Acquire) as isize
        }
        _ => -38, // ENOSYS
    };
    TrapResult {
        value,
        exited: false,
    }
}

#[cfg(feature = "la-suite")]
pub(crate) struct UserMemory;

#[cfg(feature = "la-suite")]
impl UserMemory {
    fn address(ptr: usize, len: usize) -> Option<*mut u8> {
        for (base, backing) in [
            (IMAGE_BASE, addr_of_mut!(IMAGE)),
            (STACK_BASE, addr_of_mut!(STACK)),
        ] {
            if let Some(offset) = ptr.checked_sub(base)
                && offset < USER_REGION_BYTES
                && len <= USER_REGION_BYTES - offset
            {
                // SAFETY: offset and length are within the active mapping.
                return Some(unsafe { backing.cast::<u8>().add(offset) });
            }
        }
        None
    }
}

#[cfg(feature = "la-suite")]
impl crate::vfs::User for UserMemory {
    fn check(address: usize, len: usize, _write: bool) -> bool {
        len == 0 || Self::address(address, len).is_some()
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        if !output.is_empty() {
            let source = Self::address(address, output.len()).ok_or(-14isize)?;
            // SAFETY: synchronous trap, checked PLV3 range and distinct kernel buffer.
            unsafe { core::ptr::copy_nonoverlapping(source, output.as_mut_ptr(), output.len()) };
        }
        Ok(())
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        if !input.is_empty() {
            let target = Self::address(address, input.len()).ok_or(-14isize)?;
            // SAFETY: the current LA loader maps both user regions writable.
            unsafe { core::ptr::copy_nonoverlapping(input.as_ptr(), target, input.len()) };
        }
        Ok(())
    }

    fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
        for i in 0..output.len() {
            let source =
                Self::address(address.checked_add(i).ok_or(-14isize)?, 1).ok_or(-14isize)?;
            // SAFETY: synchronous trap and the single byte is mapped.
            let byte = unsafe { source.read() };
            if byte == 0 {
                return core::str::from_utf8(&output[..i]).map_err(|_| -22);
            }
            output[i] = byte;
        }
        Err(-36)
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            platform::console_putchar(byte);
        }
    }
}
