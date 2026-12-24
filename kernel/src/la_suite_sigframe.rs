// SPDX-License-Identifier: GPL-3.0-only
//! LoongArch64 Linux rt_sigframe and LSX extension. Only userspace register
//! state is serialized. Kernel trap metadata and privilege stay kernel-owned.
use super::*;

const INFO: usize = 128;
const UC_STACK: usize = INFO + 16;
const MASK: usize = UC_STACK + altstack::WIRE_SIZE;
const MCONTEXT: usize = INFO + 176;
const EXT: usize = MCONTEXT + 272;
const LSX: usize = EXT + 16;
const END: usize = LSX + 528;
const FRAME: usize = END + 16;

// 对齐内核栈上的临时副本，避免逐字节拼接寄存器。用户态仍按原有偏移读写。
#[repr(C, align(16))]
struct FrameBuffer([u8; FRAME]);
const _: () = assert!(FRAME <= PAGE_SIZE);

const LSX_MAGIC: u32 = 0x5358_0001;
pub(super) const RESTORE: usize = STACK_BASE + STACK_BYTES;

#[repr(align(4096))]
struct Restorer([u32; PAGE_SIZE / 4]);
static RESTORER: Restorer = {
    let mut page = [0; PAGE_SIZE / 4];
    page[0] = 0x0280_000b | (139 << 10); // addi.w a7,zero,__NR_rt_sigreturn
    page[1] = 0x002b_0000; // syscall 0
    Restorer(page)
};

pub(in crate::la_user_cpu) fn map_sigreturn(space: &mut AddressSpace<'_>) {
    // SAFETY: this dedicated page contains only the two instructions and
    // padding; it is read/execute only and lives for the entire boot.
    unsafe {
        space.map_user_access(
            RESTORE,
            NonNull::from(&RESTORER.0).cast(),
            true,
            false,
            true,
        )
    }
    .expect("sigreturn trampoline mapping");
}

impl Task {
    pub(super) fn sigsuspend(&mut self, address: usize, size: usize) -> Result<(), isize> {
        if size != size_of::<u64>() {
            return Err(-22);
        }
        let mut mask = [0; 8];
        UserMemory::load(address, &mut mask)?;
        // Install the temporary mask and sleep before another task runs. A
        // signal already pending under the new mask makes this task runnable.
        self.state = State::SignalSuspend {
            old_mask: self.signals.blocked,
        };
        self.signals.restore_mask(u64::from_le_bytes(mask));
        Ok(())
    }

    fn push_frame(
        &mut self,
        signal: usize,
        info: &[u8; INFO],
        action: crate::la_signals::Action,
        return_mask: u64,
    ) -> Result<(), isize> {
        self.frame_state()
            .save(signal, info, action, return_mask, UserMemory::store)
    }

    // 恢复的是一整份被打断的用户现场。常规路径允许按需读取用户页，
    // 状态布局和提交顺序与只处理驻留页的路径共用同一套判断。
    pub(super) fn restore_frame(&mut self) -> Result<(), isize> {
        self.frame_state().restore(UserMemory::load, |_| true)
    }

    fn frame_state(&mut self) -> FrameState<'_> {
        FrameState {
            context: &mut self.context,
            signals: &mut self.signals,
            altstack: &mut self.altstack,
        }
    }
}

// The resident and faultable paths share all ucontext, mask, stack and FP
// handling. A failed save/load/PC check precedes any state change.
pub(super) struct FrameState<'a> {
    pub context: &'a mut Context,
    pub signals: &'a mut Signals,
    pub altstack: &'a mut AltStack,
}

// 只处理当前进程已驻留的私有映射。信号帧最多跨两页，每一页单独核对访问权限。
// 跨页时先检查两段再复制。尾页无效时不能写入首段。返回前不会进入用户态。
fn with_private_frame(
    addr: usize,
    len: usize,
    write: bool,
    mut copy: impl FnMut(*mut u8, core::ops::Range<usize>),
) -> Result<(), isize> {
    if len != FRAME {
        return Err(-14);
    }
    let first = len.min(PAGE_SIZE - addr % PAGE_SIZE);
    let head = resident(addr, first, write).ok_or(-14isize)?;
    if first == len {
        copy(head, 0..first);
    } else {
        let next = addr.checked_add(first).ok_or(-14isize)?;
        let tail = resident(next, len - first, write).ok_or(-14isize)?;
        copy(head, 0..first);
        copy(tail, first..len);
    }
    Ok(())
}

