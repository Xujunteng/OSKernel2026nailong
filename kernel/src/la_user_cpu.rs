//! Connect the serial disk runner to the shared LoongArch 4 KiB user mappings
//! and synchronous trap entry. The ELF loader and syscall policy stay here.
use crate::la::mm::{AddressSpace, PAGE_SIZE, Table};
use crate::la::trap::{self, Context, Trap};
use crate::la_user_elf::{self, IMAGE_BASE, STACK_BASE, USER_REGION_BYTES};
use crate::platform;
use core::ptr::{NonNull, addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(feature = "la-suite")]
#[path = "la_suite_process.rs"]
mod suite_process;
#[cfg(feature = "la-suite")]
#[path = "la_suite_vm.rs"]
mod suite_vm;

/// The mounted disk and the current suite's descriptor table also supply
/// the physical file pages retained by a shared mapping.
#[cfg(feature = "la-suite")]
pub(crate) struct SuiteFiles<'a, 'disk> {
    pub descriptors: &'a mut crate::vfs::FileState,
    pub disk: &'a mut crate::ext4::Ext4<'disk, crate::la_disk::Disk>,
    // First used by the supervisor and then reused by exec while PLV3 is stopped.
    pub elf_buffer: &'a mut [u8],
    pub user_timeout_ms: usize,
}

#[repr(align(16384))]
struct UserPage([u8; USER_REGION_BYTES]);

const _: () = assert!(USER_REGION_BYTES.is_multiple_of(PAGE_SIZE));
static mut IMAGE: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut STACK: UserPage = UserPage([0; USER_REGION_BYTES]);
static mut TABLES: [Table; 4] = [const { Table::EMPTY }; 4];
// Zero denotes idle user mappings. A positive PID owns them until exit.
static ACTIVE_PID: AtomicUsize = AtomicUsize::new(0);
static WROTE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct ProcessIdentity {
    pid: usize,
    parent_pid: usize,
}

#[cfg(not(feature = "la-suite"))]
pub fn run(elf: &[u8], path: &str, pid: usize) -> i32 {
    let process = ProcessIdentity { pid, parent_pid: 0 };
    match try_run(elf, path, &[], process) {
        Ok(Stop::Exit(code)) => code,
        Ok(Stop::Fault) => panic!("LoongArch disk user fault"),
        Err(reason) => panic!("LoongArch user ELF: {reason}"),
    }
}

#[derive(Clone, Copy)]
pub enum Stop {
    Exit(i32),
    Fault,
    #[cfg(feature = "la-suite")]
    Timeout,
}

/// The PID 1 kernel supervisor runs one child to completion before starting
/// the next. Its process identity survives teardown of the child's mappings.
#[cfg(feature = "la-suite")]
pub struct SuiteSupervisor {
    pid: usize,
    next_child: usize,
}

#[cfg(feature = "la-suite")]
impl SuiteSupervisor {
    pub fn new() -> Self {
        Self {
            pid: 1,
            next_child: 2,
        }
    }

    pub fn run_child(
        &mut self,
        elf_size: usize,
        path: &str,
        args: &[&str],
        filesystem: &mut SuiteFiles<'_, '_>,
    ) -> Result<Stop, &'static str> {
        let process = ProcessIdentity {
            pid: self.next_child,
            parent_pid: self.pid,
        };
        self.next_child += 1;
        try_run(
            elf_size,
            path,
            args,
            process,
            &mut self.next_child,
            filesystem,
        )
    }
}

fn try_run(
    #[cfg(not(feature = "la-suite"))] elf: &[u8],
    #[cfg(feature = "la-suite")] elf_size: usize,
    path: &str,
    args: &[&str],
    process: ProcessIdentity,
    #[cfg(feature = "la-suite")] next_pid: &mut usize,
    #[cfg(feature = "la-suite")] filesystem: &mut SuiteFiles<'_, '_>,
) -> Result<Stop, &'static str> {
    let pid = process.pid;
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
    #[cfg(feature = "la-suite")]
    let elf = &filesystem.elf_buffer[..elf_size];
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
    let space = &mut unsafe {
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
    let context = Context::new(user.entry, user.sp);
    #[cfg(feature = "la-suite")]
    crate::println!(
        "[c-suite] launch pid={} parent={} path={}",
        pid,
        process.parent_pid,
        path
    );
    #[cfg(feature = "la-suite")]
    let stop = suite_process::run(space, context, process, next_pid, filesystem);
    #[cfg(not(feature = "la-suite"))]
    let stop = run_single(space, context, process);
    ACTIVE_PID.store(0, Ordering::Release);
    Ok(stop)
}

