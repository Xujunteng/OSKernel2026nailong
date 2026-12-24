// SPDX-License-Identifier: GPL-3.0-only
//! Back resident process images with the QEMU virt high RAM bank when present.
use super::{
    IMAGE_BYTES, ImageMapping, PAGE_SIZE, PRIVATE_PAGES, PrivateBacking, ROOT_BACKING, STACK_BYTES,
    STACK_RESIDENT,
};
use core::ops::Range;
#[path = "la_fork_layout.rs"]
mod fork_layout;
use core::ptr::{addr_of_mut, slice_from_raw_parts_mut};
use fork_layout::Cluster;
#[path = "la_high_ram.rs"]
mod high_ram;
use high_ram::{START, USER_BYTES};

pub(crate) const PROCESSES: usize = 416;
const LOW_PROCESSES: usize = 8;
const MAX_PAGES: usize = USER_BYTES / PAGE_SIZE;
const BANK_BASE: usize = START + USER_BYTES;
pub(super) const EXTRA_ROOTS: usize = high_ram::BANK_LIMIT;
type Bank = [super::Table; super::TABLE_COUNT];
const BANK_BYTES: usize = size_of::<Bank>();
const _: () = assert!(BANK_BYTES > 0 && BANK_BYTES.is_multiple_of(PAGE_SIZE));
static BANKS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

pub(super) fn extra_roots() -> usize {
    BANKS.load(core::sync::atomic::Ordering::Relaxed)
}

/// # Safety
/// 单核下每个索引同时只允许一个页表描述符，直到该描述符失效且 PLV3 已停止。
pub(super) unsafe fn extra_root(index: usize) -> super::AddressSpace<'static> {
    assert!(index < extra_roots());
    let p = (BANK_BASE + index * BANK_BYTES) as *mut Bank;
    // SAFETY: init 只登记完整、已初始化且与进程池不相交的物理页表区。
    unsafe { super::AddressSpace::high_root(&mut *p) }
}

const MIN_POOL_BYTES: usize = (LOW_PROCESSES - 1) * IMAGE_BYTES;

#[derive(Clone, Copy)]
struct Extent {
    first: usize,
    image_pages: usize,
    stack_pages: usize,
    cluster: Option<Cluster>,
}

impl Extent {
    const EMPTY: Self = Self {
        first: 0,
        image_pages: 0,
        stack_pages: 0,
        cluster: None,
    };

    fn range(self) -> Range<usize> {
        self.first..self.first + self.image_pages + self.stack_pages - self.extra().len()
    }
    fn extra(self) -> Range<usize> {
        self.cluster.map_or(0..0, Cluster::pages)
    }
}

struct Pool {
    pages: usize,
    free: usize,
    // Images grow from the bottom; loan individual file pages from the top.
    file_end: usize,
    // All pages below this hint are allocated. A freed extent can move it back.
    first_free: usize,
    used: [u64; MAX_PAGES.div_ceil(64)],
    extents: [Extent; PROCESSES],
}

impl Pool {
    const EMPTY: Self = Self {
        pages: 0,
        free: 0,
        file_end: 0,
        first_free: 0,
        used: [0; MAX_PAGES.div_ceil(64)],
        extents: [Extent::EMPTY; PROCESSES],
    };

    fn mark(&mut self, pages: Range<usize>, used: bool) {
        if pages.is_empty() {
            return;
        }
        if used {
            self.free -= pages.len();
            if pages.contains(&self.first_free) {
                self.first_free = pages.end;
            }
        } else {
            self.first_free = self.first_free.min(pages.start);
            self.file_end = self.file_end.max(pages.end);
            self.free += pages.len();
        }
        for index in pages {
            let bit = 1 << (index % 64);
            let word = &mut self.used[index / 64];
            if used {
                *word |= bit;
            } else {
                *word &= !bit;
            }
        }
    }

    fn file_capacity(&self) -> usize {
        // Keep space for exec/fork even if RAM files consume the VFS budget.
        self.free.saturating_sub(MIN_POOL_BYTES / PAGE_SIZE)
    }

