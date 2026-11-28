//! Connect the serial disk runner to the shared LoongArch 4 KiB user mappings
//! and synchronous trap entry. The ELF loader and syscall policy stay here.
use crate::la::mm::{AddressSpace, PAGE_SIZE, Table};
use crate::la::trap::{self, Context, Trap};
use crate::la_user_elf::{
    self, IMAGE_BYTES, ImageMapping, MAX_IMAGE_SEGMENTS, STACK_BASE, USER_REGION_BYTES,
};
use crate::platform;
use core::ptr::{NonNull, addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(feature = "la-suite")]
#[path = "la_suite_process.rs"]
mod suite_process;
#[cfg(feature = "la-suite")]
#[path = "la_suite_vm.rs"]
pub(crate) mod suite_vm;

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
struct UserPages<const N: usize>([u8; N]);

const _: () = assert!(
    USER_REGION_BYTES.is_multiple_of(PAGE_SIZE)
        && IMAGE_BYTES.is_multiple_of(PAGE_SIZE)
        && IMAGE_BYTES <= 2 << 20
);
static mut IMAGE: UserPages<IMAGE_BYTES> = UserPages([0; IMAGE_BYTES]);
static mut STACK: UserPages<USER_REGION_BYTES> = UserPages([0; USER_REGION_BYTES]);
// Each <=2 MiB load range touches at most two 1 GiB directories and two
// 2 MiB leaf tables. The root, low middle directory and two leaf tables
// for the disjoint stack and VM arena take four more.
const TABLE_COUNT: usize = 4 + 4 * MAX_IMAGE_SEGMENTS;
static mut TABLES: [Table; TABLE_COUNT] = [const { Table::EMPTY }; TABLE_COUNT];
static mut CURRENT_MAPPING: ImageMapping = ImageMapping::EMPTY;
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
        Ok(Stop::Fault) => -2,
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
        if self.next_child > crate::vfs::PROC_PID_MAX {
            return Err("LoongArch suite PID limit reached");
        }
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
    // SAFETY: the sole hart has stopped PLV3 and owns the page-table pool.
    let mut space =
        unsafe { AddressSpace::new(&mut *addr_of_mut!(TABLES)) }.expect("LA user tables");
    activate_image(&mut space, user.mapping);
    let context = Context::new(user.entry, user.sp);
    #[cfg(feature = "la-suite")]
    let stop = {
        crate::suite::reportln!(
            "[c-suite] launch pid={} parent={} path={}",
            pid,
            process.parent_pid,
            path
        );
        filesystem.descriptors.proc_exec(
            0,
            path,
            core::iter::once(path.as_bytes()).chain(args.iter().map(|arg| arg.as_bytes())),
        );
        suite_process::run(
            &mut space,
            context,
            user.mapping,
            process,
            next_pid,
            filesystem,
        )
    };
    #[cfg(not(feature = "la-suite"))]
    let stop = run_single(&space, context, process);
    ACTIVE_PID.store(0, Ordering::Release);
    Ok(stop)
}

/// Install the hardware permissions and the matching kernel-side copy view.
/// Call only when PLV3 is stopped. The process switch then reinstalls that
/// slot's brk/mmap leaves before it can reenter user mode.
fn activate_image(space: &mut AddressSpace<'_>, mapping: ImageMapping) {
    space.clear();
    for segment in mapping.segments() {
        for va in (segment.start..segment.end).step_by(PAGE_SIZE) {
            let offset = segment.offset + (va - segment.start);
            // SAFETY: the loader packs page-aligned validated segments into
            // IMAGE. The sole stopped task owns the backing for this run.
            unsafe {
                let page = NonNull::new(addr_of_mut!(IMAGE.0).cast::<u8>().add(offset)).unwrap();
                space.map_user_access(
                    va,
                    page,
                    segment.flags & 4 != 0,
                    segment.flags & 2 != 0,
                    segment.flags & 1 != 0,
                )
            }
            .expect("validated LA image mapping");
        }
    }
    for offset in (0..USER_REGION_BYTES).step_by(PAGE_SIZE) {
        // SAFETY: STACK is static, page aligned and disjoint from the image.
        unsafe {
            let page = NonNull::new(addr_of_mut!(STACK.0).cast::<u8>().add(offset)).unwrap();
            space.map_user(STACK_BASE + offset, page, true, false)
        }
        .expect("LA user stack mapping");
    }
    // SAFETY: the active image and its permission view switch together on
    // the only hart, and user_chunk borrows the layout only during a syscall.
    unsafe { addr_of_mut!(CURRENT_MAPPING).write(mapping) };
}

