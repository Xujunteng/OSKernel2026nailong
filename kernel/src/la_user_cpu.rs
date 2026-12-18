//! Connect the serial disk runner to the shared LoongArch 4 KiB user mappings
//! and synchronous trap entry. The ELF loader and syscall policy stay here.
use crate::la::mm::{AddressSpace, PAGE_SIZE, Table};
use crate::la::trap::{self, Context, Trap};
use crate::la_user_elf::{
    self, IMAGE_BYTES, ImageMapping, MAX_IMAGE_SEGMENTS, STACK_BASE, STACK_BYTES,
};
use crate::platform;
use core::ptr::{NonNull, addr_of, addr_of_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(feature = "la-suite")]
#[path = "la_suite_image_pool.rs"]
pub(crate) mod image_pool;
#[cfg(feature = "la-suite")]
pub(crate) use image_pool::PROCESSES as SUITE_PROCESSES;
#[cfg(feature = "la-suite")]
#[path = "la_suite_process.rs"]
mod suite_process;
#[cfg(feature = "la-suite")]
pub(crate) use suite_process::TASKS as SUITE_TASKS;

#[cfg(feature = "la-suite")]
pub(crate) unsafe fn init_image_pool(dtb: usize) {
    unsafe { image_pool::init(dtb) };
}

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
    // Identifies the immutable main image at the start of elf_buffer.
    pub cached_exec: Option<(u32, usize)>,
    // Multi-slot cache of read-only EXT4 binaries packed in elf_buffer[0..used].
    pub exec_cache: crate::linux_exec::ExecBufferCache,
    pub user_timeout_ms: usize,
    #[cfg(feature = "ltp-target-timeout")]
    pub target_seconds: u64,
}

#[cfg(feature = "la-suite")]
impl SuiteFiles<'_, '_> {
    fn load_program(
        &mut self,
        offset: usize,
        size: usize,
        scratch_offset: usize,
        interpreter: &mut Option<crate::vfs::ExecIdentity>,
        loader_key: &mut Option<(u32, usize)>,
    ) -> Result<la_user_elf::Program<'_>, isize> {
        let (prefix, scratch) = self.elf_buffer.split_at_mut(scratch_offset);
        let main = &prefix[offset..offset + size];
        la_user_elf::Program::load(main, |path| {
            let (size, id) = self.descriptors.load_exec_at(
                self.disk,
                crate::linux_exec::CWD,
                path,
                scratch,
                loader_key,
            )?;
            *interpreter = Some(id);
            Ok(&scratch[..size])
        })
    }
}

// The freestanding byte-copy fallback is costly on full pages. Callers
// supply disjoint aligned RAM pages and stop user execution during the copy.
#[cfg(feature = "la-suite")]
unsafe fn copy_private_page(source: *const u8, target: *mut u8) {
    debug_assert!(source.cast::<u64>().is_aligned() && target.cast::<u64>().is_aligned());
    // Copy a cache line per outer iteration on aligned full pages.
    for first in (0..PAGE_SIZE / 8).step_by(8) {
        for i in first..first + 8 {
            // SAFETY: both full pages are pinned, aligned and non-overlapping.
            // Keep the word stores explicit so this cannot turn back into memcpy.
            unsafe {
                target
                    .cast::<u64>()
                    .add(i)
                    .write_volatile(source.cast::<u64>().add(i).read());
            }
        }
    }
}