    fn lend_page(&mut self) -> Option<usize> {
        if self.file_capacity() == 0 {
            return None;
        }
        let i = (self.first_free..self.file_end)
            .rev()
            .find(|&i| self.used[i / 64] & (1 << (i % 64)) == 0)?;
        self.mark(i..i + 1, true);
        self.file_end = i;
        Some(START + i * PAGE_SIZE)
    }

    // Fork into a complete allocation before changing its physical order.
    // The upper run comes from the same bitmap as file-page loans. If it
    // is unavailable or fragmented, the original image remains usable.
    fn cluster(&mut self, group: usize, text: Segments) {
        let extent = self.extents[group];
        let range = extent.range();
        let holes = text.map(|seg| {
            let r = seg.range();
            r.start / PAGE_SIZE..r.end / PAGE_SIZE
        });
        let Some(plan) =
            Cluster::plan(extent.image_pages, extent.stack_pages, holes, self.file_end)
        else {
            return;
        };
        let high = plan.pages();
        if high.start < range.end
            || high
                .clone()
                .any(|p| self.used[p / 64] & (1 << (p % 64)) != 0)
        {
            return;
        }
        self.mark(range.end - high.len()..range.end, false);
        self.file_end = high.start;
        self.mark(high, true);
        self.extents[group].cluster = Some(plan);
    }

    fn reserve(&mut self, group: usize, mapping: &ImageMapping) -> Result<(), isize> {
        // ImageMapping packs the ELF segments on whole pages and rounds the
        // exec stack to pages, including when RLIMIT_STACK lowers its size.
        let image_pages = mapping.used_bytes() / PAGE_SIZE;
        let stack_pages = mapping.stack_bytes / PAGE_SIZE;
        let needed = image_pages + stack_pages;
        let old = self.extents[group].range();
        let extra = self.extents[group].extra();
        let first = if needed <= old.len() {
            self.mark(extra, false);
            self.mark(old.start + needed..old.end, false);
            old.start
        } else {
            // The ELF inputs and prepared stack live outside this pool. Its existing
            // pages may help the new run fit, but remain intact on ENOMEM.
            let mut count = 0;
            let mut first = None;
            // exec may reuse its own pages, including pages before the hint.
            let begin = if old.is_empty() {
                self.first_free
            } else {
                self.first_free.min(old.start)
            };
            for index in begin..self.pages {
                if old.contains(&index)
                    || extra.contains(&index)
                    || self.used[index / 64] & (1 << (index % 64)) == 0
                {
                    count += 1;
                    if count == needed {
                        first = Some(index + 1 - count);
                        break;
                    }
                } else {
                    count = 0;
                }
            }
            let first = first.ok_or(-12isize)?;
            self.mark(extra, false);
            self.mark(old, false);
            self.mark(first..first + needed, true);
            first
        };
        self.extents[group] = Extent {
            first,
            image_pages,
            stack_pages,
            cluster: None,
        };
        Ok(())
    }
}

static mut POOL: Pool = Pool::EMPTY;

/// Count the validated bank once, independently of the file slot limit.
/// Images, file pages and private VM loans all occupy bits in this pool.
/// A missing or untrusted FDT leaves both counters at zero.
pub(crate) fn high_ram_pages() -> (usize, usize) {
    // SAFETY: only the boot hart changes the pool with user execution stopped.
    let pool = unsafe { &*core::ptr::addr_of!(POOL) };
    (pool.pages, pool.free)
}

// The VFS holds these loans until the last file/cache reference is gone.
// SAFETY: the sole hart never runs VFS code while editing image extents.
pub(crate) fn available_file_pages() -> usize {
    unsafe { (*addr_of_mut!(POOL)).file_capacity() }
}

pub(crate) fn borrow_file_page() -> Option<usize> {
    // SAFETY: the VM is stopped, and lend_page excludes all image extents.
    unsafe { (*addr_of_mut!(POOL)).lend_page() }
}

/// # Safety
/// The address must be a current loan with all aliases revoked.
pub(crate) unsafe fn return_file_page(address: usize) {
    let i = (address - START) / PAGE_SIZE;
    // SAFETY: the caller owns this loan exclusively on the sole hart.
    unsafe { (*addr_of_mut!(POOL)).mark(i..i + 1, false) };
}
static mut LOW_IMAGES: [PrivateBacking; LOW_PROCESSES - 1] =
    [const { PrivateBacking::EMPTY }; LOW_PROCESSES - 1];

