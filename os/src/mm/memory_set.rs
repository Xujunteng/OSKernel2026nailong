//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Implementation of [`MapArea`] and [`MemorySet`].

#[cfg(feature = "disk-firstcase")]
use super::linux_elf::RV_DISK_STACK_SIZE;
use super::{FrameTracker, frame_alloc};
use super::{PTEFlags, PageTable, PageTableEntry};
use super::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum};
use super::{StepByOne, VPNRange};
use crate::config::{MMIO, PAGE_SIZE, TRAMPOLINE, TRAP_CONTEXT, USER_STACK_SIZE};
use crate::sync::UPSafeCell;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::asm;
use lazy_static::*;
use riscv::register::satp;
#[cfg(feature = "disk-suite")]
use {super::linux_vm_pages::GuestVm, alloc::boxed::Box};

unsafe extern "C" {
    safe fn stext();
    safe fn etext();
    safe fn srodata();
    safe fn erodata();
    safe fn sdata();
    safe fn edata();
    safe fn sbss_with_stack();
    safe fn ebss();
    safe fn ekernel();
    safe fn strampoline();
}

lazy_static! {
    /// a memory set instance through lazy_static! managing kernel space
    pub static ref KERNEL_SPACE: Arc<UPSafeCell<MemorySet>> =
        Arc::new(unsafe { UPSafeCell::new(MemorySet::new_kernel()) });
}
/// memory set structure, controls virtual-memory space
pub struct MemorySet {
    page_table: PageTable,
    areas: Vec<MapArea>,
    #[cfg(feature = "disk-suite")]
    guest_vm: Option<Box<GuestVm>>,
    // 保留原有 fork 预算，独立管理的线程陷入页也计入已用帧数。
    #[cfg(feature = "disk-suite")]
    thread_traps: usize,
}

/// A schedulable task's reference to its address space. A Linux thread shares
/// the page tables and owns one supervisor-only trap page within them.
pub struct TaskAddressSpace {
    memory: Option<Arc<UPSafeCell<MemorySet>>>,
    #[cfg(feature = "disk-suite")]
    trap_address: usize,
    // 主任务的固定陷入页仍随地址空间复制。只有共享地址空间的任务
    // 在此直接拥有一张主管态可读写的帧，不再单独申请 MapArea 和 Vec。
    #[cfg(feature = "disk-suite")]
    thread_trap: Option<FrameTracker>,
}