// The same aligned word copy also accelerates aligned sub-page transfers
// (such as 1 KiB iozone/dio_sparse blocks) on freestanding loongarch64.
/// # Safety
/// The two ranges must be disjoint, valid for len bytes and stable throughout.
#[cfg(feature = "la-suite")]
unsafe fn copy_user_bytes(src: *const u8, dst: *mut u8, len: usize) {
    if len == PAGE_SIZE && src.cast::<u64>().is_aligned() && dst.cast::<u64>().is_aligned() {
        // SAFETY: the disjoint ranges are complete word-aligned pages.
        unsafe { copy_private_page(src, dst) };
    } else if len >= 64 && src.cast::<u64>().is_aligned() && dst.cast::<u64>().is_aligned() {
        let words = len / 8;
        let mut i = 0;
        let src_w = src.cast::<u64>();
        let dst_w = dst.cast::<u64>();
        while i + 8 <= words {
            for j in i..i + 8 {
                // SAFETY: aligned disjoint word range within validated buffers.
                unsafe { dst_w.add(j).write_volatile(src_w.add(j).read()) };
            }
            i += 8;
        }
        while i < words {
            // SAFETY: remaining aligned words within validated buffers.
            unsafe { dst_w.add(i).write_volatile(src_w.add(i).read()) };
            i += 1;
        }
        let rem = len & 7;
        if rem != 0 {
            // SAFETY: trailing bytes within validated buffers.
            unsafe {
                src.add(words * 8)
                    .copy_to_nonoverlapping(dst.add(words * 8), rem)
            };
        }
    } else {
        // SAFETY: byte alignment suffices for the caller's valid ranges.
        unsafe { src.copy_to_nonoverlapping(dst, len) };
    }
}

/// Zero a validated writable user range using 64-bit stores on aligned spans.
/// # Safety
/// `dst..dst+len` must be valid writable memory while PLV3 is stopped.
#[cfg(feature = "la-suite")]
unsafe fn zero_user_bytes(dst: *mut u8, len: usize) {
    if len >= 64 && dst.cast::<u64>().is_aligned() {
        let words = len / 8;
        let dst_w = dst.cast::<u64>();
        let mut i = 0;
        while i + 8 <= words {
            for j in i..i + 8 {
                // SAFETY: aligned writable word range within validated buffer.
                unsafe { dst_w.add(j).write_volatile(0) };
            }
            i += 8;
        }
        while i < words {
            // SAFETY: remaining aligned words within validated buffer.
            unsafe { dst_w.add(i).write_volatile(0) };
            i += 1;
        }
        let rem = len & 7;
        if rem != 0 {
            // SAFETY: trailing bytes within validated buffer.
            unsafe { core::ptr::write_bytes(dst.add(words * 8), 0, rem) };
        }
    } else {
        // SAFETY: validated writable user range.
        unsafe { core::ptr::write_bytes(dst, 0, len) };
    }
}

#[repr(C, align(4096))]
struct PrivateBacking {
    image: [u8; IMAGE_BYTES],
    stack: [u8; STACK_BYTES],
    flags: [u8; PRIVATE_PAGES],
}

impl PrivateBacking {
    const EMPTY: Self = Self {
        image: [0; IMAGE_BYTES],
        stack: [0; STACK_BYTES],
        flags: [0; PRIVATE_PAGES],
    };
}

const _: () = assert!(
    STACK_BYTES.is_multiple_of(PAGE_SIZE)
        && IMAGE_BYTES.is_multiple_of(PAGE_SIZE)
        && IMAGE_BYTES <= 1 << 30
);
static mut ROOT_BACKING: PrivateBacking = PrivateBacking::EMPTY;
#[cfg(feature = "la-suite")]
static ACTIVE_GROUP: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "la-suite")]
fn active_view() -> image_pool::View {
    image_pool::view(ACTIVE_GROUP.load(Ordering::Relaxed))
}

#[cfg(not(feature = "la-suite"))]
struct View {
    image: *mut u8,
    stack: *mut [u8; STACK_BYTES],
    flags: *mut [u8; PRIVATE_PAGES],
}
#[cfg(not(feature = "la-suite"))]
fn active_view() -> View {
    let base = addr_of_mut!(ROOT_BACKING);
    unsafe {
        View {
            image: addr_of_mut!((*base).image).cast(),
            stack: addr_of_mut!((*base).stack),
            flags: addr_of_mut!((*base).flags),
        }
    }
}

// A segment starting on the last page of a leaf table can span one extra
// 2 MiB leaf. Each segment also spans at most two 1 GiB directories. Add
// the root, low directory, stack leaf and VM leaf for the fixed low mappings.
const LEAF_TABLES_PER_SEGMENT: usize = IMAGE_BYTES.div_ceil(2 << 20) + 1;
// High anonymous mappings can fault back from the logical VM. Keep a
// directory per GiB but bound the number of resident hardware leaf tables.
#[cfg(feature = "la-suite")]
const RESERVATION_TABLES: usize =
    crate::linux_vm::RESERVATION_BYTES.div_ceil(1 << 30) + crate::la::mm::SPARSE_LEAVES;