impl FrameState<'_> {
    fn save(
        &mut self,
        signal: usize,
        info: &[u8; INFO],
        action: crate::la_signals::Action,
        return_mask: u64,
        store: impl FnOnce(usize, &[u8]) -> Result<(), isize>,
    ) -> Result<(), isize> {
        let addr = self
            .altstack
            .frame_address(
                self.context.regs[3],
                action.flags & crate::la_signals::SA_ONSTACK != 0,
                FRAME,
            )
            .ok_or(-14isize)?;
        let mut buf = FrameBuffer([0; FRAME]);
        let frame = &mut buf.0;
        let ctx = &self.context;
        frame[..INFO].copy_from_slice(info);
        frame[MASK..MASK + 8].copy_from_slice(&return_mask.to_le_bytes());
        frame[UC_STACK..MASK].copy_from_slice(&self.altstack.encode());
        frame[MCONTEXT..MCONTEXT + 8].copy_from_slice(&ctx.pc.to_le_bytes());
        for (out, reg) in frame[MCONTEXT + 8..MCONTEXT + 264]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip(&ctx.regs)
        {
            *out = reg.to_le_bytes();
        }
        frame[MCONTEXT + 264..MCONTEXT + 268].copy_from_slice(&1u32.to_le_bytes()); // SC_USED_FP
        frame[EXT..EXT + 4].copy_from_slice(&LSX_MAGIC.to_le_bytes());
        frame[EXT + 4..EXT + 8].copy_from_slice(&((END - EXT) as u32).to_le_bytes());
        for (out, reg) in frame[LSX..LSX + 512]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip(ctx.fp.iter().flatten())
        {
            *out = reg.to_le_bytes();
        }
        let fcc = ctx
            .fcc
            .iter()
            .enumerate()
            .fold(0u64, |bits, (i, b)| bits | (u64::from(*b & 1) << (i * 8)));
        frame[LSX + 512..LSX + 520].copy_from_slice(&fcc.to_le_bytes());
        frame[LSX + 520..LSX + 524].copy_from_slice(&ctx.fcsr.to_le_bytes());
        store(addr, frame)?;
        self.altstack.after_delivery();
        let block = if action.flags & 0x4000_0000 != 0 {
            0
        } else {
            1u64 << (signal - 1)
        };
        self.signals
            .restore_mask(self.signals.blocked | action.mask | block);
        self.context.pc = action.handler as usize;
        self.context.regs[1] = RESTORE;
        self.context.regs[3] = addr;
        self.context.regs[4] = signal;
        self.context.regs[5] = addr;
        self.context.regs[6] = addr + INFO;
        Ok(())
    }

    fn restore(
        &mut self,
        load: impl FnOnce(usize, &mut [u8]) -> Result<(), isize>,
        mapped: impl FnOnce(usize) -> bool,
    ) -> Result<(), isize> {
        let mut buf = FrameBuffer([0; FRAME]);
        let frame = &mut buf.0;
        let addr = self.context.regs[3];
        if !addr.is_multiple_of(16) {
            return Err(-14);
        }
        load(addr, frame)?;
        let word = |i: usize| u64::from_le_bytes(frame[i..i + 8].try_into().unwrap());
        let u32_at = |i: usize| u32::from_le_bytes(frame[i..i + 4].try_into().unwrap());
        let pc = word(MCONTEXT) as usize;
        if pc >= crate::la::mm::USER_END
            || !pc.is_multiple_of(4)
            || u32_at(EXT) != LSX_MAGIC
            || u32_at(EXT + 4) as usize != END - EXT
            || u32_at(END) != 0
            || u32_at(END + 4) != 0
            || !mapped(pc)
        {
            return Err(-14);
        }
        for (i, reg) in self.context.regs.iter_mut().enumerate().skip(1) {
            *reg = word(MCONTEXT + 8 + i * 8) as usize;
        }
        self.context.pc = pc;
        for (i, reg) in self.context.fp.iter_mut().flatten().enumerate() {
            *reg = word(LSX + i * 8);
        }
        self.context.fcc = word(LSX + 512).to_le_bytes().map(|b| b & 1);
        self.context.fcsr = u32_at(LSX + 520);
        self.signals.restore_mask(word(MASK));
        // Linux sigreturn uses the restored SP and ignores configuration errors
        // in a readable uc_stack, including EPERM when returning to an outer handler.
        let _ = self.altstack.install(
            frame[UC_STACK..MASK].try_into().unwrap(),
            self.context.regs[3],
        );
        Ok(())
    }

    /// Only for a ready sole thread, no pending signals, handoff or saved
    /// wait mask. The trap supplies the post-syscall PC. Unmapped frames,
    /// job control and disposition changes use the normal dispatch.
    pub(super) fn resident_call(
        &mut self,
        space: &AddressSpace<'_>,
        tgid: usize,
        actions: &Actions,
    ) -> Option<usize> {
        if self.context.regs[11] == 139 {
            self.restore(
                |ptr, bytes| {
                    with_private_frame(ptr, bytes.len(), false, |src, range| {
                        let dst = &mut bytes[range];
                        // SAFETY: 用户页已检查可读，内核临时缓冲区独立且与源等长。
                        unsafe { copy_user_bytes(src, dst.as_mut_ptr(), dst.len()) };
                    })
                },
                |pc| space.user_code(pc),
            )
            .ok()?;
        } else {
            let original = self.context.regs[4];
            let pid = original as i32;
            let signal = self.context.regs[5] as u32 as usize;
            if pid <= 1 || pid as usize != tgid {
                return None;
            }
            if signal == 0 {
                return Some(0);
            }
            if signal >= 32
                || matches!(signal, 9 | 18..=22)
                || self.signals.blocked & (1 << (signal - 1)) != 0
            {
                return None;
            }
            let action = actions.0[signal - 1];
            if action.flags & 0x8000_0000 != 0 || !space.user_code(action.handler as usize) {
                return None;
            }
            let mut wire = [0; INFO];
            SignalInfo::process(tgid).write(signal, &mut wire);
            self.context.regs[4] = 0;
            if self
                .save(signal, &wire, action, self.signals.blocked, |ptr, bytes| {
                    with_private_frame(ptr, bytes.len(), true, |dst, range| {
                        let src = &bytes[range];
                        // SAFETY: 当前用户私有页已检查可写，源位于独立内核栈中。
                        unsafe { copy_user_bytes(src.as_ptr(), dst, src.len()) };
                    })
                })
                .is_err()
            {
                self.context.regs[4] = original;
                return None;
            }
        }
        Some(self.context.regs[4])
    }
}