pub(super) fn process_limit() -> usize {
    // SAFETY: only the boot hart owns the pool.
    if unsafe { (*addr_of_mut!(POOL)).pages == 0 } {
        LOW_PROCESSES
    } else {
        PROCESSES
    }
}

static mut FLAGS: [[u8; PRIVATE_PAGES]; PROCESSES - LOW_PROCESSES] =
    [[0; PRIVATE_PAGES]; PROCESSES - LOW_PROCESSES];

// Store complete read-only PT_LOAD segments of immutable executables.
// Slots are append-only until all processes in a suite have stopped. The
// private reservation is retained for infallible detachment on mprotect.
#[repr(align(4096))]
struct Text([u8; IMAGE_BYTES]);
static mut TEXT: Text = Text([0; IMAGE_BYTES]);
#[derive(Clone, Copy)]
struct TextSource {
    key: (u32, usize),
    base: usize,
    len: usize,
}
const TEXT_SLOTS: usize = 16;
static mut SOURCES: [Option<TextSource>; TEXT_SLOTS] = [None; TEXT_SLOTS];

pub(super) struct ImageKeys {
    pub main: Option<(u32, usize)>,
    pub loader: Option<(u32, usize)>,
}

#[derive(Clone, Copy)]
pub(super) struct SharedText {
    pub offset: usize,
    pub len: usize,
    base: usize,
}

impl SharedText {
    const NONE: Self = Self {
        offset: 0,
        len: 0,
        base: 0,
    };
    pub(super) fn range(self) -> Range<usize> {
        self.offset..self.offset + self.len
    }
}

// First main segment, then first loader segment, in packed image order.
type Segments = [SharedText; 2];
const PRIVATE: Segments = [SharedText::NONE; 2];
static mut SHARED: [Segments; PROCESSES] = [PRIVATE; PROCESSES];

/// Return a published slot or copy a fully initialized first segment into
/// free space. Never use an address or path as a cache key: only trusted
/// immutable files are eligible. Relocation biases are page aligned.
///
/// # Safety
/// Only the boot hart may publish slots, with all user tasks stopped. When supplied,
/// `image` must contain the entire initialized segment at its declared offset and
/// must not overlap the unpublished destination. A key must identify immutable bytes.
unsafe fn text_slot(
    key: Option<(u32, usize)>,
    segment: Option<&super::la_user_elf::LoadRange>,
    image: Option<*mut u8>,
) -> SharedText {
    let (Some(key), Some(segment)) = (key, segment) else {
        return SharedText::NONE;
    };
    if segment.flags & 2 != 0 {
        return SharedText::NONE;
    }
    let len = segment.end - segment.start;
    let offset = segment.offset;
    let mut base = 0;
    // SAFETY: only this hart touches the table, while all user tasks are stopped.
    for slot in unsafe { &mut *addr_of_mut!(SOURCES) } {
        if let Some(src) = slot {
            if src.key == key && src.len == len {
                return SharedText {
                    offset,
                    len,
                    base: src.base,
                };
            }
            base = src.base + src.len;
            continue;
        }
        if let Some(image) = image
            && len <= IMAGE_BYTES - base
        {
            // SAFETY: callers specify one complete, initialized segment in
            // their private buffer, disjoint from this unpublished slot.
            unsafe {
                image
                    .add(offset)
                    .copy_to_nonoverlapping(addr_of_mut!(TEXT.0).cast::<u8>().add(base), len);
            }
            *slot = Some(TextSource { key, base, len });
            return SharedText { offset, len, base };
        }
        break;
    }
    SharedText::NONE
}

pub(super) fn seed(key: Option<(u32, usize)>, mapping: &ImageMapping) {
    reset();
    // SAFETY: all previous tasks have stopped. Slot zero has just been loaded.
    unsafe {
        SHARED = [PRIVATE; PROCESSES];
        SOURCES = [None; TEXT_SLOTS];
        SHARED[0][0] = text_slot(key, mapping.segments().first(), Some(view(0).image));
    }
}