#[cfg(not(feature = "la-suite"))]
const RESERVATION_TABLES: usize = 0;
const TABLE_COUNT: usize = 4
    + RESERVATION_TABLES
    + crate::la_user_elf::VM_BYTES.div_ceil(2 << 20)
    + (2 + LEAF_TABLES_PER_SEGMENT) * MAX_IMAGE_SEGMENTS;
static mut TABLES: [Table; TABLE_COUNT] = [const { Table::EMPTY }; TABLE_COUNT];
static mut CURRENT_MAPPING: ImageMapping = ImageMapping::EMPTY;
// ELF PF_R/PF_W/PF_X per packed image or stack page.
const STACK_RESIDENT: u8 = 1 << 3;
const PRIVATE_PAGES: usize = (IMAGE_BYTES + STACK_BYTES) / PAGE_SIZE;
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
    started_at: u64,
}

#[cfg(feature = "la-suite")]
impl SuiteSupervisor {
    pub fn new() -> Self {
        Self {
            pid: 1,
            next_child: 2,
            started_at: crate::la::constant_clock::ticks(),
        }
    }

    pub fn run_child(
        &mut self,
        elf_size: usize,
        path: &str,
        args: &[&str],
        filesystem: &mut SuiteFiles<'_, '_>,
    ) -> Result<Stop, &'static str> {
        if self.next_child >= crate::vfs::PROC_PID_MAX {
            return Err("LoongArch suite PID limit reached");
        }
        filesystem.descriptors.proc_supervisor(
            self.pid,
            crate::linux_times::clock_ticks(
                self.started_at,
                crate::la::constant_clock::frequency().ok_or("invalid LoongArch constant clock")?,
            ),
        );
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
    #[cfg(feature = "la-suite")]
    let identity = filesystem
        .descriptors
        .exec_identity(filesystem.disk, path)
        .map_err(|_| "cannot resolve executable inode")?;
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
    ACTIVE_GROUP.store(0, Ordering::Relaxed);
    // SAFETY: run owns these pages until the first ERTN. After that a single
    // user runs and Rust accesses them only during a synchronous system call.
    #[cfg(feature = "la-suite")]
    let mut interpreter = None;
    #[cfg(feature = "la-suite")]
    let user = filesystem
        .load_program(
            0,
            elf_size,
            (elf_size + 15) & !15,
            &mut interpreter,
            &mut None,
        )
        .map_err(|err| match err {
            -2 => "ELF interpreter not found",
            -80 => "invalid ELF interpreter",
            _ => "cannot load LoongArch executable",
        })
        .and_then(|program| {
            // SAFETY: the sole hart owns the image and stack until entering PLV3.
            unsafe {
                program.start(
                    path,
                    args,
                    &mut *(active_view().image.cast::<[u8; IMAGE_BYTES]>()),
                    &mut *active_view().stack,
                    PAGE_SIZE,
                )
            }
        });
    #[cfg(not(feature = "la-suite"))]
    let user = unsafe {
        la_user_elf::prepare(
            elf,
            path,
            args,
            &mut *(active_view().image.cast::<[u8; IMAGE_BYTES]>()),
            &mut *active_view().stack,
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
    #[cfg(feature = "la-suite")]
    space.reserve_sparse(
        crate::linux_vm::RESERVATION_START,
        crate::linux_vm::RESERVATION_BYTES,
    );
    #[cfg(feature = "la-suite")]
    image_pool::seed(filesystem.cached_exec, &user.mapping);
    activate_image(&mut space, user.mapping, Some(user.sp));
    let context = Context::new(user.entry, user.sp);
    #[cfg(feature = "la-suite")]
    let stop = {
        crate::suite::reportln!(
            "[c-suite] launch pid={} parent={} path={}",
            pid,
            process.parent_pid,
            path
        );
        filesystem
            .descriptors
            .set_exec_identity(identity, interpreter);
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

/// Install hardware permissions for the selected private backing.
/// Call only when PLV3 is stopped. The process switch then reinstalls that
/// slot's brk/mmap leaves before it can reenter user mode.
fn activate_image(space: &mut AddressSpace<'_>, mapping: ImageMapping, initial_sp: Option<usize>) {
    // SAFETY: only this hart owns the active slot and PLV3 has stopped.
    #[cfg(feature = "la-suite")]
    if initial_sp.is_some() {
        image_pool::forget_copy();
    }
    let backing = active_view();
    let flags = unsafe { &mut *backing.flags };
    if let Some(sp) = initial_sp {
        #[cfg(feature = "la-suite")]
        suite_vm::start_image(&mapping);
        for segment in mapping.segments() {
            let first = segment.offset / PAGE_SIZE;
            let pages = (segment.end - segment.start) / PAGE_SIZE;
            flags[first..first + pages].fill(segment.flags as u8);
        }
        let stack = &mut flags[IMAGE_BYTES / PAGE_SIZE..][..mapping.stack_bytes / PAGE_SIZE];
        let (untouched, initial) =
            stack.split_at_mut(la_user_elf::initial_stack_offset(sp) / PAGE_SIZE);
        untouched.fill(6); // PF_R | PF_W
        initial.fill(6 | STACK_RESIDENT);
    }
    space.clear();
    #[cfg(feature = "la-suite")]
    suite_process::map_sigreturn(space);
    for segment in mapping.segments() {
        let first = segment.offset / PAGE_SIZE;
        let pages = (segment.end - segment.start) / PAGE_SIZE;
        // SAFETY: the loader packs each validated page-aligned segment into
        // one contiguous extent owned by the stopped group.
        unsafe {
            #[cfg(feature = "la-suite")]
            let base = NonNull::new(backing.image_at(segment.offset)).unwrap();
            #[cfg(not(feature = "la-suite"))]
            let base = NonNull::new(backing.image.add(segment.offset)).unwrap();
            space.map_image_pages(segment.start, base, &flags[first..first + pages])
        }
        .expect("validated LA image mapping");
    }
    let stack_flags = &flags[IMAGE_BYTES / PAGE_SIZE..][..mapping.stack_bytes / PAGE_SIZE];
    for (i, &access) in stack_flags.iter().enumerate() {
        if access & STACK_RESIDENT != 0 {
            let offset = i * PAGE_SIZE;
            // SAFETY: the stopped group owns this initialized stack page.
            let page = unsafe { backing.stack.cast::<u8>().add(offset) };
            map_stack_page(space, STACK_BASE + offset, page, access);
        }
    }
    // SAFETY: the active image and its permission view switch together on
    // the only hart, and user_chunk borrows the layout only during a syscall.
    unsafe { addr_of_mut!(CURRENT_MAPPING).write(mapping) };
}

fn map_stack_page(space: &mut AddressSpace<'_>, va: usize, page: *mut u8, flags: u8) {
    // SAFETY: callers select an aligned reserved stack page owned by the
    // stopped group and have initialized all its bytes before publishing it.
    unsafe {
        space.map_user_access(
            va,
            NonNull::new(page).unwrap(),
            flags & 4 != 0,
            flags & 2 != 0,
            flags & 1 != 0,
        )
    }
    .expect("LA user stack mapping");
}

#[cfg(feature = "la-suite")]
fn stack_contains(address: usize) -> bool {
    // SAFETY: only the boot hart can change the active mapping, with PLV3 stopped.
    (STACK_BASE..STACK_BASE + unsafe { (*addr_of!(CURRENT_MAPPING)).stack_bytes })
        .contains(&address)
}

#[cfg(feature = "la-suite")]
fn populate_stack_page(page: *mut u8, flags: &mut u8) {
    if *flags & STACK_RESIDENT == 0 {
        // SAFETY: this group's reservation covers the whole page. PLV3
        // is stopped and no contents from a previous group may be exposed.
        unsafe { page.write_bytes(0, PAGE_SIZE) };
        *flags |= STACK_RESIDENT;
    }
}

#[cfg(feature = "la-suite")]
fn stack_access(va: usize) -> Option<u8> {
    if !stack_contains(va) {
        return None;
    }
    let backing = active_view();
    let index = (IMAGE_BYTES + va - STACK_BASE) / PAGE_SIZE;
    // SAFETY: va lies inside the active group's stack on the only hart.
    Some(unsafe { (*backing.flags)[index] } & 7)
}

#[cfg(feature = "la-suite")]
fn install_stack_leaf(va: usize, access: u8, space: &mut AddressSpace<'_>) -> bool {
    if !stack_access(va).is_some_and(|flags| flags & access != 0) || space.contains_user_page(va) {
        return false;
    }
    let backing = active_view();
    let offset = va - STACK_BASE;
    // SAFETY: the validated offset lies inside the active group's reservation.
    let flags = unsafe { &mut (*backing.flags)[(IMAGE_BYTES + offset) / PAGE_SIZE] };
    let page = unsafe { backing.stack.cast::<u8>().add(offset) };
    populate_stack_page(page, flags);
    map_stack_page(space, va, page, *flags);
    true
}

#[cfg(feature = "la-suite")]
fn resolve_stack_fault(address: usize, ecode: usize, space: &mut AddressSpace<'_>) -> bool {
    let required = match ecode {
        1 => 4, // page invalid on load
        2 => 2, // page invalid on store
        3 => 1, // page invalid on instruction fetch
        _ => return false,
    };
    install_stack_leaf(address & !(PAGE_SIZE - 1), required, space)
}

#[cfg(feature = "la-suite")]
fn discard_stack(
    range: core::ops::Range<usize>,
    space: &mut AddressSpace<'_>,
) -> Result<(), isize> {
    if !stack_contains(range.start) || !stack_contains(range.end - 1) {
        return Err(-22); // No reload source for ELF image pages.
    }
    image_pool::forget_copy();
    space.unmap_user_range(range.clone());
    let backing = active_view();
    for va in range.step_by(PAGE_SIZE) {
        let index = (IMAGE_BYTES + va - STACK_BASE) / PAGE_SIZE;
        // SAFETY: the range is wholly in this stopped group's stack. Both
        // user access and kernel copies zero the page on its next use.
        unsafe { (*backing.flags)[index] &= !STACK_RESIDENT };
    }
    Ok(())
}

/// Return None when the address belongs to the brk/mmap backend.
#[cfg(feature = "la-suite")]
fn mprotect_image(
    addr: usize,
    len: usize,
    prot: usize,
    space: &mut AddressSpace<'_>,
) -> Option<isize> {
    let range = match crate::linux_vm::protect_range(addr, len, prot) {
        Ok(range) => range,
        Err(errno) => return Some(errno),
    };
    if range.is_empty() {
        return Some(0);
    }
    // SAFETY: these views belong to the stopped task on the sole hart.
    let mapping = unsafe { &*addr_of!(CURRENT_MAPPING) };
    mapping.private_offset(addr)?;
    image_pool::forget_copy();
    if range
        .clone()
        .step_by(PAGE_SIZE)
        .any(|va| mapping.private_offset(va).is_none())
    {
        return Some(-12); // ENOMEM, including holes between PT_LOAD segments.
    }
    let backing = active_view();
    let flags = unsafe { &mut *backing.flags };
    let (read, write, exec) = (prot & 1 != 0, prot & 2 != 0, prot & 4 != 0);
    if write
        && backing.shared.len != 0
        && range.clone().step_by(PAGE_SIZE).any(|va| {
            backing
                .shared
                .range()
                .contains(&mapping.private_offset(va).unwrap())
        })
    {
        image_pool::detach(ACTIVE_GROUP.load(Ordering::Relaxed));
        let offset = backing.shared.offset;
        let segment = mapping
            .segments()
            .iter()
            .find(|segment| segment.offset == offset)
            .expect("shared segment must belong to the active mapping");
        for va in (segment.start..segment.end).step_by(PAGE_SIZE) {
            space.unmap_user(va).expect("shared text");
        }
        // SAFETY: the entire private segment was populated above. Retain
        // per-page permissions until the requested subrange is updated.
        unsafe {
            space.map_image_pages(
                segment.start,
                NonNull::new(backing.image.add(offset)).unwrap(),
                &flags[offset / PAGE_SIZE..][..backing.shared.len / PAGE_SIZE],
            )
        }
        .expect("replace text in existing tables");
    }
    let access = (u8::from(read) << 2) | (u8::from(write) << 1) | u8::from(exec);
    for va in range.step_by(PAGE_SIZE) {
        let offset = mapping.private_offset(va).unwrap();
        // Untouched stack pages have permissions even before a leaf exists.
        if space.contains_user_page(va) {
            space
                .protect_user(va, read, write, exec)
                .expect("active private page");
        }
        let flags = &mut flags[offset / PAGE_SIZE];
        *flags = (*flags & STACK_RESIDENT) | access;
    }
    Some(0)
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

// On the boot hart, suite_process supplies the calling thread group's limit
// before dispatching syscalls through the shared VFS and socket adapters.
#[cfg(feature = "la-suite")]
static ACTIVE_FSIZE_LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

#[cfg(feature = "la-suite")]
static ACTIVE_NOFILE_LIMIT: AtomicUsize = AtomicUsize::new(crate::vfs::MAX_FDS);

#[cfg(feature = "la-suite")]
impl UserMemory {
    // Return the byte length before NUL. Only paths require UTF-8.
    fn read_c_string(address: usize, output: &mut [u8]) -> Result<usize, isize> {
        let mut written = 0;
        while written < output.len() {
            let cur = address.checked_add(written).ok_or(-14isize)?;
            let (source, available) = user_chunk(cur, false).ok_or(-14isize)?;
            let step = available.min(output.len() - written);
            // SAFETY: synchronous trap and the chunk within this single page is mapped readable.
            let slice = unsafe { core::slice::from_raw_parts(source, step) };
            if let Some(nul) = slice.iter().position(|&b| b == 0) {
                output[written..written + nul].copy_from_slice(&slice[..nul]);
                return Ok(written + nul);
            }
            output[written..written + step].copy_from_slice(slice);
            written += step;
        }
        Err(-36)
    }

    fn set_file_limits(limit: usize, fsize: usize) {
        ACTIVE_FSIZE_LIMIT.store(fsize, Ordering::Relaxed);
        ACTIVE_NOFILE_LIMIT.store(limit, Ordering::Relaxed);
    }
}

/// Translate exactly the pages exposed to the active user process. Apply the
/// same ELF read/write permission bits as the hardware leaves above.
fn user_chunk(ptr: usize, write: bool) -> Option<(*mut u8, usize)> {
    // SAFETY: while this function runs the sole hart cannot switch mappings.
    let mapping = unsafe { &*addr_of!(CURRENT_MAPPING) };
    if let Some(offset) = mapping.private_offset(ptr) {
        let required = if write { 2 } else { 4 };
        // SAFETY: synchronous syscall on the sole hart. The loader and
        // mprotect update these permission bits together with the hardware.
        let backing = active_view();
        if unsafe { (*backing.flags)[offset / PAGE_SIZE] } & required == 0 {
            return None;
        }
        let physical = if offset < IMAGE_BYTES {
            #[cfg(feature = "la-suite")]
            {
                backing.image_at(offset)
            }
            #[cfg(not(feature = "la-suite"))]
            unsafe {
                backing.image.add(offset)
            }
        } else {
            let stack_offset = offset - IMAGE_BYTES;
            #[cfg(feature = "la-suite")]
            {
                let page = unsafe {
                    backing
                        .stack
                        .cast::<u8>()
                        .add(stack_offset & !(PAGE_SIZE - 1))
                };
                let flags = unsafe { &mut (*backing.flags)[offset / PAGE_SIZE] };
                populate_stack_page(page, flags);
            }
            unsafe { backing.stack.cast::<u8>().add(stack_offset) }
        };
        return Some((physical, PAGE_SIZE - offset % PAGE_SIZE));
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
static VFS_REALTIME_BASE_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "la-suite")]
static VFS_REALTIME_BASE_TICKS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "la-suite")]
static VFS_REALTIME_LAST_NS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "la-suite")]
static VFS_REALTIME_HZ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "la-suite")]
fn vfs_realtime_ns() -> Option<u64> {
    let mut hz = VFS_REALTIME_HZ.load(Ordering::Relaxed);
    if hz == 0 {
        hz = crate::la::constant_clock::frequency().unwrap_or(u64::MAX);
        VFS_REALTIME_HZ.store(hz, Ordering::Relaxed);
    }
    if hz == u64::MAX {
        return crate::la::rtc::unix_nanoseconds();
    }
    let now_ticks = crate::la::constant_clock::ticks();
    let base_ns = VFS_REALTIME_BASE_NS.load(Ordering::Relaxed);
    let base_ticks = VFS_REALTIME_BASE_TICKS.load(Ordering::Relaxed);
    let resync = (hz / 20).max(1);
    if base_ns != 0 && now_ticks >= base_ticks && now_ticks - base_ticks < resync {
        let delta_ns =
            ((u128::from(now_ticks - base_ticks) * 1_000_000_000) / u128::from(hz)) as u64;
        let est = base_ns.saturating_add(delta_ns);
        let last = VFS_REALTIME_LAST_NS.load(Ordering::Relaxed);
        let ns = est.max(last);
        VFS_REALTIME_LAST_NS.store(ns, Ordering::Relaxed);
        return Some(ns);
    }
    let sampled = crate::la::rtc::unix_nanoseconds()?;
    let last = VFS_REALTIME_LAST_NS.load(Ordering::Relaxed);
    let ns = sampled.max(last);
    VFS_REALTIME_BASE_NS.store(ns, Ordering::Relaxed);
    VFS_REALTIME_BASE_TICKS.store(now_ticks, Ordering::Relaxed);
    VFS_REALTIME_LAST_NS.store(ns, Ordering::Relaxed);
    Some(ns)
}