impl Tasks<'_> {
    /// A synchronous fault belongs to this thread and must enter its handler
    /// before PLV3 retries the faulting instruction.
    pub(super) fn deliver_memory_fault(
        &mut self,
        signal: i32,
        code: i32,
        address: usize,
    ) -> Result<(), i32> {
        let task = &mut self.slots[self.active];
        let group = task.group;
        let sig = signal as usize;
        let action = self.actions[group].0[sig - 1];
        let blocked = task.signals.blocked;
        if action.handler <= 1 || blocked & (1 << (sig - 1)) != 0 {
            return Err(signal);
        }
        let mut info = [0; INFO];
        info[..4].copy_from_slice(&signal.to_le_bytes());
        info[8..12].copy_from_slice(&code.to_le_bytes());
        info[16..24].copy_from_slice(&address.to_le_bytes());
        task.push_frame(sig, &info, action, blocked)
            .map_err(|_| 11)?;
        self.reset_one_shot(group, sig, action);
        Ok(())
    }

    // Only CLONE_VM | CLONE_SIGHAND processes and threads share
    // dispositions. A vfork child borrows memory but copies dispositions.
    pub(super) fn publish_handler(&mut self, group: usize, sig: usize) {
        let vm = self.slots[group].vm;
        let sighand = self.slots[group].sighand;
        let action = self.actions[group].0[sig - 1];
        let bit = 1u64 << (sig - 1);
        // A handler change only concerns live process and thread slots.
        // Avoid touching every unused Task (including its signal frame).
        for slot in self.used_slots() {
            let peer = &mut self.slots[slot];
            // exec separates a still-shared VM. An ordinary fork, vfork,
            // or CLONE_VM without CLONE_SIGHAND creates a new handler set.
            if !peer.state.is_live() || peer.vm != vm || peer.sighand != sighand {
                continue;
            }
            self.actions[peer.group].0[sig - 1] = action;
            peer.signals.apply(&self.actions[peer.group], sig);
            if peer.signals.ignored_mask() & bit != 0 {
                peer.shared_pending.discard(bit);
            }
        }
    }

    fn reset_one_shot(&mut self, group: usize, sig: usize, action: crate::la_signals::Action) {
        if action.flags & 0x8000_0000 != 0 {
            self.actions[group].0[sig - 1] = crate::la_signals::Action::default();
            self.publish_handler(group, sig);
        }
    }

    // A shared signal interrupts only the syscall of its eventual recipient.
    pub(super) fn wake_signal(&mut self, slot: usize, signal: usize) {
        let task = &mut self.slots[slot];
        match task.state {
            // Finish pselect only when this task's user pages are active.
            State::Sleeping(_) if task.select_wait.is_some() => (),
            // A poll deadline may have made the task ready before a shared
            // signal is delivered. The syscall still awaits its retry at the
            // same PC, so a non-restarting handler must see EINTR in both states.
            State::Sleeping(_) | State::Ready if task.retrying_socket() => {
                if task.receive_batch.is_some_and(|b| b.done > 0)
                    || self.actions[task.group].0[signal - 1].flags & 0x1000_0000 == 0
                {
                    task.socket_wait = None;
                    let rc = task.receive_result(-4);
                    task.complete_syscall(rc);
                }
            }
            State::PipeWait(_) | State::LocalIoWait(_) | State::LeaseWait { .. } | State::Ready
                if task.retrying_unix() =>
            {
                if task.receive_batch.is_some_and(|b| b.done > 0)
                    || self.actions[task.group].0[signal - 1].flags & 0x1000_0000 == 0
                {
                    task.unix_wait = None;
                    let rc = task.receive_result(-4);
                    task.complete_syscall(rc);
                }
            }
            // Keep its deadline until this task actually takes a signal.
            State::ClockSleep { .. } => return,
            State::Futex { .. } | State::Sleeping(_) => task.context.regs[4] = -4isize as usize,
            State::PipeWait(_) | State::LocalIoWait(_) | State::Waiting => {
                if self.actions[task.group].0[signal - 1].flags & 0x1000_0000 == 0 {
                    task.complete_syscall(-4);
                }
            }
            State::SignalWait { .. } => task.complete_syscall(-4),
            // Finish after selecting the signal that will actually be delivered.
            State::RecordLockWait(_) => (),
            _ => return,
        }
        task.make_ready();
    }

    pub(super) fn deliver_active(
        &mut self,
        hz: u64,
        files: &mut crate::vfs::FileState,
    ) -> Result<(), i32> {
        let slot = self.active;
        let task = &self.slots[slot];
        let group = task.group;
        if let State::SignalWait { mask, .. } = task.state {
            let address = task.context.regs[5];
            if let Some(result) = self.take_waited(mask, address).transpose() {
                let task = &mut self.slots[slot];
                task.complete_syscall(result.unwrap_or_else(|error| error));
                task.make_ready();
            }
        }
        let task = &self.slots[slot];
        let ignored = task.signals.ignored_mask() & !task.signals.blocked;
        self.slots[group].shared_pending.discard(ignored);
        let shared = self.slots[group].shared_pending.mask;
        let task = &self.slots[slot];
        if let Some(signal) = task.signals.fatal(shared) {
            crate::suite::reportln!(
                "[la-signal] terminate pid={} parent={} signal={} state={:?}",
                task.id.pid,
                task.id.parent_pid,
                signal,
                task.state
            );
            return Err(signal);
        }
        if let Some(sig) = task.signals.caught_ready(shared) {
            self.wake_signal(slot, sig);
            let info = self.pending_queue(slot, sig).info(sig);
            let task = &mut self.slots[slot];
            // A restarted wait after sigreturn resolves a fresh wait4(0) group.
            task.wait_pgid = None;
            task.interrupt_clock_sleep(hz);
            let action = self.actions[task.group].0[sig - 1];
            files.cancel_fifo_open(task.id.pid);
            files.cancel_fanotify_read(task.id.pid);
            if files.cancel_record_lock_wait(task.id.pid) && action.flags & 0x1000_0000 == 0 {
                task.complete_syscall(-4);
            }
            let return_mask = if let State::SignalSuspend { old_mask } = task.state {
                // sigsuspend always returns EINTR, including for SA_RESTART.
                // Keep the temporary mask active during the handler. sigreturn
                // restores the mask from before sigsuspend from its user frame.
                task.complete_syscall(-4);
                task.make_ready();
                old_mask
            } else {
                task.interrupt_select()
            };
            let mut wire = [0; INFO];
            info.write(sig, &mut wire);
            task.push_frame(sig, &wire, action, return_mask)
                .map_err(|_| 11)?;
            if task.handoff_signal.take() == Some(sig) {
                task.handoff_frame = Some(task.context.regs[3]);
            }
            self.consume_pending(slot, sig);
            self.reset_one_shot(group, sig, action);
        }
        Ok(())
    }
}