pub(super) fn detach(group: usize, index: usize) {
    // SAFETY: PLV3 is stopped and the caller immediately replaces the PTEs.
    unsafe {
        let text = SHARED[group][index];
        addr_of_mut!(TEXT.0)
            .cast::<u8>()
            .add(text.base)
            .copy_to_nonoverlapping(view(group).private_at(text.offset), text.len);
        SHARED[group][index] = SharedText::NONE;
    }
}

#[derive(Clone, Copy)]
pub(super) struct View {
    cluster: Option<Cluster>,
    pub shared: Segments,
    pub image: *mut u8,
    pub stack: *mut [u8],
    pub flags: *mut [u8; PRIVATE_PAGES],
}

impl View {
    fn cluster_at(&self, cluster: Cluster, (upper, page): (bool, usize), offset: usize) -> *mut u8 {
        let base = if upper {
            (START + cluster.pages().start * PAGE_SIZE) as *mut u8
        } else {
            self.image
        };
        base.wrapping_add(page * PAGE_SIZE + offset % PAGE_SIZE)
    }

    /// Always use the original placement, including after detaching text.
    pub(super) fn private_at(&self, offset: usize) -> *mut u8 {
        if let Some(c) = self.cluster {
            self.cluster_at(c, c.image_page(offset / PAGE_SIZE), offset)
        } else {
            self.image.wrapping_add(offset)
        }
    }

    pub(super) fn stack_at(&self, offset: usize) -> *mut u8 {
        if let Some(c) = self.cluster {
            self.cluster_at(c, c.stack_page(offset / PAGE_SIZE), offset)
        } else {
            self.stack.cast::<u8>().wrapping_add(offset)
        }
    }

    pub(super) fn image_at(self, offset: usize) -> *mut u8 {
        if let Some(text) = self
            .shared
            .iter()
            .find(|text| text.range().contains(&offset))
        {
            // SAFETY: only the boot CPU accesses this static. Never writable from PLV3.
            unsafe {
                addr_of_mut!(TEXT.0)
                    .cast::<u8>()
                    .add(text.base + offset - text.offset)
            }
        } else {
            self.private_at(offset)
        }
    }
}

pub(super) fn view(group: usize) -> View {
    // The first slots already own their low-memory fallback, even on large guests.
    if group < LOW_PROCESSES {
        let base = if group == 0 {
            addr_of_mut!(ROOT_BACKING)
        } else {
            // SAFETY: the group identifies a statically reserved low RAM slot.
            unsafe {
                addr_of_mut!(LOW_IMAGES)
                    .cast::<PrivateBacking>()
                    .add(group - 1)
            }
        };
        // SAFETY: use raw component pointers while PLV3 is stopped.
        return unsafe {
            View {
                shared: SHARED[group],
                cluster: None,
                image: addr_of_mut!((*base).image).cast(),
                stack: addr_of_mut!((*base).stack),
                flags: addr_of_mut!((*base).flags),
            }
        };
    }
    assert!(group < process_limit());
    // SAFETY: use raw component pointers while PLV3 is stopped.
    unsafe {
        let extent = (*addr_of_mut!(POOL)).extents[group];
        let image = START + extent.first * PAGE_SIZE;
        let stack = image + extent.image_pages * PAGE_SIZE;
        View {
            cluster: extent.cluster,
            shared: SHARED[group],
            image: image as *mut u8,
            stack: slice_from_raw_parts_mut(
                stack as *mut u8,
                if extent.cluster.is_none() {
                    extent.stack_pages * PAGE_SIZE
                } else {
                    0
                },
            ),
            flags: addr_of_mut!(FLAGS[group - LOW_PROCESSES]),
        }
    }
}

fn ensure_image(group: usize, mapping: &ImageMapping) -> Result<View, isize> {
    if group >= LOW_PROCESSES {
        // SAFETY: only the stopped suite touches the extents and bitmap.
        unsafe { (&mut *addr_of_mut!(POOL)).reserve(group, mapping)? };
    }
    Ok(view(group))
}

// 移除映像时先从组槽取出旧区间。槽号可在后续进程中复用，
// 回收范围必须来自旧记录，不能根据新任务的映像大小倒推。
pub(super) fn release(group: usize) {
    // SAFETY: the departing address space can no longer enter PLV3.
    let pool = unsafe { &mut *addr_of_mut!(POOL) };
    let old = core::mem::replace(&mut pool.extents[group], Extent::EMPTY);
    pool.mark(old.extra(), false);
    pool.mark(old.range(), false);
}

