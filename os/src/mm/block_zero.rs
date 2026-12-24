// SPDX-License-Identifier: GPL-3.0-only
//! 仅清零内核独占、按页对齐的普通内存。设备内存与用户指针不走此路径。
use core::sync::atomic::{AtomicBool, Ordering};

const BLOCK: usize = 64;
static ENABLED: AtomicBool = AtomicBool::new(false);

core::arch::global_asm!(include_str!("block_zero.S"));

/// 设备树只描述硬件。启动 hart 还要验证 S 态许可和实际清零范围。
pub(crate) fn init(extensions: &[u8], size: &[u8]) {
    if !extensions.ends_with(&[0])
        || !extensions.split(|&v| v == 0).any(|v| v == b"zicboz")
        || size != (BLOCK as u32).to_be_bytes()
    {
        return;
    }
    if probe() {
        ENABLED.store(true, Ordering::Relaxed);
        log::info!("[boot] RV Zicboz enabled, block={}", BLOCK);
    }
}

// 独立栈帧，避免把一整页的临时空间计入后续设备树解析。
#[inline(never)]
fn probe() -> bool {
    #[repr(align(4096))]
    struct Page([u8; 4096]);
    unsafe extern "C" {
        fn __rv_probe_zero(address: *mut u8) -> usize;
    }
    let mut scratch = Page([0xa5; 4096]);
    // SAFETY: 仅在启动阶段、关闭中断、未切换页表时，在独占的页内试一块。
    let ok = unsafe { __rv_probe_zero(scratch.0.as_mut_ptr().add(2048)) };
    let (before, rest) = scratch.0.split_at_mut(2048);
    let (target, after) = rest.split_at_mut(BLOCK);
    ok == 1
        && target.iter().all(|&v| v == 0)
        && before.iter().chain(after.iter()).all(|&v| v == 0xa5)
}

/// 成功时整段清零，失败时没有写入。
///
/// # Safety
/// start 必须指向 SIZE 字节独占可写、按页对齐的普通内存。
#[inline]
pub(crate) unsafe fn try_pages<const SIZE: usize>(start: *mut u8) -> bool {
    const { assert!(SIZE > 0 && SIZE.is_multiple_of(crate::config::PAGE_SIZE)) };
    const { assert!(crate::config::PAGE_SIZE.is_multiple_of(8 * BLOCK)) };
    if !ENABLED.load(Ordering::Relaxed)
        || !(start as usize).is_multiple_of(crate::config::PAGE_SIZE)
    {
        return false;
    }
    for base in (0..SIZE).step_by(8 * BLOCK) {
        for offset in 0..8 {
            // SAFETY: 仅访问已验证的完整 64 字节块，不向两侧对齐或越过保护页。
            unsafe {
                core::arch::asm!(
                    ".option push",
                    ".option arch, +zicboz",
                    "cbo.zero 0({p})",
                    ".option pop",
                    p = in(reg) start.add(base + offset * BLOCK),
                    options(nostack)
                );
            }
        }
    }
    true
}