impl TaskAddressSpace {
    #[cfg(feature = "disk-suite")]
    pub(crate) fn resident_bytes(&self) -> (usize, usize) {
        let Some(memory) = &self.memory else {
            return (0, 0);
        };
        let memory = memory.exclusive_access();
        let (mut anon, mut file) = memory
            .guest_vm
            .as_ref()
            .map_or((0, 0), |vm| vm.resident_bytes(&memory.page_table));
        // ELF PT_LOAD pages are materialized at exec. Attribute the
        // page-aligned file extent to the image and the rest to BSS.
        for area in &memory.areas {
            if area.map_type != MapType::PrivateImage {
                continue;
            }
            let start = VirtAddr::from(area.vpn_range.get_start()).0;
            let end = VirtAddr::from(area.vpn_range.get_end()).0;
            let file_end = area
                .image_file
                .as_ref()
                .map_or(start, |f| f.end.clamp(start, end));
            file += file_end - start;
            anon += end - file_end;
        }
        (anon, file)
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn proc_maps(&self) -> Result<crate::disk::ProcMaps, isize> {
        use crate::disk::{MapObject, ProcMaps};
        let mut rows = ProcMaps::default();
        let Some(memory) = self.memory.as_ref() else {
            return Ok(rows);
        };
        let memory = memory.exclusive_access();
        for area in &memory.areas {
            if !area.map_perm.contains(MapPermission::U) {
                continue;
            }
            let start = VirtAddr::from(area.vpn_range.get_start()).0;
            for vpn in area.vpn_range {
                let addr = VirtAddr::from(vpn).0;
                let (object, offset) = match &area.image_file {
                    Some(file) if addr < file.end => (file.object, file.offset + (addr - start)),
                    _ => (MapObject::Anonymous, 0),
                };
                let prot = image_prot(&memory.page_table, addr);
                rows.push(addr, addr + PAGE_SIZE, prot, false, offset, object)?;
            }
        }
        if let Some(vm) = &memory.guest_vm {
            vm.proc_maps(&memory.page_table, &mut rows)?;
        }
        rows.sort();
        Ok(rows)
    }

    pub(crate) fn new(memory: MemorySet) -> Self {
        Self {
            // SAFETY: one hart is active and no borrow spans a context switch.
            memory: Some(Arc::new(unsafe { UPSafeCell::new(memory) })),
            #[cfg(feature = "disk-suite")]
            trap_address: TRAP_CONTEXT,
            #[cfg(feature = "disk-suite")]
            thread_trap: None,
        }
    }

    fn live(&self) -> &Arc<UPSafeCell<MemorySet>> {
        self.memory.as_ref().expect("task address space is live")
    }

    pub(crate) fn token(&self) -> usize {
        self.live().exclusive_access().token()
    }

    pub(crate) fn fork(&self, child_pid: usize) -> Result<Self, isize> {
        Ok(Self::new(MemorySet::from_existed_user(
            &self.live().exclusive_access(),
            child_pid,
        )?))
    }

    pub(crate) fn trap_address(&self) -> usize {
        #[cfg(feature = "disk-suite")]
        {
            self.trap_address
        }
        #[cfg(not(feature = "disk-suite"))]
        {
            TRAP_CONTEXT
        }
    }

    pub(crate) fn trap_ppn(&self) -> PhysPageNum {
        #[cfg(feature = "disk-suite")]
        if let Some(frame) = &self.thread_trap {
            return frame.ppn;
        }
        self.live()
            .exclusive_access()
            .translate(VirtAddr::from(self.trap_address()).floor())
            .expect("mapped trap context")
            .ppn()
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn page_fault_signal(&self, address: usize, access: u8) -> (usize, i32) {
        if address < super::USER_END {
            let memory = self.live().exclusive_access();
            if let Some(signal) = memory
                .guest_vm
                .as_ref()
                .and_then(|vm| vm.page_fault_signal(address, access))
            {
                return signal;
            }
            // The ELF, its stack, and the signal trampoline are outside the mmap arena.
            if memory
                .translate(VirtAddr::from(address).floor())
                .is_some_and(|p| p.flags().contains(PTEFlags::U))
            {
                return (11, 2); // SIGSEGV, SEGV_ACCERR
            }
        }
        (11, 1) // SIGSEGV, SEGV_MAPERR
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn can_clone_eagerly(&self) -> bool {
        self.live().exclusive_access().can_clone_eagerly()
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn share_for_thread(&self, tid: usize) -> Result<Self, isize> {
        // One trap frame and one kernel stack, plus up to two intermediate
        // Sv39 tables for the trap page and four for a stack crossing a boundary.
        if !super::frame_allocator::have_frames(
            1 + crate::config::KERNEL_STACK_SIZE / PAGE_SIZE + 6,
        ) {
            return Err(-12);
        }
        let trap_address = tid
            .checked_mul(PAGE_SIZE)
            .and_then(|offset| TRAP_CONTEXT.checked_sub(offset))
            .ok_or(-12isize)?;
        let mut memory = self.live().exclusive_access();
        // 新帧由 frame_alloc 完整清零。页表预留失败时局部所有者自行回收，
        // 尚未发布有效叶子，也没有增加计数。
        let frame = frame_alloc().ok_or(-12isize)?;
        memory
            .page_table
            .map_thread_trap(VirtAddr::from(trap_address).floor(), frame.ppn)
            .ok_or(-12isize)?;
        memory.thread_traps += 1;
        Ok(Self {
            memory: Some(Arc::clone(self.live())),
            trap_address,
            thread_trap: Some(frame),
        })
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn linux_vm_syscall(&self, id: usize, args: [usize; 6]) -> isize {
        self.live().exclusive_access().linux_vm_syscall(id, args)
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn invalidate_file(&self, change: crate::disk::FileInvalidation) {
        if let Some(memory) = &self.memory {
            let mut memory = memory.exclusive_access();
            let MemorySet {
                page_table,
                guest_vm,
                ..
            } = &mut *memory;
            if let Some(vm) = guest_vm {
                vm.invalidate_file(page_table, change);
            }
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn futex_key(
        &self,
        address: usize,
        private: bool,
    ) -> Result<super::FutexKey, isize> {
        let memory = self.live().exclusive_access();
        super::FutexKey::for_word(memory.guest_vm.as_deref(), memory.token(), address, private)
    }

    pub(crate) fn recycle_data_pages(&mut self) {
        let Some(memory) = self.memory.take() else {
            return;
        };
        #[cfg(feature = "disk-suite")]
        crate::trap::leave_resident();
        #[cfg(feature = "disk-suite")]
        if let Some(frame) = self.thread_trap.take() {
            // 地址空间仍可能由其它线程共享。先清叶再归还帧，重复释放由
            // 外层 memory.take() 拦住，退出、exec 以及失败回滚走同一条路径。
            let mut space = memory.exclusive_access();
            space
                .page_table
                .unmap(VirtAddr::from(self.trap_address).floor());
            space.thread_traps -= 1;
            drop(frame);
        }
        if Arc::strong_count(&memory) == 1 {
            memory.exclusive_access().recycle_data_pages();
        }
    }
}

impl Drop for TaskAddressSpace {
    fn drop(&mut self) {
        self.recycle_data_pages();
    }
}

#[cfg(feature = "disk-suite")]
impl Drop for MemorySet {
    fn drop(&mut self) {
        self.recycle_data_pages();
    }
}

impl MemorySet {
    /// Budget for eager frames (including trap state), writable file snapshots,
    /// page tables and a fresh kernel stack. ELF frames are shared until written.
    /// Reserve three more frames for intermediate Sv39 stack tables.
    #[cfg(feature = "disk-suite")]
    pub(crate) fn can_clone_eagerly(&self) -> bool {
        let data: usize = self.areas.iter().map(|area| area.data_frames.len()).sum();
        let private_pages = self.guest_vm.as_deref().map_or(0, GuestVm::private_pages);
        let stack = crate::config::KERNEL_STACK_SIZE / PAGE_SIZE;
        super::frame_allocator::have_frames(
            data + self.thread_traps + private_pages + self.page_table.table_frames() + stack + 3,
        )
    }

    ///Create an empty `MemorySet`
    pub fn new_bare() -> Self {
        Self {
            page_table: PageTable::new(),
            areas: Vec::new(),
            #[cfg(feature = "disk-suite")]
            guest_vm: None,
            #[cfg(feature = "disk-suite")]
            thread_traps: 0,
        }
    }
    ///Get pagetable `root_ppn`
    pub fn token(&self) -> usize {
        self.page_table.token()
    }
    /// Assume that no conflicts.
    pub fn insert_framed_area(
        &mut self,
        start_va: VirtAddr,
        end_va: VirtAddr,
        permission: MapPermission,
    ) {
        self.push(
            MapArea::new(start_va, end_va, MapType::Framed, permission),
            None,
        );
    }
    ///Remove `MapArea` that starts with `start_vpn`
    pub fn remove_area_with_start_vpn(&mut self, start_vpn: VirtPageNum) {
        if let Some((idx, area)) = self
            .areas
            .iter_mut()
            .enumerate()
            .find(|(_, area)| area.vpn_range.get_start() == start_vpn)
        {
            area.unmap(&mut self.page_table);
            // 此处移除独立的内核栈区域，映像之后的槽不要求保持原顺序。
            self.areas.swap_remove(idx);
        }
    }
    fn push(&mut self, mut map_area: MapArea, data: Option<&[u8]>) {
        map_area.map(&mut self.page_table);
        if let Some(data) = data {
            map_area.copy_data(&self.page_table, data);
        }
        self.areas.push(map_area);
    }
    /// Mention that trampoline is not collected by areas.
    fn map_trampoline(&mut self) {
        self.page_table.map(
            VirtAddr::from(TRAMPOLINE).into(),
            PhysAddr::from(linker_symbol_addr!(strampoline)).into(),
            PTEFlags::R | PTEFlags::X,
        );
    }
    /// Without kernel stacks.
    pub fn new_kernel() -> Self {
        let mut memory_set = Self::new_bare();
        // map trampoline
        memory_set.map_trampoline();
        // map kernel sections
        println!(
            ".text [{:#x}, {:#x})",
            linker_symbol_addr!(stext),
            linker_symbol_addr!(etext)
        );
        println!(
            ".rodata [{:#x}, {:#x})",
            linker_symbol_addr!(srodata),
            linker_symbol_addr!(erodata)
        );
        println!(
            ".data [{:#x}, {:#x})",
            linker_symbol_addr!(sdata),
            linker_symbol_addr!(edata)
        );
        println!(
            ".bss [{:#x}, {:#x})",
            linker_symbol_addr!(sbss_with_stack),
            linker_symbol_addr!(ebss)
        );
        println!("mapping .text section");
        memory_set.push(
            MapArea::new(
                (linker_symbol_addr!(stext)).into(),
                (linker_symbol_addr!(etext)).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::X,
            ),
            None,
        );
        println!("mapping .rodata section");
        memory_set.push(
            MapArea::new(
                (linker_symbol_addr!(srodata)).into(),
                (linker_symbol_addr!(erodata)).into(),
                MapType::Identical,
                MapPermission::R,
            ),
            None,
        );
        println!("mapping .data section");
        memory_set.push(
            MapArea::new(
                (linker_symbol_addr!(sdata)).into(),
                (linker_symbol_addr!(edata)).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
        );
        println!("mapping .bss section");
        memory_set.push(
            MapArea::new(
                (linker_symbol_addr!(sbss_with_stack)).into(),
                (linker_symbol_addr!(ebss)).into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
        );
        println!("mapping physical memory");
        memory_set.push(
            MapArea::new(
                (linker_symbol_addr!(ekernel)).into(),
                crate::device_tree::memory_end().into(),
                MapType::Identical,
                MapPermission::R | MapPermission::W,
            ),
            None,
        );
        println!("mapping memory-mapped registers");
        for pair in MMIO {
            // Device registers must not share a root slot with low user
            // code. DMA descriptors and the RAM direct map stay physical.
            #[cfg(feature = "disk-suite")]
            for addr in (pair.0..pair.0 + pair.1).step_by(PAGE_SIZE) {
                memory_set.page_table.map(
                    VirtAddr::from(crate::board::register(addr)).floor(),
                    PhysAddr::from(addr).floor(),
                    PTEFlags::R | PTEFlags::W,
                );
            }
            #[cfg(not(feature = "disk-suite"))]
            memory_set.push(
                MapArea::new(
                    pair.0.into(),
                    (pair.0 + pair.1).into(),
                    MapType::Identical,
                    MapPermission::R | MapPermission::W,
                ),
                None,
            );
        }
        #[cfg(feature = "disk-suite")]
        for slot in 1..=super::suite_root::WARM_STACKS {
            let (bottom, top) =
                super::suite_root::stack(slot, crate::config::KERNEL_STACK_SIZE, PAGE_SIZE)
                    .expect("supervisor stack window");
            memory_set.insert_framed_area(
                bottom.into(),
                top.into(),
                MapPermission::R | MapPermission::W,
            );
        }
        memory_set
    }
    /// Include sections in elf and trampoline and TrapContext and user stack,
    /// also returns user_sp and entry point.
    pub fn from_elf(elf_data: &[u8]) -> (Self, usize, usize) {
        let mut memory_set = Self::new_bare();
        // map trampoline
        memory_set.map_trampoline();
        // map program headers of elf, with U flag
        let elf = xmas_elf::ElfFile::new(elf_data).unwrap();
        let elf_header = elf.header;
        let magic = elf_header.pt1.magic;
        assert_eq!(magic, [0x7f, 0x45, 0x4c, 0x46], "invalid elf!");
        let ph_count = elf_header.pt2.ph_count();
        let mut max_end_vpn = VirtPageNum(0);
        for i in 0..ph_count {
            let ph = elf.program_header(i).unwrap();
            if ph.get_type().unwrap() == xmas_elf::program::Type::Load {
                let start_va: VirtAddr = (ph.virtual_addr() as usize).into();
                let end_va: VirtAddr = ((ph.virtual_addr() + ph.mem_size()) as usize).into();
                let mut map_perm = MapPermission::U;
                let ph_flags = ph.flags();
                if ph_flags.is_read() {
                    map_perm |= MapPermission::R;
                }
                if ph_flags.is_write() {
                    map_perm |= MapPermission::W;
                }
                if ph_flags.is_execute() {
                    map_perm |= MapPermission::X;
                }
                let map_area = MapArea::new(start_va, end_va, MapType::Framed, map_perm);
                max_end_vpn = map_area.vpn_range.get_end();
                memory_set.push(
                    map_area,
                    Some(&elf.input[ph.offset() as usize..(ph.offset() + ph.file_size()) as usize]),
                );
            }
        }
        // map user stack with U flags
        let max_end_va: VirtAddr = max_end_vpn.into();
        let mut user_stack_bottom: usize = max_end_va.into();
        // guard page
        user_stack_bottom += PAGE_SIZE;
        let user_stack_top = user_stack_bottom + USER_STACK_SIZE;
        memory_set.push(
            MapArea::new(
                user_stack_bottom.into(),
                user_stack_top.into(),
                MapType::Framed,
                MapPermission::R | MapPermission::W | MapPermission::U,
            ),
            None,
        );
        // map TrapContext
        memory_set.push(
            MapArea::new(
                TRAP_CONTEXT.into(),
                TRAMPOLINE.into(),
                MapType::Framed,
                MapPermission::R | MapPermission::W,
            ),
            None,
        );
        (
            memory_set,
            user_stack_top,
            elf.header.pt2.entry_point() as usize,
        )
    }
    /// Start a case from the suite manifest. Standalone disk programs keep
    /// their original initial stack; interpreted programs use the exec loader.
    #[cfg(feature = "disk-firstcase")]
    pub(crate) fn from_linux_elf<#[cfg(feature = "disk-suite")] 'a>(
        data: &[u8],
        argv0: &str,
        args: &[&str],
        #[cfg(feature = "disk-suite")] read_interpreter: impl FnOnce(&str) -> Result<&'a [u8], isize>,
    ) -> Result<(Self, usize, usize), &'static str> {
        let image = match super::linux_elf::parse(data) {
            Ok(image) => image,
            #[cfg(feature = "disk-suite")]
            Err(_) => {
                let argv: Vec<_> = core::iter::once(argv0.as_bytes())
                    .chain(args.iter().map(|s| s.as_bytes()))
                    .collect();
                return Self::from_linux_exec(
                    data,
                    argv0,
                    &argv,
                    &[],
                    crate::linux_credentials::Credentials::ROOT.auxv(),
                    RV_DISK_STACK_SIZE,
                    |name, _| read_interpreter(name),
                )
                .map_err(|err| match err {
                    -2 => "initial ELF interpreter not found",
                    -7 => "initial ELF arguments exceed stack",
                    -12 => "initial ELF needs more memory",
                    -80 => "invalid initial ELF interpreter",
                    _ => "could not load initial ELF",
                });
            }
            #[cfg(not(feature = "disk-suite"))]
            Err(error) => return Err(error),
        };
        println!(
            "[firstcase] ELF mode={} load_bias=0",
            if image.self_contained_pie {
                "verified-self-contained-pie"
            } else {
                "static-exec"
            }
        );
        let initial_stack = image.initial_stack(argv0, args, RV_DISK_STACK_SIZE, PAGE_SIZE)?;
        #[cfg(feature = "disk-suite")]
        let initial_stack =
            initial_stack.with_random(image.stack_bottom, crate::device_tree::exec_random())?;
        let memory = Self::map_linux_image(data, &image, &initial_stack, RV_DISK_STACK_SIZE)?;
        for (index, arg) in core::iter::once(argv0)
            .chain(args.iter().copied())
            .enumerate()
        {
            let address = initial_stack.words[index + 1];
            memory.write_mapped(address, arg.as_bytes())?;
            memory.write_mapped(address + arg.len(), &[0])?;
        }
        debug_assert_eq!(initial_stack.arg_address, initial_stack.words[1]);
        Ok((memory, initial_stack.sp, image.entry))
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn from_linux_exec<'a>(
        data: &[u8],
        path: &str,
        argv: &[&[u8]],
        envp: &[&[u8]],
        ids: [usize; 4],
        stack_limit: usize,
        read_interpreter: impl FnOnce(&str, &mut Option<(u32, usize)>) -> Result<&'a [u8], isize>,
    ) -> Result<(Self, usize, usize), isize> {
        let (mut image, interpreter) =
            super::linux_elf::parse_program(data).map_err(|_| -8isize)?;
        // Always start with an empty scratch key. The read itself may not
        // be skipped: only full immutable executable pages can be reused.
        let mut loader_key = None;
        let loader = if let Some(name) = interpreter {
            let bytes = read_interpreter(name, &mut loader_key)?;
            let ld = super::linux_elf::parse_interpreter(bytes, &image).map_err(|_| -80isize)?; // ELIBBAD
            image.stack_bottom = ld.stack_bottom;
            image.interpreter_base = ld.interpreter_base;
            Some((ld, bytes))
        } else {
            None
        };
        let stack = image
            .initial_exec_stack(path, argv, envp, stack_limit, PAGE_SIZE, ids)
            .and_then(|stack| {
                stack.with_random(image.stack_bottom, crate::device_tree::exec_random())
            })
            .map_err(|_| -7isize)?;
        // The suite runs on a single hart. Preflight space for coexisting old
        // and new images before the infallible Sv39 frame allocation path.
        // Each segment can cross an L1 or L2 table boundary at either end.
        let frames: usize = core::iter::once(&image)
            .chain(loader.iter().map(|(ld, _)| ld))
            .flat_map(|elf| elf.segments[..elf.count].iter())
            .map(|segment| {
                let pages = (segment.vaddr % PAGE_SIZE + segment.memsz).div_ceil(PAGE_SIZE);
                pages + pages.div_ceil(512) + pages.div_ceil(512 * 512) + 2
            })
            .sum();
        // Untouched stack pages share the zero frame. Only the initial argv,
        // envp and auxv need real pages, plus the page tables and trap context.
        let stack_size = stack_limit.next_multiple_of(PAGE_SIZE);
        let used_pages = (image.stack_bottom + stack_size - stack.sp).div_ceil(PAGE_SIZE);
        if !super::frame_allocator::have_frames(frames + used_pages + 13) {
            return Err(-12);
        }
        let mut memory =
            Self::map_linux_image(data, &image, &stack, stack_size).map_err(|_| -8isize)?;
        stack
            .write_exec_strings(path, argv, envp, |addr, bytes| {
                memory.write_mapped(addr, bytes)
            })
            .map_err(|_| -8isize)?;
        let entry = if let Some((ld, bytes)) = loader {
            super::select_exec_text(loader_key);
            memory
                .map_linux_segments(bytes, &ld, true)
                .map_err(|_| -80isize)?;
            ld.entry
        } else {
            image.entry
        };
        Ok((memory, stack.sp, entry))
    }

    #[cfg(feature = "disk-firstcase")]
    fn map_linux_image(
        data: &[u8],
        image: &super::linux_elf::Image,
        initial_stack: &super::linux_elf::InitialStack,
        stack_size: usize,
    ) -> Result<Self, &'static str> {
        let mut memory = Self::new_bare();
        memory.map_trampoline();
        memory.map_linux_segments(
            data,
            image,
            #[cfg(feature = "disk-suite")]
            false,
        )?;
        let top = image.stack_bottom + stack_size;
        #[cfg(feature = "disk-suite")]
        {
            memory.guest_vm = Some(Box::new(GuestVm::with_stack(
                image.stack_bottom..top,
                &mut memory.page_table,
            )?));
            // A separate user RX page for handlers without a libc restorer.
            // Normal fork copies this framed area. The VM arena ends below it.
            let address = super::SIGNAL_RETURN_ADDR;
            memory.insert_framed_area(
                address.into(),
                (address + PAGE_SIZE).into(),
                MapPermission::U | MapPermission::R | MapPermission::X,
            );
            // addi a7, zero, __NR_rt_sigreturn (139); ecall
            memory.write_mapped(address, &[0x93, 0x08, 0xb0, 0x08, 0x73, 0, 0, 0])?;
        }
        #[cfg(not(feature = "disk-suite"))]
        memory.push(
            MapArea::new(
                image.stack_bottom.into(),
                top.into(),
                MapType::Framed,
                MapPermission::R | MapPermission::W | MapPermission::U,
            ),
            None,
        );
        memory.push(
            MapArea::new(
                TRAP_CONTEXT.into(),
                TRAMPOLINE.into(),
                MapType::Framed,
                MapPermission::R | MapPermission::W,
            ),
            None,
        );
        for (index, value) in initial_stack.words[..initial_stack.count]
            .iter()
            .enumerate()
        {
            memory.write_mapped(initial_stack.sp + index * 8, &value.to_le_bytes())?;
        }
        Ok(memory)
    }

    #[cfg(feature = "disk-firstcase")]
    fn map_linux_segments(
        &mut self,
        data: &[u8],
        image: &super::linux_elf::Image,
        #[cfg(feature = "disk-suite")] interpreter: bool,
    ) -> Result<(), &'static str> {
        for segment in &image.segments[..image.count] {
            let mut permission = MapPermission::U;
            if segment.flags & 4 != 0 {
                permission |= MapPermission::R;
            }
            if segment.flags & 2 != 0 {
                permission |= MapPermission::W;
            }
            if segment.flags & 1 != 0 {
                permission |= MapPermission::X;
            }
            let area = MapArea::new(
                segment.vaddr.into(),
                (segment.vaddr + segment.memsz).into(),
                #[cfg(feature = "disk-suite")]
                MapType::PrivateImage,
                #[cfg(not(feature = "disk-suite"))]
                MapType::Framed,
                permission,
            );
            let bytes = &data[segment.offset..segment.offset + segment.filesz];
            #[cfg(feature = "disk-suite")]
            {
                // The ELF parser checked the file bounds, filesz <= memsz and
                // page disjointness. Populate each private frame in one pass.
                let flags = PTEFlags::from_bits(permission.bits).unwrap();
                let mut remaining = bytes;
                let mut offset = segment.vaddr % PAGE_SIZE;
                // The loader selects the corresponding file key separately
                // for PT_INTERP. Writable, partial and BSS pages stay private.
                let text = segment.offset == 0
                    && offset == 0
                    && flags.contains(PTEFlags::X)
                    && !flags.contains(PTEFlags::W);
                for (index, vpn) in area.vpn_range.into_iter().enumerate() {
                    let count = remaining.len().min(PAGE_SIZE - offset);
                    let (page, rest) = remaining.split_at(count);
                    self.page_table.map_private_image(
                        vpn,
                        flags,
                        offset,
                        page,
                        text.then_some(index),
                    );
                    offset = 0;
                    remaining = rest;
                }
                debug_assert!(remaining.is_empty());
                let mut area = area;
                if segment.filesz != 0 {
                    area.image_file = Some(ImageFilePages {
                        offset: segment.offset / PAGE_SIZE * PAGE_SIZE,
                        end: (segment.vaddr + segment.filesz).next_multiple_of(PAGE_SIZE),
                        object: if interpreter {
                            crate::disk::MapObject::Interpreter
                        } else {
                            crate::disk::MapObject::Executable
                        },
                    });
                }
                self.areas.push(area);
            }
            #[cfg(not(feature = "disk-suite"))]
            {
                self.push(area, None);
                self.write_mapped(segment.vaddr, bytes)?;
            }
        }
        Ok(())
    }

    #[cfg(feature = "disk-firstcase")]
    fn write_mapped(&self, mut address: usize, mut data: &[u8]) -> Result<(), &'static str> {
        address
            .checked_add(data.len())
            .ok_or("user copy overflow")?;
        while !data.is_empty() {
            let va = VirtAddr::from(address);
            #[cfg(feature = "disk-suite")]
            if !self.page_table.prefault_private_write(va.floor()) {
                return Err("could not populate initial user image");
            }
            let pte = self
                .translate(va.floor())
                .filter(|pte| pte.is_valid())
                .ok_or("user copy destination not mapped")?;
            let offset = va.page_offset();
            let len = data.len().min(PAGE_SIZE - offset);
            pte.ppn().get_bytes_array()[offset..offset + len].copy_from_slice(&data[..len]);
            address += len;
            data = &data[len..];
        }
        Ok(())
    }

    ///Clone a same `MemorySet`
    pub fn from_existed_user(user_space: &Self, _child_pid: usize) -> Result<Self, isize> {
        let mut memory_set = Self::new_bare();
        // map trampoline
        memory_set.map_trampoline();
        // Allocate leaf tables before sharing any image references. A
        // failed reservation leaves no partially owned image behind.
        #[cfg(feature = "disk-suite")]
        for area in user_space
            .areas
            .iter()
            .filter(|area| area.map_type == MapType::PrivateImage)
        {
            let start = VirtAddr::from(area.vpn_range.get_start()).0;
            let end = VirtAddr::from(area.vpn_range.get_end()).0;
            memory_set
                .page_table
                .prepare_user_range(&(start..end))
                .ok_or(-12isize)?;
        }
        // copy data sections/trap_context/user_stack
        for area in user_space.areas.iter() {
            // A process fork copies the caller's registers into its fixed trap
            // page. No sibling thread or its private trap page survives the fork.
            #[cfg(feature = "disk-suite")]
            if !area.map_perm.contains(MapPermission::U)
                && area.vpn_range.get_start() != VirtAddr::from(TRAP_CONTEXT).floor()
            {
                continue;
            }
            let new_area = MapArea::from_another(area);
            #[cfg(feature = "disk-suite")]
            if area.map_type == MapType::PrivateImage {
                user_space.page_table.fork_private_range(
                    area.vpn_range.get_start(),
                    area.vpn_range.get_end(),
                    &mut memory_set.page_table,
                );
                memory_set.areas.push(new_area);
                continue;
            }
            #[cfg(feature = "disk-suite")]
            if area.map_type == MapType::Framed {
                let mut new_area = new_area;
                new_area
                    .data_frames
                    .try_reserve_exact(area.data_frames.len())
                    .map_err(|_| -12isize)?;
                for vpn in area.vpn_range {
                    let src = user_space.page_table.translate(vpn).expect("framed parent");
                    let frame = memory_set
                        .page_table
                        .clone_framed(vpn, src)
                        .ok_or(-12isize)?;
                    new_area.data_frames.push(frame);
                }
                memory_set.areas.push(new_area);
                continue;
            }
            memory_set.push(new_area, None);
            // copy data from another space
            for vpn in area.vpn_range {
                memory_set
                    .page_table
                    .copy_framed_page(&user_space.page_table, vpn);
            }
        }
        #[cfg(feature = "disk-suite")]
        if let Some(vm) = user_space.guest_vm.as_deref() {
            memory_set.guest_vm = Some(Box::new(vm.fork(
                &user_space.page_table,
                &mut memory_set.page_table,
                _child_pid,
            )?));
        }
        Ok(memory_set)
    }
    ///Refresh TLB with `sfence.vma`
    pub fn activate(&self) {
        let satp = self.page_table.token();
        unsafe {
            satp::write(satp::Satp::from_bits(satp));
            asm!("sfence.vma");
        }
    }
    ///Translate throuth pagetable
    pub fn translate(&self, vpn: VirtPageNum) -> Option<PageTableEntry> {
        self.page_table.translate(vpn)
    }
    #[cfg(feature = "disk-suite")]
    fn release_image_pages(&mut self) {
        for area in &self.areas {
            if area.map_type == MapType::PrivateImage {
                self.page_table
                    .release_private_range(area.vpn_range.get_start(), area.vpn_range.get_end());
            }
        }
    }

    ///Remove all `MapArea`
    pub fn recycle_data_pages(&mut self) {
        #[cfg(feature = "disk-suite")]
        {
            crate::trap::leave_resident();
            self.release_image_pages();
        }
        self.areas.clear();
        #[cfg(feature = "disk-suite")]
        if let Some(vm) = self.guest_vm.take() {
            vm.release(&mut self.page_table);
        }
    }

    #[cfg(feature = "disk-suite")]
    pub(crate) fn linux_vm_syscall(&mut self, id: usize, args: [usize; 6]) -> isize {
        match self.guest_vm.as_deref_mut() {
            Some(vm) => vm.syscall(&mut self.page_table, id, args),
            None => -38,
        }
    }
}
/// map area structure, controls a contiguous piece of virtual memory
pub struct MapArea {
    vpn_range: VPNRange,
    data_frames: Vec<FrameTracker>,
    map_type: MapType,
    map_perm: MapPermission,
    #[cfg(feature = "disk-suite")]
    image_file: Option<ImageFilePages>,
}

#[cfg(feature = "disk-suite")]
#[derive(Clone, Copy)]
struct ImageFilePages {
    offset: usize,
    end: usize,
    object: crate::disk::MapObject,
}

#[cfg(feature = "disk-suite")]
pub(super) fn image_prot(table: &PageTable, addr: usize) -> u8 {
    let entry = table
        .translate(VirtAddr::from(addr).floor())
        .expect("user image page");
    let flags = entry.flags();
    u8::from(flags.contains(PTEFlags::R))
        | u8::from(flags.contains(PTEFlags::W) || entry.private_write_allowed()) << 1
        | u8::from(flags.contains(PTEFlags::X)) << 2
}

impl MapArea {
    pub fn new(
        start_va: VirtAddr,
        end_va: VirtAddr,
        map_type: MapType,
        map_perm: MapPermission,
    ) -> Self {
        let start_vpn: VirtPageNum = start_va.floor();
        let end_vpn: VirtPageNum = end_va.ceil();
        Self {
            vpn_range: VPNRange::new(start_vpn, end_vpn),
            data_frames: Vec::new(),
            map_type,
            map_perm,
            #[cfg(feature = "disk-suite")]
            image_file: None,
        }
    }
    pub fn from_another(another: &Self) -> Self {
        Self {
            vpn_range: VPNRange::new(another.vpn_range.get_start(), another.vpn_range.get_end()),
            data_frames: Vec::new(),
            map_type: another.map_type,
            map_perm: another.map_perm,
            #[cfg(feature = "disk-suite")]
            image_file: another.image_file,
        }
    }
    pub fn map(&mut self, page_table: &mut PageTable) {
        if self.map_type == MapType::Framed {
            let pages = self.vpn_range.get_end().0 - self.vpn_range.get_start().0;
            self.data_frames.reserve_exact(pages);
        }
        let flags = PTEFlags::from_bits(self.map_perm.bits).unwrap();
        for vpn in self.vpn_range {
            let ppn = match self.map_type {
                MapType::Identical => PhysPageNum(vpn.0),
                #[cfg(feature = "disk-suite")]
                MapType::PrivateImage => {
                    page_table.map_private_image(vpn, flags, 0, &[], None);
                    continue;
                }
                MapType::Framed => {
                    let frame = frame_alloc().unwrap();
                    let ppn = frame.ppn;
                    self.data_frames.push(frame);
                    ppn
                }
            };
            page_table.map(vpn, ppn, flags);
        }
    }
    pub fn unmap(&mut self, page_table: &mut PageTable) {
        for vpn in self.vpn_range {
            #[cfg(feature = "disk-suite")]
            if self.map_type == MapType::PrivateImage {
                page_table.unmap_private(vpn);
                continue;
            }
            page_table.unmap(vpn);
        }
        self.data_frames.clear();
    }
    /// data: start-aligned but maybe with shorter length
    /// assume that all frames were cleared before
    pub fn copy_data(&mut self, page_table: &PageTable, data: &[u8]) {
        assert_eq!(self.map_type, MapType::Framed);
        let mut start: usize = 0;
        let mut current_vpn = self.vpn_range.get_start();
        let len = data.len();
        loop {
            let src = &data[start..len.min(start + PAGE_SIZE)];
            let dst = &mut page_table
                .translate(current_vpn)
                .unwrap()
                .ppn()
                .get_bytes_array()[..src.len()];
            dst.copy_from_slice(src);
            start += PAGE_SIZE;
            if start >= len {
                break;
            }
            current_vpn.step();
        }
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
/// map type for memory set: identical or framed
pub enum MapType {
    Identical,
    Framed,
    #[cfg(feature = "disk-suite")]
    PrivateImage,
}

bitflags! {
    /// map permission corresponding to that in pte: `R W X U`
    pub struct MapPermission: u8 {
        ///Readable
        const R = 1 << 1;
        ///Writable
        const W = 1 << 2;
        ///Excutable
        const X = 1 << 3;
        ///Accessible in U mode
        const U = 1 << 4;
    }
}

#[allow(unused)]
///Check PageTable running correctly
pub fn remap_test() {
    let mut kernel_space = KERNEL_SPACE.exclusive_access();
    let mid_text: VirtAddr = ((linker_symbol_addr!(stext) + linker_symbol_addr!(etext)) / 2).into();
    let mid_rodata: VirtAddr =
        ((linker_symbol_addr!(srodata) + linker_symbol_addr!(erodata)) / 2).into();
    let mid_data: VirtAddr = ((linker_symbol_addr!(sdata) + linker_symbol_addr!(edata)) / 2).into();
    assert!(
        !kernel_space
            .page_table
            .translate(mid_text.floor())
            .unwrap()
            .writable(),
    );
    assert!(
        !kernel_space
            .page_table
            .translate(mid_rodata.floor())
            .unwrap()
            .writable(),
    );
    assert!(
        !kernel_space
            .page_table
            .translate(mid_data.floor())
            .unwrap()
            .executable(),
    );
    println!("remap_test passed!");
}
