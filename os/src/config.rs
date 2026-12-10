//! Source: rCore-Tutorial-v3/ch5@a55bd5598a19cd5878af9bd8211540cff48dd4d1, GPL-3.0.
//! Imported/adapted 2026-11-17; modification details in THIRD_PARTY.md.
//! Constants used in rCore
pub const USER_STACK_SIZE: usize = 4096 * 2;
#[cfg(not(feature = "disk-suite"))]
pub const KERNEL_STACK_SIZE: usize = 4096 * 2;
// The disk suite can nest VFS path scratch with checked EXT4 directory
// buffers during mount. Keep a guard page below the larger suite stack.
#[cfg(feature = "disk-suite")]
pub const KERNEL_STACK_SIZE: usize = 64 * 1024;
/// Size of the kernel heap.
#[cfg(not(feature = "disk-suite"))]
pub const KERNEL_HEAP_SIZE: usize = 0x20_0000;
/// Disk-suite task metadata, page tracking, and physical-frame recycle storage.
#[cfg(feature = "disk-suite")]
pub const KERNEL_HEAP_SIZE: usize = 32 * 1024 * 1024;

pub const PAGE_SIZE: usize = 0x1000;
pub const PAGE_SIZE_BITS: usize = 0xc;

pub const TRAMPOLINE: usize = usize::MAX - PAGE_SIZE + 1;
pub const TRAP_CONTEXT: usize = TRAMPOLINE - PAGE_SIZE;

pub use crate::board::MMIO;
