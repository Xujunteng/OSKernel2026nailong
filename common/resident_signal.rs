// SPDX-License-Identifier: GPL-3.0-only
//! 在一次非阻塞信号系统调用内复用检查过的用户地址。
//! 新旧参数允许重叠，因此不同时构造指向用户缓冲区的读、写引用。

struct Area {
    address: usize,
    ptr: *mut u8,
}

pub(crate) struct Buffers<const N: usize> {
    input: Option<Area>,
    output: Option<Area>,
}

impl<const N: usize> Buffers<N> {
    // RV 的扩展动作会另读末尾 8 字节。普通动作不能多读取这个字段。
    #[inline]
    pub(crate) fn load(&self, address: usize, dst: &mut [u8]) -> Result<(), isize> {
        let area = self.input.as_ref().ok_or(-14isize)?;
        let off = address.checked_sub(area.address).ok_or(-14isize)?;
        if off > N || dst.len() > N - off {
            return Err(-14);
        }
        // SAFETY: 源处于已检查的 N 字节内，目标为独立内核数组。
        unsafe { core::ptr::copy_nonoverlapping(area.ptr.add(off), dst.as_mut_ptr(), dst.len()) };
        Ok(())
    }

    #[inline]
    pub(crate) fn store(&self, address: usize, src: &[u8]) -> Result<(), isize> {
        let area = self.output.as_ref().ok_or(-14isize)?;
        if address != area.address || src.len() > N {
            return Err(-14);
        }
        // SAFETY: 源为独立内核数组，目标处于已检查的可写范围内。
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), area.ptr, src.len()) };
        Ok(())
    }
}

/// 两端都已驻留时才执行操作。调用结束后不保留地址。
///
/// # Safety
/// lookup 必须检查 N 字节的完整权限，返回和内核对象不重叠的正常内存。
/// 单核运行，用户态已经暂停。直到 run 返回前不可切换任务或修改映射。
#[inline]
pub(crate) unsafe fn with_buffers<const N: usize, T>(
    new: usize,
    old: usize,
    mut lookup: impl FnMut(usize, usize, bool) -> Option<*mut u8>,
    run: impl FnOnce(&Buffers<N>) -> T,
) -> Option<T> {
    let mut check = |address, write| {
        if address == 0 {
            Some(None)
        } else {
            let ptr = lookup(address, N, write)?;
            Some(Some(Area { address, ptr }))
        }
    };
    let input = check(new, false)?;
    let output = check(old, true)?;
    Some(run(&Buffers { input, output }))
}
