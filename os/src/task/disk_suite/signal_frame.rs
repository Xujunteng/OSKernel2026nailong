// SPDX-License-Identifier: GPL-3.0-only
//! The RV64 Linux rt_sigframe: siginfo followed by ucontext, as defined by the
//! Linux RISC-V UAPI asm/{ucontext,sigcontext,ptrace}.h. All offsets are bytes.
use crate::linux_altstack::WIRE_SIZE;
use crate::mm::{SIGNAL_RETURN_ADDR, copy_from_user, copy_to_user, user_instruction};
use crate::task::task::TaskControlBlockInner;

const UCONTEXT: usize = 128;
const UC_STACK: usize = UCONTEXT + 16;
const MASK: usize = UC_STACK + WIRE_SIZE;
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
    inner: &mut TaskControlBlockInner,
    signum: usize,
    info: &[u8; 128],
    handler: usize,
    restorer: Option<usize>,
    old_mask: u64,
    use_altstack: bool,
) -> Result<(), isize> {
    let token = inner.get_user_token();
    let cx = inner.get_trap_cx();
    let restorer = restorer.unwrap_or(SIGNAL_RETURN_ADDR);
    if !user_instruction(token, handler) || !user_instruction(token, restorer) {
        return Err(EFAULT);
    }
    let address = inner
        .altstack
        .frame_address(cx.x[2], use_altstack, FRAME_SIZE)
        .ok_or(EFAULT)?;
    let mut frame = [0u8; FRAME_SIZE];
    frame[..UCONTEXT].copy_from_slice(info);
    frame[UC_STACK..MASK].copy_from_slice(&inner.altstack.encode());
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
    inner.altstack.after_delivery();
    cx.x[1] = restorer;
    cx.x[2] = address;
    cx.x[10] = signum;
    cx.x[11] = address;
    cx.x[12] = address + UCONTEXT;
    cx.sepc = handler;
    Ok(())
}

pub(super) fn restore(inner: &mut TaskControlBlockInner) -> Result<u64, isize> {
    let token = inner.get_user_token();
    let cx = inner.get_trap_cx();
    let address = cx.x[2];
    if !address.is_multiple_of(16) {
        return Err(EFAULT);
    }
    let mut frame = [0u8; FRAME_SIZE];
    copy_from_user(token, address as *const u8, &mut frame).ok_or(EFAULT)?;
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
    // Linux restores uc_stack using the interrupted SP. A readable but
    // invalid configuration leaves the current alternate stack in place.
    let _ = inner
        .altstack
        .install(frame[UC_STACK..MASK].try_into().unwrap(), cx.x[2]);
    Ok(get_word(&frame, MASK) as u64)
}