#[cfg(not(feature = "la-suite"))]
fn run_single(space: &AddressSpace<'_>, mut context: Context, process: ProcessIdentity) -> Stop {
    let mut getpid_from_plv = None;
    let quantum = crate::la::constant_clock::frequency().map(|hz| (hz / 100).max(4) as usize);
    let stop = loop {
        // SAFETY: this hart exclusively owns the context and address space,
        // and the platform was initialized before dispatching disk programs.
        let event = unsafe { trap::resume_for(space, &mut context, quantum) };
        assert_eq!(event.plv, 3, "trap did not come from PLV3");
        if event.is_timer() {
            continue;
        }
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
    if !walk_user(ptr, len, false, |_, _, _| {}) {
        return -14;
    }
    if !WROTE.swap(true, Ordering::Relaxed) {
        crate::println!("[la-firstcase] syscall=write from_plv={}", previous_plv);
    }
    walk_user(ptr, len, false, |source, _, count| {
        // SAFETY: the entire range was checked while PLV3 was stopped.
        for &byte in unsafe { core::slice::from_raw_parts(source, count) } {
            platform::console_putchar(byte);
        }
    });
    len as isize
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
        116 => crate::la_syslog::syslog::<UserMemory>(
            context.regs[4] as i32,
            context.regs[5],
            context.regs[6] as i32,
            crate::la::mm::USER_END,
        ),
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

/// Translate exactly the pages exposed to the active user process. Apply the
/// same ELF read/write permission bits as the hardware leaves above.
fn user_chunk(ptr: usize, write: bool) -> Option<(*mut u8, usize)> {
    // SAFETY: while this function runs the sole hart cannot switch mappings.
    let mapping = unsafe { &*addr_of!(CURRENT_MAPPING) };
    for segment in mapping.segments() {
        if (segment.start..segment.end).contains(&ptr) {
            let required = if write { 2 } else { 4 };
            if segment.flags & required == 0 {
                return None;
            }
            let offset = segment.offset + (ptr - segment.start);
            // SAFETY: the loader checked every segment's full backing interval.
            return Some((
                unsafe { addr_of_mut!(IMAGE.0).cast::<u8>().add(offset) },
                segment.end - ptr,
            ));
        }
    }
    if let Some(offset) = ptr.checked_sub(STACK_BASE)
        && offset < USER_REGION_BYTES
    {
        // SAFETY: this offset falls within the contiguous user stack.
        return Some((
            unsafe { addr_of_mut!(STACK.0).cast::<u8>().add(offset) },
            USER_REGION_BYTES - offset,
        ));
    }
    #[cfg(feature = "la-suite")]
    return suite_vm::chunk(ptr, write);
    #[cfg(not(feature = "la-suite"))]
    None
}

fn walk_user(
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
        let Some((physical, available)) = user_chunk(ptr + done, write) else {
            return false;
        };
        let count = available.min(len - done);
        visit(physical, done, count);
        done += count;
    }
    true
}

#[cfg(feature = "la-suite")]
impl crate::vfs::User for UserMemory {
    fn check(address: usize, len: usize, write: bool) -> bool {
        walk_user(address, len, write, |_, _, _| {})
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        if !Self::check(address, output.len(), false) {
            return Err(-14);
        }
        walk_user(address, output.len(), false, |source, offset, len| {
            // SAFETY: complete user range was validated and PLV3 is stopped.
            unsafe { source.copy_to_nonoverlapping(output.as_mut_ptr().add(offset), len) };
        });
        Ok(())
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        if !Self::check(address, input.len(), true) {
            return Err(-14);
        }
        walk_user(address, input.len(), true, |target, offset, len| {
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
                user_chunk(address.checked_add(i).ok_or(-14isize)?, false).ok_or(-14isize)?;
            // SAFETY: synchronous trap and the single byte is mapped.
            let byte = unsafe { source.read() };
            if byte == 0 {
                return core::str::from_utf8(&output[..i]).map_err(|_| -22);
            }
            output[i] = byte;
        }
        Err(-36)
    }

    fn realtime() -> Option<(i64, u32)> {
        let now = crate::la::rtc::unix_nanoseconds()?;
        Some(((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32))
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            platform::console_putchar(byte);
        }
    }
}
