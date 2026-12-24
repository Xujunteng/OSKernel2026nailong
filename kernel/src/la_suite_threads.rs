// SPDX-License-Identifier: GPL-3.0-only
//! Blocking Linux waits and lifetime of threads sharing one suite address space.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FutexKey {
    Process {
        group: usize,
        address: usize,
        private: bool,
    },
    Shared(usize),
    File(crate::vfs::FileIdentity, usize),
    Sysv {
        id: i32,
        offset: usize,
    },
}

fn futex_key(group: usize, address: usize, private: bool) -> Result<FutexKey, isize> {
    if !address.is_multiple_of(4) {
        return Err(-22);
    }
    let (physical, _) = user_chunk(address, false).ok_or(-14isize)?;
    if !private && suite_vm::shared_page(address) {
        if let Some((id, offset)) = suite_vm::shm::futex_identity(address) {
            return Ok(FutexKey::Sysv { id, offset });
        }
        if let Some((file, offset)) = suite_vm::file_futex_identity(address) {
            return Ok(FutexKey::File(file, offset));
        }
        return Ok(FutexKey::Shared(physical as usize));
    }
    Ok(FutexKey::Process {
        group,
        address,
        private,
    })
}

fn word<const N: usize>(address: usize) -> Result<[u8; N], isize> {
    let mut bytes = [0; N];
    UserMemory::load(address, &mut bytes)?;
    Ok(bytes)
}

const WAIT: u32 = 0;
const WAKE: u32 = 1;
const REQUEUE: u32 = 3;
const WAIT_BITSET: u32 = 9;
const WAKE_BITSET: u32 = 10;
const PRIVATE: u32 = 128;
const CLOCK_REALTIME: u32 = 256;

/// Keep the realtime target through wakeups and futex requeues. glibc
/// supplies an absolute timespec to WAIT_BITSET, even on the realtime clock.
fn futex_deadline(request: usize, op: u32, hz: u64) -> Result<clock::Deadline, isize> {
    use crate::linux_sleep::{read_timespec, ticks};
    if request == 0 {
        return Ok(clock::Deadline::counter(u64::MAX));
    }
    let time = read_timespec(request, UserMemory::load)?;
    if op & CLOCK_REALTIME != 0 {
        return clock::Deadline::wall(time, hz, false);
    }
    let ticks = ticks(time, hz)?;
    Ok(clock::Deadline::counter(if op & !PRIVATE == WAIT {
        constant_clock::ticks().saturating_add(ticks)
    } else {
        ticks
    }))
}

