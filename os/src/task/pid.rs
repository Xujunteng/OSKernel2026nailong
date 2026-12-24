//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//!Implementation of [`PidAllocator`]
#[cfg(not(feature = "disk-suite"))]
use crate::config::TRAMPOLINE as STACK_TOP;
use crate::config::{KERNEL_STACK_SIZE, PAGE_SIZE};
use crate::mm::{KERNEL_SPACE, MapPermission, VirtAddr};
use crate::sync::UPSafeCell;
#[cfg(not(feature = "disk-suite"))]
use alloc::vec::Vec;
use lazy_static::*;

#[cfg(feature = "disk-suite")]
mod suite;

/// Linux tasks share one PID/TID namespace bounded by procfs.
#[cfg(feature = "disk-suite")]
pub struct PidAllocator {
    ids: suite::Pool<{ crate::disk::PROC_PID_MAX }>,
}

#[cfg(feature = "disk-suite")]
impl PidAllocator {
    /// Start with the supervisor's PID.
    pub fn new() -> Self {
        Self {
            ids: suite::Pool::new(),
        }
    }

    fn try_alloc(&mut self) -> Option<PidHandle> {
        let (pid, slot) = self.ids.alloc()?;
        // The high supervisor stack window is disjoint from the MMIO
        // window on every board, including the two-root fallback.
        if crate::mm::suite_root::stack(slot, KERNEL_STACK_SIZE, PAGE_SIZE).is_none() {
            self.ids.release(pid, slot);
            return None;
        }
        Some(PidHandle(pid, slot))
    }
}

/// Teaching tasks retain ch5's immediate PID recycling.
#[cfg(not(feature = "disk-suite"))]
pub struct PidAllocator {
    current: usize,
    recycled: Vec<usize>,
}

#[cfg(not(feature = "disk-suite"))]
impl PidAllocator {
    ///Create an empty `PidAllocator`
    pub fn new() -> Self {
        PidAllocator {
            current: 1,
            recycled: Vec::new(),
        }
    }
    fn try_alloc(&mut self) -> Option<PidHandle> {
        if let Some(pid) = self.recycled.pop() {
            return Some(PidHandle(pid));
        }
        let pid = self.current;
        self.current += 1;
        Some(PidHandle(pid))
    }
    ///Recycle a pid
    pub fn dealloc(&mut self, pid: usize) {
        assert!(pid < self.current);
        assert!(
            !self.recycled.contains(&pid),
            "pid {pid} has been deallocated!"
        );
        self.recycled.push(pid);
    }
}

impl PidAllocator {
    ///Allocate a pid
    pub fn alloc(&mut self) -> PidHandle {
        self.try_alloc().expect("boot PID")
    }
}

lazy_static! {
    pub static ref PID_ALLOCATOR: UPSafeCell<PidAllocator> =
        unsafe { UPSafeCell::new(PidAllocator::new()) };
}
///Bind pid lifetime to `PidHandle`
pub struct PidHandle(pub usize, #[cfg(feature = "disk-suite")] usize);

impl PidHandle {
    // Sv39 retains intermediate tables after unmap. Index stacks and shared
    // trap pages by peak simultaneous handles, never by the growing Linux ID.
    pub(super) fn mapping_slot(&self) -> usize {
        #[cfg(feature = "disk-suite")]
        {
            self.1
        }
        #[cfg(not(feature = "disk-suite"))]
        {
            self.0
        }
    }
}

impl Drop for PidHandle {
    fn drop(&mut self) {
        let mut allocator = PID_ALLOCATOR.exclusive_access();
        #[cfg(feature = "disk-suite")]
        allocator.ids.release(self.0, self.mapping_slot());
        #[cfg(not(feature = "disk-suite"))]
        allocator.dealloc(self.0);
    }
}
///Allocate a pid from PID_ALLOCATOR
pub fn pid_alloc() -> PidHandle {
    PID_ALLOCATOR.exclusive_access().alloc()
}

/// Allocate a child PID or report an exhausted process ID space.
pub(super) fn try_pid_alloc() -> Result<PidHandle, isize> {
    PID_ALLOCATOR.exclusive_access().try_alloc().ok_or(-11)
}

/// Return (bottom, top) of a kernel stack in kernel space.
pub fn kernel_stack_position(slot: usize) -> (usize, usize) {
    #[cfg(feature = "disk-suite")]
    {
        crate::mm::suite_root::stack(slot, KERNEL_STACK_SIZE, PAGE_SIZE)
            .expect("allocated supervisor stack slot")
    }
    #[cfg(not(feature = "disk-suite"))]
    {
        let top = STACK_TOP - slot * (KERNEL_STACK_SIZE + PAGE_SIZE);
        (top - KERNEL_STACK_SIZE, top)
    }
}
///Kernelstack for app
pub struct KernelStack {
    slot: usize,
}

impl KernelStack {
    ///Create a kernelstack from pid
    pub fn new(pid_handle: &PidHandle) -> Self {
        let slot = pid_handle.mapping_slot();
        let (kernel_stack_bottom, kernel_stack_top) = kernel_stack_position(slot);
        #[cfg(feature = "disk-suite")]
        if (1..=crate::mm::suite_root::WARM_STACKS).contains(&slot) {
            // SAFETY: the allocator never hands the same live slot to two
            // tasks. These S-only pages have a fixed mapping in all kernel
            // roots and never back a user page. Leave the guard unmapped.
            unsafe {
                let bottom = kernel_stack_bottom as *mut u8;
                if !crate::mm::block_zero::try_pages::<KERNEL_STACK_SIZE>(bottom) {
                    core::ptr::write_bytes(bottom, 0, KERNEL_STACK_SIZE);
                }
            }
            return KernelStack { slot };
        }
        KERNEL_SPACE.exclusive_access().insert_framed_area(
            kernel_stack_bottom.into(),
            kernel_stack_top.into(),
            MapPermission::R | MapPermission::W,
        );
        KernelStack { slot }
    }
    #[allow(unused)]
    ///Push a value on top of kernelstack
    pub fn push_on_top<T>(&self, value: T) -> *mut T
    where
        T: Sized,
    {
        let kernel_stack_top = self.get_top();
        let ptr_mut = (kernel_stack_top - core::mem::size_of::<T>()) as *mut T;
        unsafe {
            *ptr_mut = value;
        }
        ptr_mut
    }
    ///Get the value on the top of kernelstack
    pub fn get_top(&self) -> usize {
        let (_, kernel_stack_top) = kernel_stack_position(self.slot);
        kernel_stack_top
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        #[cfg(feature = "disk-suite")]
        if (1..=crate::mm::suite_root::WARM_STACKS).contains(&self.slot) {
            return;
        }
        #[cfg(feature = "disk-suite")]
        crate::trap::leave_resident();
        let (kernel_stack_bottom, _) = kernel_stack_position(self.slot);
        let kernel_stack_bottom_va: VirtAddr = kernel_stack_bottom.into();
        KERNEL_SPACE
            .exclusive_access()
            .remove_area_with_start_vpn(kernel_stack_bottom_va.into());
        // Flush stale kernel-stack TLB translations before the freed physical
        // frames or the same virtual slot are reused.
        unsafe { core::arch::asm!("sfence.vma") };
    }
}