#[cfg(feature = "la-suite")]
impl crate::vfs::User for UserMemory {
    fn independent_ram_buffer(ptr: usize, len: usize, _store: bool) -> bool {
        suite_vm::independent_ram_buffer(ptr, len)
    }

    fn fsize_limit() -> usize {
        ACTIVE_FSIZE_LIMIT.load(Ordering::Relaxed)
    }

    fn nofile_limit() -> usize {
        ACTIVE_NOFILE_LIMIT.load(Ordering::Relaxed)
    }

    fn check(address: usize, len: usize, write: bool) -> bool {
        walk_user(address, len, write, |_, _, _| {})
    }

    fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
        if !output.is_empty() && output.len() <= PAGE_SIZE - address % PAGE_SIZE {
            // A single translation validates the entire copy, including permissions.
            let (page, _) = user_chunk(address, false).ok_or(-14isize)?;
            // SAFETY: the stopped task and disjoint kernel buffer cover this page fragment.
            unsafe { copy_user_bytes(page, output.as_mut_ptr(), output.len()) };
            return Ok(());
        }
        let len = output.len();
        if len == 0 {
            return Ok(());
        }
        address.checked_add(len).ok_or(-14isize)?;
        let (first_src, first_avail) = user_chunk(address, false).ok_or(-14isize)?;
        if first_avail >= len {
            // SAFETY: single validated readable user page while PLV3 is stopped.
            unsafe { first_src.copy_to_nonoverlapping(output.as_mut_ptr(), len) };
            return Ok(());
        }
        const STACK_CHUNKS: usize = 32;
        let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
        chunks[0] = (first_src, first_avail);
        let mut count = 1;
        let mut done = first_avail;
        while done < len && count < STACK_CHUNKS {
            let (src, avail) = user_chunk(address + done, false).ok_or(-14isize)?;
            let step = avail.min(len - done);
            chunks[count] = (src, step);
            count += 1;
            done += step;
        }
        if done < len && !Self::check(address + done, len - done, false) {
            return Err(-14);
        }
        let mut out_off = 0;
        for &(src, step) in &chunks[..count] {
            // SAFETY: complete user range was validated and PLV3 is stopped.
            unsafe { copy_user_bytes(src, output.as_mut_ptr().add(out_off), step) };
            out_off += step;
        }
        if done < len {
            walk_user(address + done, len - done, false, |source, offset, n| {
                // SAFETY: remaining pages were validated above while PLV3 is stopped.
                unsafe { copy_user_bytes(source, output.as_mut_ptr().add(done + offset), n) };
            });
        }
        Ok(())
    }

    fn store(address: usize, input: &[u8]) -> Result<(), isize> {
        if !input.is_empty() && input.len() <= PAGE_SIZE - address % PAGE_SIZE {
            // A single translation validates the entire copy, including permissions.
            let (page, _) = user_chunk(address, true).ok_or(-14isize)?;
            // SAFETY: the stopped task and disjoint kernel buffer cover this page fragment.
            unsafe { copy_user_bytes(input.as_ptr(), page, input.len()) };
            return Ok(());
        }
        let len = input.len();
        if len == 0 {
            return Ok(());
        }
        address.checked_add(len).ok_or(-14isize)?;
        let (first_dst, first_avail) = user_chunk(address, true).ok_or(-14isize)?;
        if first_avail >= len {
            // SAFETY: single validated writable user page while PLV3 is stopped.
            unsafe { copy_user_bytes(input.as_ptr(), first_dst, len) };
            return Ok(());
        }
        const STACK_CHUNKS: usize = 32;
        let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
        chunks[0] = (first_dst, first_avail);
        let mut count = 1;
        let mut done = first_avail;
        while done < len && count < STACK_CHUNKS {
            let (dst, avail) = user_chunk(address + done, true).ok_or(-14isize)?;
            let step = avail.min(len - done);
            chunks[count] = (dst, step);
            count += 1;
            done += step;
        }
        if done < len && !Self::check(address + done, len - done, true) {
            return Err(-14);
        }
        let mut in_off = 0;
        for &(dst, step) in &chunks[..count] {
            // SAFETY: complete user range was validated writable before the first store.
            unsafe { copy_user_bytes(input.as_ptr().add(in_off), dst, step) };
            in_off += step;
        }
        if done < len {
            walk_user(address + done, len - done, true, |target, offset, n| {
                // SAFETY: remaining pages were validated writable above while PLV3 is stopped.
                unsafe { copy_user_bytes(input.as_ptr().add(done + offset), target, n) };
            });
        }
        Ok(())
    }

    fn zero_user(address: usize, len: usize) -> Result<(), isize> {
        if len == 0 {
            return Ok(());
        }
        if len <= PAGE_SIZE - address % PAGE_SIZE {
            let (page, _) = user_chunk(address, true).ok_or(-14isize)?;
            // SAFETY: single validated writable user page while PLV3 is stopped.
            unsafe { zero_user_bytes(page, len) };
            return Ok(());
        }
        address.checked_add(len).ok_or(-14isize)?;
        const STACK_CHUNKS: usize = 32;
        let mut chunks = [(core::ptr::null_mut::<u8>(), 0usize); STACK_CHUNKS];
        let mut count = 0;
        let mut done = 0;
        while done < len && count < STACK_CHUNKS {
            let (dst, avail) = user_chunk(address + done, true).ok_or(-14isize)?;
            let step = avail.min(len - done);
            chunks[count] = (dst, step);
            count += 1;
            done += step;
        }
        if done < len && !Self::check(address + done, len - done, true) {
            return Err(-14);
        }
        for &(dst, step) in &chunks[..count] {
            // SAFETY: complete user range was validated writable before zeroing.
            unsafe { zero_user_bytes(dst, step) };
        }
        if done < len {
            walk_user(address + done, len - done, true, |target, _, n| {
                // SAFETY: remaining pages were validated writable above while PLV3 is stopped.
                unsafe { zero_user_bytes(target, n) };
            });
        }
        Ok(())
    }

    fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
        let len = Self::read_c_string(address, output)?;
        core::str::from_utf8(&output[..len]).map_err(|_| -22)
    }

    fn realtime() -> Option<(i64, u32)> {
        let now = vfs_realtime_ns()?;
        Some(((now / 1_000_000_000) as i64, (now % 1_000_000_000) as u32))
    }

    fn console_write(bytes: &[u8]) {
        for &byte in bytes {
            platform::console_putchar(byte);
        }
    }
}