// Only the low slots keep the same physical storage after exit. Between
// consecutive forks into the same slot, pages that have stayed read-only
// in both groups still contain identical bytes. Never reuse stack data.
static mut LAST_COPY: Option<(usize, usize)> = None;

pub(super) fn forget_copy() {
    // SAFETY: only the boot hart changes images, with user execution stopped.
    unsafe { addr_of_mut!(LAST_COPY).write(None) };
}

fn reset() {
    forget_copy();
    // VFS files can outlive one program. Only release image extents here.
    for group in LOW_PROCESSES..PROCESSES {
        release(group);
    }
}

pub(super) fn fork(owner: usize, group: usize, mapping: &ImageMapping) -> Result<(), isize> {
    let src = view(owner);
    let mut dst = ensure_image(group, mapping)?;
    if group >= LOW_PROCESSES {
        // SAFETY: the new VM has no installed page table or user yet.
        unsafe {
            (*addr_of_mut!(POOL)).cluster(group, src.shared);
        }
        dst = view(group);
    }
    // SAFETY: groups own disjoint extents. PLV3 remains stopped.
    unsafe {
        // Inherit the immutable mapping, not uninitialized private bytes.
        SHARED[group] = src.shared;
        let fixed = owner < LOW_PROCESSES && group < LOW_PROCESSES;
        let previous = addr_of_mut!(LAST_COPY).replace(fixed.then_some((owner, group)));
        if fixed && previous == Some((owner, group)) {
            // A permission change in either address space invalidates the
            // entire match. All writable pages still get a fresh snapshot.
            for (i, &access) in (&*src.flags)[..mapping.used_bytes() / PAGE_SIZE]
                .iter()
                .enumerate()
            {
                if access & 2 != 0 {
                    let offset = i * PAGE_SIZE;
                    super::copy_private_page(src.image.add(offset), dst.image.add(offset));
                }
            }
        } else if src.cluster.is_some() || dst.cluster.is_some() {
            // Physical packing preserves each whole PT_LOAD range, even if
            // a previous mprotect made a once-shared range private again.
            for segment in mapping.segments() {
                let offset = segment.offset;
                if src.shared.iter().any(|s| s.range().contains(&offset)) {
                    continue;
                }
                let len = segment.end - segment.start;
                super::copy_user_bytes(src.private_at(offset), dst.private_at(offset), len);
            }
        } else {
            // The loader packs whole aligned pages. Move eight words per
            // iteration instead of branching once per word in generic memcpy.
            let bytes = mapping.used_bytes();
            assert!(bytes.is_multiple_of(PAGE_SIZE));
            let from = src.image.cast::<core::mem::MaybeUninit<u64>>();
            let to = dst.image.cast::<core::mem::MaybeUninit<u64>>();
            let [main, loader] = src.shared;
            let tail = loader.range();
            let first = main.range();
            debug_assert_eq!(first.start, 0);
            let split = if tail.is_empty() { bytes } else { tail.start };
            for part in [first.end..split, tail.end.max(split)..bytes] {
                for base in (part.start / 8..part.end / 8).step_by(8) {
                    for word in base..base + 8 {
                        to.add(word).write(from.add(word).read());
                    }
                }
            }
        }
        let stack_flags =
            &(&*src.flags)[IMAGE_BYTES / PAGE_SIZE..][..mapping.stack_bytes / PAGE_SIZE];
        for (i, &flags) in stack_flags.iter().enumerate() {
            if flags & STACK_RESIDENT != 0 {
                let offset = i * PAGE_SIZE;
                super::copy_private_page(src.stack_at(offset), dst.stack_at(offset));
            }
        }
        src.flags.copy_to_nonoverlapping(dst.flags, 1);
    }
    Ok(())
}

static mut EXEC_STACK: [u8; STACK_BYTES] = [0; STACK_BYTES];

