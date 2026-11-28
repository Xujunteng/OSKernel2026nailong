// SPDX-License-Identifier: GPL-3.0-only
//! The RV64 Linux rt_sigframe: siginfo followed by ucontext, as defined by the
//! Linux RISC-V UAPI asm/{ucontext,sigcontext,ptrace}.h. All offsets are bytes.
use crate::mm::{
    SIGNAL_RETURN_ADDR, UserAccess, copy_to_user, translated_byte_buffer, user_instruction,
};
use crate::trap::TrapContext;

const UCONTEXT: usize = 128;
const MASK: usize = UCONTEXT + 40;
const GREGS: usize = UCONTEXT + 176;
const FPREGS: usize = GREGS + 32 * 8;
const FCSR: usize = FPREGS + 32 * 8;
const FRAME_SIZE: usize = FPREGS + 528; // RV64 union __riscv_fp_state, aligned to 16
const EFAULT: isize = -14;

fn get_word(frame: &[u8], offset: usize) -> usize {
    usize::from_ne_bytes(frame[offset..offset + 8].try_into().unwrap())
}

fn put_word(frame: &mut [u8], offset: usize, word: usize) {
    frame[offset..offset + 8].copy_from_slice(&word.to_ne_bytes());
}

pub(super) fn install(
    cx: &mut TrapContext,
    token: usize,
    signum: usize,
    info: &[u8; 128],
    handler: usize,
    restorer: Option<usize>,
    old_mask: u64,
) -> Result<(), isize> {
    let restorer = restorer.unwrap_or(SIGNAL_RETURN_ADDR);
    if !user_instruction(token, handler) || !user_instruction(token, restorer) {
        return Err(EFAULT);
    }
    let address = cx.x[2].checked_sub(FRAME_SIZE).ok_or(EFAULT)? & !15;
    let mut frame = [0u8; FRAME_SIZE];
    frame[..UCONTEXT].copy_from_slice(info);
    frame[UCONTEXT + 24..UCONTEXT + 28].copy_from_slice(&2i32.to_ne_bytes()); // SS_DISABLE
    frame[MASK..MASK + 8].copy_from_slice(&old_mask.to_ne_bytes());
    put_word(&mut frame, GREGS, cx.sepc);
    for reg in 1..32 {
        put_word(&mut frame, GREGS + 8 * reg, cx.x[reg]);
    }
    for (dst, value) in frame[FPREGS..FCSR]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(cx.fp)
    {
        dst.copy_from_slice(&value.to_ne_bytes());
    }
    frame[FCSR..FCSR + 4].copy_from_slice(&cx.fcsr.to_ne_bytes());

    // Validate all destination pages before publishing any bytes or changing
    // the interrupted context. The frame lives on the target thread's stack.
    copy_to_user(token, address as *mut u8, &frame).ok_or(EFAULT)?;
    cx.x[1] = restorer;
    cx.x[2] = address;
    cx.x[10] = signum;
    cx.x[11] = address;
    cx.x[12] = address + UCONTEXT;
    cx.sepc = handler;
    Ok(())
}

pub(super) fn restore(cx: &mut TrapContext, token: usize) -> Result<u64, isize> {
    let address = cx.x[2];
    if !address.is_multiple_of(16) {
        return Err(EFAULT);
    }
    let mut frame = [0u8; FRAME_SIZE];
    let chunks = translated_byte_buffer(token, address as *const u8, FRAME_SIZE, UserAccess::Read)
        .ok_or(EFAULT)?;
    let mut output = frame.as_mut_slice();
    for (source, len) in chunks {
        let (bytes, remaining) = output.split_at_mut(len);
        // SAFETY: translation checked the entire readable user range, disjoint
        // from this kernel-local array. This single hart does not schedule here.
        unsafe { core::ptr::copy_nonoverlapping(source, bytes.as_mut_ptr(), len) };
        output = remaining;
    }
    let pc = get_word(&frame, GREGS);
    if !user_instruction(token, pc) || frame[FPREGS + 516..].iter().any(|&b| b != 0) {
        return Err(EFAULT);
    }
    // Only user register fields are exported/restored. Never take sstatus,
    // the supervisor stack, the kernel page table or a trap entry from userspace.
    cx.sepc = pc;
    for reg in 1..32 {
        cx.x[reg] = get_word(&frame, GREGS + 8 * reg);
    }
    for (dst, bytes) in cx.fp.iter_mut().zip(frame[FPREGS..FCSR].as_chunks::<8>().0) {
        *dst = u64::from_ne_bytes(*bytes);
    }
    cx.fcsr = u32::from_ne_bytes(frame[FCSR..FCSR + 4].try_into().unwrap()) & 0xff;
    Ok(get_word(&frame, MASK) as u64)
}