#[cfg(not(feature = "la-suite"))]
fn run_single(space: &AddressSpace<'_>, mut context: Context, process: ProcessIdentity) -> Stop {
    let mut getpid_from_plv = None;
    let stop = loop {
        // SAFETY: this hart exclusively owns the context and address space,
        // and the platform was initialized before dispatching disk programs.
        let event = unsafe { trap::resume(space, &mut context) };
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
        let outcome = la_user_dispatch(&context, &event, process, &mut getpid_from_plv);
        if outcome.exited {
            break Stop::Exit(outcome.value as i32);
        }
        context.pc += 4;
        context.regs[4] = outcome.value as usize;
    };
    // Keep kernel diagnostics outside the guest's test output frame.
    if let Some(plv) = getpid_from_plv {
        crate::println!(
            "[la-firstcase] syscall=getpid from_plv={} pid={}",
            plv,
            process.pid
        );
    }
    stop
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
    process: ProcessIdentity,
    getpid_from_plv: &mut Option<usize>,
) -> TrapResult {
    let plv = trap.plv;
    let value = match context.regs[11] {
        64 => sys_write(context.regs[4], context.regs[5], context.regs[6], plv),
        93 | 94 => {
            // Linux exposes the low eight bits as the normal exit status.
            let status = (context.regs[4] & 0xff) as i32;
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
        #[cfg(feature = "la-suite")]
        160 => {
            let name = crate::linux_process_abi::utsname(b"loongarch64");
            <UserMemory as crate::vfs::User>::store(context.regs[4], &name)
                .map_or_else(|error| error, |()| 0)
        }
        #[cfg(feature = "la-suite")]
        169 => crate::linux_time_abi::gettimeofday(
            [context.regs[4], context.regs[5], context.regs[6]],
            crate::la::rtc::unix_nanoseconds,
            <UserMemory as crate::vfs::User>::store,
        ),
        172 => {
            *getpid_from_plv = Some(plv);
            process.pid as isize
        }
        173 => process.parent_pid as isize,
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
    fn chunk(ptr: usize, write: bool) -> Option<(*mut u8, usize)> {
        for (base, backing) in [
            (IMAGE_BASE, addr_of_mut!(IMAGE)),
            (STACK_BASE, addr_of_mut!(STACK)),
        ] {
            if let Some(offset) = ptr.checked_sub(base)
                && offset < USER_REGION_BYTES
            {
                // SAFETY: image and stack each occupy one contiguous allocation.
                return Some((
                    unsafe { backing.cast::<u8>().add(offset) },
                    USER_REGION_BYTES - offset,
                ));
            }
        }
        suite_vm::chunk(ptr, write)
    }

    fn walk(
        ptr: usize,
        len: usize,
        write: bool,
        mut visit: impl FnMut(*mut u8, usize, usize),
    ) -> bool {
        if ptr.checked_add(len).is_none() {
            return false;
        }
        let mut done = 0;
        while done < len {
            let Some((physical, available)) = Self::chunk(ptr + done, write) else {
                return false;
            };
            let count = available.min(len - done);
            visit(physical, done, count);
            done += count;
        }
        true
    }
}

#[cfg(feature = "la-suite")]
impl crate::vfs::User for UserMemory {
    fn check(address: usize, len: usize, write: bool) -> bool {
        Self::walk(address, len, write, |_, _, _| {})
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        if !Self::check(address, output.len(), false) {
            return Err(-14);
        }
        Self::walk(address, output.len(), false, |source, offset, len| {
            // SAFETY: complete user range was validated and PLV3 is stopped.
            unsafe { source.copy_to_nonoverlapping(output.as_mut_ptr().add(offset), len) };
        });
        Ok(())
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        if !Self::check(address, input.len(), true) {
            return Err(-14);
        }
        Self::walk(address, input.len(), true, |target, offset, len| {
            // SAFETY: check verified writable backing for all bytes before the first store.
            unsafe {
                input
                    .as_ptr()
                    .add(offset)
                    .copy_to_nonoverlapping(target, len)
            };
        });
        Ok(())
    }

    fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
        for i in 0..output.len() {
            let (source, _) =
                Self::chunk(address.checked_add(i).ok_or(-14isize)?, false).ok_or(-14isize)?;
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
