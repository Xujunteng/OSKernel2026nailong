//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Memory management implementation
//!
//! SV39 page-based virtual-memory architecture for RV64 systems, and
//! everything about memory management, like frame allocator, page table,
//! map area and memory set, is implemented here.
//!
//! Every task or process has a memory_set to control its virtual memory.
mod address;
#[cfg(feature = "disk-suite")]
pub(crate) mod block_zero;
mod frame_allocator;
mod heap_allocator;
#[cfg(feature = "disk-firstcase")]
mod linux_elf;
#[cfg(feature = "disk-suite")]
pub(crate) use linux_elf::{RV_DISK_STACK_SIZE, SUITE_GID, SUITE_UID};
#[cfg(feature = "disk-suite")]
#[path = "../../../common/linux_vm.rs"]
mod linux_vm;
#[cfg(feature = "disk-suite")]
mod linux_vm_pages;
#[cfg(feature = "disk-suite")]
pub(crate) mod sysv_shm;
#[cfg(feature = "disk-suite")]
pub(crate) use linux_vm_pages::FutexKey;
mod memory_set;
mod page_table;
#[cfg(feature = "disk-suite")]
pub(crate) mod suite_root;
mod user_buffer;

pub use address::{PhysAddr, PhysPageNum, VirtAddr, VirtPageNum};
use address::{StepByOne, VPNRange};
pub use frame_allocator::{FrameTracker, frame_alloc};
#[cfg(feature = "disk-suite")]
pub(crate) use frame_allocator::{frame_memory, select_exec_text};
pub use memory_set::remap_test;
pub use memory_set::{KERNEL_SPACE, MapPermission, MemorySet, TaskAddressSpace};
pub use page_table::PageTableEntry;
use page_table::{PTEFlags, PageTable};
#[cfg(feature = "disk-suite")]
pub(crate) use page_table::{check_user_range, copy_from_user, resident_user_slice, zero_user};
pub(crate) use page_table::{
    copy_to_user, read_user_c_string, translated_byte_buffer, writable_user_byte,
};
pub(crate) use user_buffer::{UserAccess, UserStringError};

#[cfg(feature = "disk-suite")]
pub(crate) use user_buffer::USER_END;

#[cfg(feature = "disk-suite")]
pub(crate) const SIGNAL_RETURN_ADDR: usize = USER_END - crate::config::PAGE_SIZE;

/// Read a core file's stack excerpt and describe its logical ELF segment
/// permissions. Observing a forked stack must not break copy-on-write.
#[cfg(feature = "disk-suite")]
pub(crate) fn copy_core_stack(token: usize, address: usize, output: &mut [u8]) -> Option<u32> {
    copy_from_user(token, address as *const u8, output)?;
    let pte = PageTable::from_token(token).translate(VirtAddr::from(address).floor())?;
    let writable = pte.writable() || pte.private_write_allowed();
    Some(4 | (u32::from(writable) << 1) | u32::from(pte.executable()))
}

/// One resident socket fragment, valid only on the stopped, owning hart.
/// A deferred or read-only COW page takes the ordinary fault-capable path.
#[cfg(feature = "disk-suite")]
pub(crate) fn socket_fragment(
    token: usize,
    ptr: usize,
    len: usize,
    access: UserAccess,
) -> Option<*mut u8> {
    use crate::config::PAGE_SIZE;
    let va = VirtAddr::from(ptr);
    if len == 0 || len > PAGE_SIZE - va.page_offset() {
        return None;
    }
    user_buffer::user_buffer_end(ptr, len)?;
    let leaf = PageTable::from_token(token).translate(va.floor())?;
    if !access.allows(leaf.flags().bits()) {
        return None;
    }
    let page: PhysAddr = leaf.ppn().into();
    Some((usize::from(page) + va.page_offset()) as *mut u8)
}

/// Direct file I/O must not resolve deferred file pages or write faults
/// under a borrow of the file cache. Inspect permissions without changing PTEs.
#[cfg(feature = "disk-suite")]
pub(crate) fn resident_user_buffer(
    token: usize,
    start: usize,
    len: usize,
    access: UserAccess,
) -> bool {
    let Some(end) = user_buffer::user_buffer_end(start, len) else {
        return false;
    };
    let table = PageTable::from_token(token);
    let page = crate::config::PAGE_SIZE;
    (start & !(page - 1)..end).step_by(page).all(|addr| {
        table
            .translate(VirtAddr::from(addr).floor())
            .is_some_and(|pte| access.allows(pte.flags().bits()))
    })
}

/// Checked direct-map pointer into one resident user page. The pointer
/// must not outlive the current non-preemptible operation. Never upgrade
/// COW, fault in a deferred page, or use this to span two mappings.
#[cfg(feature = "disk-suite")]
pub(crate) fn resident_ptr(
    token: usize,
    start: usize,
    len: usize,
    access: UserAccess,
) -> Option<*mut u8> {
    let page = crate::config::PAGE_SIZE;
    if len == 0 || len > page - start % page {
        return None;
    }
    user_buffer::user_buffer_end(start, len)?;
    let pte = PageTable::from_token(token).translate(VirtAddr::from(start).floor())?;
    access
        .allows(pte.flags().bits())
        .then(|| (usize::from(pte.ppn()) * page + start % page) as *mut u8)
}

#[cfg(feature = "disk-suite")]
pub(crate) fn user_instruction(token: usize, address: usize) -> bool {
    address.is_multiple_of(2)
        && user_buffer::user_buffer_end(address, 2).is_some()
        && PageTable::from_token(token)
            .translate(VirtAddr::from(address).floor())
            .is_some_and(|pte| {
                pte.flags()
                    .contains(PTEFlags::V | PTEFlags::U | PTEFlags::X)
            })
}

/// The temporary root shares leaf tables with the original user root.
/// Avoid reclaim here. The full fault handler owns memory pressure and files.
#[cfg(feature = "disk-suite")]
pub(crate) fn inline_zero_store(token: usize, address: usize) -> bool {
    user_buffer::user_buffer_end(address, 1).is_some()
        && PageTable::from_token(token).resolve_zero_store(VirtAddr::from(address).floor())
}

/// The fault handler has switched to the kernel root. __restore performs
/// an sfence.vma before retrying the user instruction.
#[cfg(feature = "disk-suite")]
pub(crate) fn handle_user_page_fault(token: usize, address: usize, access: u8) -> bool {
    if user_buffer::user_buffer_end(address, 1).is_none() {
        return false;
    }
    let vpn = VirtAddr::from(address).floor();
    let table = PageTable::from_token(token);
    let required = match access {
        1 => return table.read_fault(vpn),
        2 => PTEFlags::W,
        4 => PTEFlags::X,
        _ => return false,
    };
    table.resolve_file(vpn, required)
        || (required == PTEFlags::W && table.resolve_private_store(vpn))
}

/// initiate heap allocator, frame allocator and kernel space
pub fn init() {
    heap_allocator::init_heap();
    frame_allocator::init_frame_allocator();
    KERNEL_SPACE.exclusive_access().activate();
}
