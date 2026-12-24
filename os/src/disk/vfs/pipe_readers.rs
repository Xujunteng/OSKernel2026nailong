// SPDX-License-Identifier: GPL-3.0-only
//! RV 单核短管道通知。索引只描述当前等待队列，不保存任务引用或用户地址。
use super::{FileState, LocalFdWait, MAX_OPEN_FILES, O_PATH, Object, POLLIN, POLLRDNORM};

impl LocalFdWait {
    /// 普通 read 记录了队列号。单 fd 的 select / poll 需要按等候者的表
    /// 解析，不能按当前写者的 fd 号解析。其余事件仍走原来的 changed。
    pub(crate) fn read_queue(&self, files: &FileState) -> Option<u16> {
        if let Some(queue) = self.pipe_reader {
            return Some(queue);
        }
        let (fd, mask) = self.poll?;
        if fd < 0 || mask & (POLLIN | POLLRDNORM) == 0 {
            return None;
        }
        let slot = files.fd_in(self.table, fd as usize).ok()?.slot();
        let file = files.files[slot].as_ref()?;
        match file.object {
            Object::PipeRead(queue) if file.flags & O_PATH == 0 => u16::try_from(queue).ok(),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PipeWake {
    Scan,
    Quiet,
    Reader(u16),
}

/// 仅当所有等待者都持有私有 fd 表，且每条管道至多有一个等待读者时有效。
/// 挂起的唯一持有者无法同时关闭、重定向或共享该 fd 表。多表中的别名
/// 按底层队列去重，有多个等待读者时直接回退。位图容量与管道池一致。
pub(crate) struct PipeReaders {
    generation: Option<u64>,
    count: usize,
    queues: [u64; (2 * MAX_OPEN_FILES).div_ceil(64)],
}

impl PipeReaders {
    pub(crate) const EMPTY: Self = Self {
        generation: None,
        count: 0,
        queues: [0; (2 * MAX_OPEN_FILES).div_ceil(64)],
    };

    pub(crate) fn reset(&mut self, files: &FileState) {
        self.queues.fill(0);
        self.count = 0;
        self.generation = Some(files.pipes.poll_generation);
    }

    /// 信号、超时或退出可以从原队列中移除等待者。它们不会新增订阅。
    /// 每次插入前和定向唤醒前都对照实际人数，防止先减后增掩盖失效。
    pub(crate) fn insert(&mut self, files: &FileState, wait: &LocalFdWait, previous: usize) {
        if self.generation.is_none() {
            return;
        }
        if self.count == previous
            && self.generation == Some(files.pipes.poll_generation)
            && files.tables[wait.table].users == 1
            && files.tables[wait.table].closed == wait.closed
            && let Some(q) = wait.read_queue(files).map(usize::from)
            && self.queues[q / 64] & (1 << (q % 64)) == 0
        {
            self.queues[q / 64] |= 1 << (q % 64);
            self.count += 1;
        } else {
            self.generation = None;
        }
    }

    /// 必须恰好观察到本次传输引起的就绪变化。只有写操作能让其他
    /// 空读端变为可读。消费字节不会产生 EOF，关闭和复位另行全查。
    pub(crate) fn transfer(
        &mut self,
        files: &FileState,
        count: usize,
        before: u64,
        write: bool,
    ) -> PipeWake {
        let (after, queue) = files.local_poll_generation();
        let Some(id) = queue else {
            return PipeWake::Scan;
        };
        if self.count != count
            || self.generation != Some(before)
            || before.checked_add(1) != Some(after)
        {
            return PipeWake::Scan;
        }
        self.generation = Some(after);
        let q = usize::from(id);
        let mask = 1 << (q % 64);
        if !write || self.queues[q / 64] & mask == 0 {
            return PipeWake::Quiet;
        }
        self.queues[q / 64] &= !mask;
        self.count -= 1;
        PipeWake::Reader(id)
    }
}