impl Tasks<'_> {
    // 向量等待按命中键在原数组中的下标返回。唤醒计数按任务计算，
    // 同一任务即使含有重复键也只能恢复一次。重排队只改变后续等待的位置。
    fn wake_futex(
        &mut self,
        key: FutexKey,
        count: usize,
        wake_mask: u32,
        requeue: Option<(FutexKey, usize)>,
    ) -> usize {
        let mut woken = 0;
        let mut moved = 0;
        for slot in self.used_slots() {
            let task = &mut self.slots[slot];
            if let State::Futex {
                key: from,
                mask,
                deadline,
            } = task.state
                && mask & wake_mask != 0
            {
                let index = if let Some(keys) = &task.futex_vector {
                    let Some(index) = keys.iter().position(|k| *k == key) else {
                        continue;
                    };
                    index
                } else if from == key {
                    0
                } else {
                    continue;
                };
                if woken < count {
                    task.context.regs[4] = index;
                    task.make_ready();
                    woken += 1;
                } else if let Some((to, limit)) = requeue
                    && moved < limit
                {
                    if let Some(keys) = &mut task.futex_vector {
                        keys[index] = to;
                    } else {
                        task.state = State::Futex {
                            key: to,
                            mask,
                            deadline,
                        };
                    }
                    moved += 1;
                }
            }
        }
        // A requeue alone changes neither the task state nor its deadline.
        // A wake must expose all matching tasks to the very next selection.
        if woken != 0 {
            self.quiet.clear();
        }
        woken + moved
    }

    fn waitv(&mut self, args: [usize; 6], hz: u64) -> Result<Option<isize>, isize> {
        let count = crate::linux_waitv::validate(args)?;
        let op = WAIT_BITSET
            | if args[4] as u32 == 0 {
                CLOCK_REALTIME
            } else {
                0
            };
        let mut deadline = futex_deadline(args[3], op, hz)?;
        let group = self.slots[self.active].vm;
        let keys =
            crate::linux_waitv::collect(args[0], count, UserMemory::load, |addr, private| {
                let key = futex_key(group, addr, private)?;
                Ok((key, u32::from_le_bytes(word(addr)?)))
            })?;
        if deadline.expired(constant_clock::ticks(), hz) {
            return Err(-110);
        }
        // The guest is single-core. No other user task can modify a word
        // between the last comparison and publishing this wait.
        let task = &mut self.slots[self.active];
        task.complete_syscall(0);
        task.state = State::Futex {
            key: keys[0],
            mask: u32::MAX,
            deadline,
        };
        task.futex_vector = Some(keys.into_boxed_slice());
        Ok(None)
    }

    fn futex(&mut self, args: [usize; 6], hz: u64) -> Result<Option<isize>, isize> {
        let [addr, op, val, arg4, addr2, val3] = args;
        let op = op as u32;
        let private = op & PRIVATE != 0;
        let command = op & !(PRIVATE | CLOCK_REALTIME);
        if op & CLOCK_REALTIME != 0 && command != WAIT_BITSET {
            return Err(-38);
        }
        let mask = if matches!(command, WAIT_BITSET | WAKE_BITSET) {
            val3 as u32
        } else {
            u32::MAX
        };
        let group = self.slots[self.active].vm;
        match command {
            WAIT | WAIT_BITSET => {
                // Linux reads the timespec before checking the mask or futex word.
                let mut deadline = futex_deadline(arg4, op, hz)?;
                if mask == 0 {
                    return Err(-22);
                }
                let key = futex_key(group, addr, private)?;
                if u32::from_le_bytes(word(addr)?) != val as u32 {
                    return Err(-11);
                }
                if deadline.expired(constant_clock::ticks(), hz) {
                    return Err(-110);
                }
                let task = &mut self.slots[self.active];
                task.complete_syscall(0);
                task.state = State::Futex {
                    key,
                    mask,
                    deadline,
                };
                Ok(None)
            }
            WAKE | WAKE_BITSET => {
                if mask == 0 {
                    return Err(-22);
                }
                let key = futex_key(group, addr, private)?;
                // The legacy futex syscall checks its signed wake count only
                // after waking the first matching waiter.
                let count = (val as i32).max(1) as usize;
                Ok(Some(self.wake_futex(key, count, mask, None) as isize))
            }
            REQUEUE => {
                if (val as i32) < 0 || (arg4 as i32) < 0 {
                    return Err(-22);
                }
                let key = futex_key(group, addr, private)?;
                let to = futex_key(group, addr2, private)?;
                Ok(Some(self.wake_futex(
                    key,
                    val as u32 as usize,
                    u32::MAX,
                    Some((to, arg4 as u32 as usize)),
                ) as isize))
            }
            _ => Err(-38),
        }
    }

    pub(super) fn take_waited(&mut self, mask: u64, info: usize) -> Result<Option<isize>, isize> {
        let task = &self.slots[self.active];
        if let Some(sig) = task
            .signals
            .waited(mask, self.slots[task.group].shared_pending.mask)
        {
            let sender = self.pending_queue(self.active, sig).info(sig);
            self.consume_pending(self.active, sig);
            if info != 0 {
                let mut bytes = [0; 128];
                sender.write(sig, &mut bytes);
                UserMemory::store(info, &bytes)?;
            }
            return Ok(Some(sig as isize));
        }
        Ok(None)
    }

    fn sigtimedwait(&mut self, args: [usize; 6], hz: u64) -> Result<Option<isize>, isize> {
        let [set, info, timeout, size, ..] = args;
        if size != 8 {
            return Err(-22);
        }
        let mask = u64::from_le_bytes(word(set)?);
        let now = constant_clock::ticks();
        let deadline = if timeout != 0 {
            crate::linux_sleep::deadline(timeout, now, hz, UserMemory::load)?
        } else {
            u64::MAX
        };
        if let Some(signal) = self.take_waited(mask, info)? {
            return Ok(Some(signal));
        }
        if now >= deadline {
            return Err(-11);
        }
        self.slots[self.active].state = State::SignalWait { mask, deadline };
        Ok(None)
    }

    pub(super) fn thread_syscall(&mut self, id: usize, args: [usize; 6], hz: u64) -> Option<isize> {
        let task = &mut self.slots[self.active];
        let result = match id {
            98 => self.futex(args, hz),
            449 => self.waitv(args, hz),
            99 if args[1] != 24 => Err(-22),
            99 => {
                task.robust = args[0];
                Ok(Some(0))
            }
            100 => {
                let tid = if args[0] == 0 { task.id.pid } else { args[0] };
                let Some(other) = self
                    .slots
                    .iter()
                    .find(|t| t.state.is_live() && t.id.pid == tid)
                else {
                    return Some(-3);
                };
                UserMemory::store(args[2], &24usize.to_le_bytes())
                    .and_then(|()| UserMemory::store(args[1], &other.robust.to_le_bytes()))
                    .map(|()| Some(0))
            }
            113 => {
                let raw = match args[0] as i32 {
                    id @ (0 | 1 | 4..=9 | 11) => clock::sample(id, hz),
                    2 | 3 => {
                        let ticks = if args[0] as i32 == 3 {
                            u128::from(task.thread_cpu.user) + u128::from(task.thread_cpu.system)
                        } else {
                            let cpu = self.process_cpu[task.group];
                            u128::from(cpu.user) + u128::from(cpu.system)
                        };
                        Some((ticks * 1_000_000_000 / u128::from(hz)) as u64)
                    }
                    _ => return Some(-22),
                };
                let Some(ns) = raw else { return Some(-5) };
                UserMemory::store(args[1], &clock::timespec(ns)).map(|()| Some(0))
            }
            137 => self.sigtimedwait(args, hz),
            _ => unreachable!(),
        };
        result.unwrap_or_else(Some)
    }

    fn release_lock(
        &mut self,
        slot: usize,
        link: usize,
        offset: isize,
        pending: bool,
    ) -> Option<()> {
        if link & 1 != 0 {
            return Some(());
        } // PI locks require a different ownership protocol.
        let addr = link.checked_add_signed(offset)?;
        let key = futex_key(self.slots[slot].vm, addr, false).ok()?;
        let value = u32::from_le_bytes(word(addr).ok()?);
        let owner = value & 0x3fff_ffff;
        if owner == self.slots[slot].id.pid as u32 {
            let died = (value & 0x8000_0000) | 0x4000_0000;
            UserMemory::store(addr, &died.to_le_bytes()).ok()?;
            if value >> 31 == 0 {
                return Some(());
            }
        } else if !(pending && owner == 0) {
            return Some(());
        }
        self.wake_futex(key, 1, u32::MAX, None);
        Some(())
    }

    // 先取走退出线程登记的链表头，避免重复执行退出清理。链表属于用户空间，
    // 每个后继地址都要单独读取，前一节点可读不能证明余下链表也可读。
    fn robust_exit(&mut self, slot: usize) -> Option<()> {
        let head = core::mem::take(&mut self.slots[slot].robust);
        if head == 0 {
            return Some(());
        }
        let bytes = word::<24>(head).ok()?;
        let mut link = usize::from_le_bytes(bytes[..8].try_into().ok()?);
        let offset = isize::from_le_bytes(bytes[8..16].try_into().ok()?);
        let pending = usize::from_le_bytes(bytes[16..].try_into().ok()?);
        for _ in 0..2048 {
            let node = link & !1;
            if node == head {
                break;
            }
            if node == 0 {
                return None;
            }
            let next = word(node).ok()?;
            if node != pending & !1 {
                self.release_lock(slot, link, offset, false)?;
            }
            link = usize::from_le_bytes(next);
        }
        if pending & !1 != 0 {
            self.release_lock(slot, pending, offset, true)?;
        }
        Some(())
    }

    fn clear_worker(&mut self, slot: usize) {
        let group = self.slots[slot].vm;
        self.robust_exit(slot);
        let tid = core::mem::take(&mut self.slots[slot].clear_tid);
        if tid != 0
            && UserMemory::store(tid, &0u32.to_le_bytes()).is_ok()
            && let Ok(key) = futex_key(group, tid, false)
        {
            self.wake_futex(key, 1, u32::MAX, None);
        }
    }

    pub(super) fn exit_task(
        &mut self,
        slot: usize,
        status: i32,
        whole_group: bool,
        space: &mut AddressSpace<'_>,
        fs: &mut SuiteFiles<'_, '_>,
    ) {
        let group = self.slots[slot].group;
        self.quiet.clear(); // Also drops entries for departing thread groups.
        self.posix.exit_thread(group, self.slots[slot].id.pid);
        // An ordinary exit has its exit code in the high byte. For a fatal
        // signal, set the core flag only after the complete file is visible.
        // 完成转储后 wait 状态会带 0x80，页表清理须保留原始信号的判断。
        let signal_requests_core_dump = crate::linux_core::dumps_core(status);
        let status = if signal_requests_core_dump
            && self.slots[group].dumpable
            && let Some(dump) = core_dump::encode(&self.slots[slot], &self.slots[group], status)
            && fs.descriptors.write_core(fs.disk, &dump).is_ok()
        {
            status | 0x80
        } else {
            status
        };
        let files = &mut *fs.descriptors;
        self.slots[slot].futex_vector = None;
        files.cancel_record_lock_wait(self.slots[slot].id.pid);
        files.cancel_fifo_open(self.slots[slot].id.pid);
        // Cleanup operates on the dying group's page tables. The caller enters
        // with this group active, also for a signal delivered to a stopped task.
        self.robust_exit(slot);
        self.slots[slot].signals.pending = Pending::EMPTY;
        let shared = self.used_slots().any(|i| {
            let t = &self.slots[i];
            i != slot
                && t.group == group
                && t.state.is_live()
                && !matches!(t.state, State::Exited(_))
        });
        if shared {
            self.clear_worker(slot);
        }
        let vm = self.slots[group].vm;
        let unique_vm = !self.other_vm_user(group);
        // 普通单进程退出只释放本地址空间的引用。其他进程的驻留页仍由各自
        // 的映射持有。最后一个 COW 共享者可能保留只读项，由写缺页重新检查。
        // 线程、共享地址空间、转储或尚有待刷新的映射时沿用完整失效路径。
        if slot != group
            || shared
            || !unique_vm
            || signal_requests_core_dump
            || !suite_vm::can_park(vm)
        {
            self.parked.fill(None);
        } else {
            for saved in &mut self.parked {
                if *saved == Some(vm) {
                    *saved = None;
                }
            }
        }
        if whole_group && shared {
            for worker in self.used_slots() {
                if worker != group
                    && self.slots[worker].group == group
                    && self.slots[worker].state.is_live()
                {
                    files.cancel_fifo_open(self.slots[worker].id.pid);
                    self.slots[worker].futex_vector = None;
                    self.clear_worker(worker);
                    self.slots[worker].signals.pending = Pending::EMPTY;
                    self.slots[worker].state = State::Free;
                }
            }
        } else if shared {
            // Keep the process and its cwd/root alive. This thread may have
            // detached its descriptor table, even when it is the leader.
            files.exit_task(self.slots[slot].id.pid);
            self.slots[slot].state = if slot == group {
                State::Exited(status)
            } else {
                State::Free
            };
            return;
        } else if slot != group {
            self.slots[slot].state = State::Free;
        }
        let final_status = match self.slots[group].state {
            State::Exited(code) if !whole_group => code,
            _ => status,
        };
        if let Some(parent) = self.slots[group].vfork_parent.take() {
            self.slots[parent].vfork_wait = false;
        }
        if unique_vm {
            suite_vm::exit(space, files);
            image_pool::release(self.slots[group].vm);
        }
        self.finish(group, final_status, files);
    }
}