pub(super) fn exec(
    group: usize,
    path: &str,
    argv: &[&[u8]],
    envp: &[&[u8]],
    stack_input: (usize, [usize; 4]),
    keys: ImageKeys,
    program: super::la_user_elf::Program<'_>,
) -> Result<super::la_user_elf::UserStart, isize> {
    // SAFETY: only the stopped hart uses the stack scratch. Finish every
    // fallible operation before replacing any current process bytes.
    unsafe {
        let stack = &mut *addr_of_mut!(EXEC_STACK);
        let (program, start) = program.prepare_exec(path, argv, envp, stack_input, stack)?;
        let dst = ensure_image(group, &start.mapping)?;
        forget_copy();
        // The pool reservation covers exactly the validated image (or a
        // full low slot). Both ELF inputs live in the separate file buffer.
        // load_exec_at resolves and checks permissions each time. Only
        // immutable EXT4 bytes have a cache key. Recheck the segment layout
        // before skipping any initialization in the private reservation.
        let segments = start.mapping.segments();
        let targets = [
            (keys.main, segments.first()),
            (keys.loader, segments.get(start.mapping.executable_ranges)),
        ];
        let mut text = targets.map(|(key, segment)| text_slot(key, segment, None));
        program.install_image(&start.mapping, dst.image, text.map(|t| t.range()));
        // Give the loader first choice of any remaining cache space.
        for (slot, (key, seg)) in text.iter_mut().zip(targets).rev() {
            if slot.len == 0 {
                *slot = text_slot(key, seg, Some(dst.image));
            }
        }
        SHARED[group] = text;
        let first = super::la_user_elf::initial_stack_offset(start.sp);
        stack.as_ptr().add(first).copy_to_nonoverlapping(
            dst.stack.cast::<u8>().add(first),
            start.mapping.stack_bytes - first,
        );
        Ok(start)
    }
}

/// Select high memory only when the firmware describes a usable extent.
///
/// # Safety
/// Call once before allocating images. At the accepted boot address the entire
/// 1 MiB FDT slot must be readable, and the advertised pool must be reserved
/// for this allocator for as long as any process retains an image.
pub(super) unsafe fn init(dtb: usize) {
    const SLOT: usize = 1024 * 1024;
    if dtb != 0x100000 {
        return;
    }
    // SAFETY: QEMU virt reserves this low-memory FDT slot before kernel entry.
    let data = unsafe { core::slice::from_raw_parts(dtb as *const u8, SLOT) };
    let field = |n| u32::from_be_bytes(data[n..n + 4].try_into().unwrap()) as usize;
    let len = field(4);
    if !(40..=SLOT).contains(&len) || field(8) + field(36) > len || field(12) + field(32) > len {
        return;
    }
    let Ok(tree) = fdt::Fdt::new_unaligned_fallible(&data[..len]) else {
        return;
    };
    // Use the low slots for FDTs with named firmware reservations.
    if !matches!(tree.find_node("/reserved-memory"), Ok(None)) {
        return;
    }
    let Ok(Some(high)) = tree.find_node("/memory@80000000") else {
        return;
    };
    let Ok(Some(reg)) = high.reg() else { return };
    let Some(ent) = reg.iter_raw().next() else {
        return;
    };
    let (Ok(addr), Ok(bytes)) = (
        <[u8; 8]>::try_from(ent.address),
        <[u8; 8]>::try_from(ent.len),
    ) else {
        return;
    };
    if u64::from_be_bytes(addr) as usize != START {
        return;
    }
    let reported = u64::from_be_bytes(bytes) as usize;
    let Some((bytes, count)) = high_ram::layout(&data[..len], reported, BANK_BYTES) else {
        return;
    };
    // Keep the existing cutoff for enabling extra process slots on small guests.
    if bytes < MIN_POOL_BYTES {
        return;
    }
    let pages = bytes / PAGE_SIZE;
    if count != 0 {
        // SAFETY: 只写高端内存中位于进程池上界之外、首个保留区之前的完整页表组。
        unsafe { (BANK_BASE as *mut u8).write_bytes(0, count * BANK_BYTES) };
        BANKS.store(count, core::sync::atomic::Ordering::Relaxed);
    }
    // SAFETY: init runs once on the boot hart before any user process.
    unsafe {
        let pool = &mut *addr_of_mut!(POOL);
        pool.pages = pages;
        pool.free = pages;
        pool.file_end = pages;
    }
    crate::la::mm::set_user_high_ram(START, START + pages * PAGE_SIZE);
    crate::println!("[la-image-pool] pages={}", pages);
}
