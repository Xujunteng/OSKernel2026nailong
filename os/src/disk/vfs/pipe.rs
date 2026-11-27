// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart pipe queues. The scheduler consumes WouldBlock after releasing the fd lock.
use super::Result;

const EAGAIN: isize = -11;
const EPIPE: isize = -32;
const SLOTS: usize = 8;
pub(super) const PIPE_BUF: usize = 4096;

struct Queue {
    reader: bool,
    writer: bool,
    head: usize,
    count: usize,
    bytes: [u8; PIPE_BUF],
}

impl Queue {
    const EMPTY: Self = Self {
        reader: false,
        writer: false,
        head: 0,
        count: 0,
        bytes: [0; PIPE_BUF],
    };
}

pub(super) struct Pipes([Queue; SLOTS]);

pub(super) enum Transfer {
    Ready(Result<usize>),
    WouldBlock,
}

impl Transfer {
    pub(super) fn isolated(self) -> Result<usize> {
        match self {
            Self::Ready(result) => result,
            // This profile has one runnable Linux process. Sleeping needs
            // registration and wake-up from the multi-process scheduler.
            Self::WouldBlock => Err(super::ENOSYS),
        }
    }
}

impl Pipes {
    pub(super) const fn new() -> Self {
        Self([const { Queue::EMPTY }; SLOTS])
    }

    pub(super) fn reset(&mut self) {
        for queue in &mut self.0 {
            queue.reader = false;
            queue.writer = false;
            queue.count = 0;
            queue.head = 0;
        }
    }

    pub(super) fn free(&self) -> Option<usize> {
        self.0
            .iter()
            .position(|queue| !queue.reader && !queue.writer)
    }

    pub(super) fn activate(&mut self, index: usize) {
        let queue = &mut self.0[index];
        assert!(!queue.reader && !queue.writer);
        queue.reader = true;
        queue.writer = true;
        queue.head = 0;
        queue.count = 0;
    }

    pub(super) fn close(&mut self, index: usize, reader: bool) {
        let queue = &mut self.0[index];
        if reader {
            queue.reader = false;
        } else {
            queue.writer = false;
        }
    }

    pub(super) fn events(&self, index: usize, read: bool) -> (u16, u16) {
        let queue = &self.0[index];
        if read {
            (
                u16::from(queue.count != 0) * (super::POLLIN | super::POLLRDNORM),
                if queue.writer { 0 } else { super::POLLHUP },
            )
        } else {
            (
                u16::from(queue.count < PIPE_BUF) * (super::POLLOUT | super::POLLWRNORM),
                if queue.reader { 0 } else { super::POLLERR },
            )
        }
    }

    pub(super) fn peek(&self, index: usize, output: &mut [u8], nonblock: bool) -> Transfer {
        let queue = &self.0[index];
        let count = output.len().min(queue.count);
        if count == 0 && !output.is_empty() && queue.writer {
            return if nonblock {
                Transfer::Ready(Err(EAGAIN))
            } else {
                Transfer::WouldBlock
            };
        }
        let first = count.min(PIPE_BUF - queue.head);
        output[..first].copy_from_slice(&queue.bytes[queue.head..queue.head + first]);
        output[first..count].copy_from_slice(&queue.bytes[..count - first]);
        Transfer::Ready(Ok(count))
    }

    pub(super) fn consume(&mut self, index: usize, count: usize) {
        let queue = &mut self.0[index];
        assert!(count <= queue.count);
        queue.count -= count;
        queue.head = (queue.head + count) % PIPE_BUF;
    }

    pub(super) fn push(
        &mut self,
        index: usize,
        bytes: &[u8],
        nonblock: bool,
        large: bool,
    ) -> Transfer {
        if bytes.is_empty() {
            return Transfer::Ready(Ok(0));
        }
        let queue = &mut self.0[index];
        if !queue.reader {
            return Transfer::Ready(Err(EPIPE));
        }
        let count = bytes.len().min(PIPE_BUF - queue.count);
        if count == 0 || (!large && count != bytes.len()) {
            return if nonblock {
                Transfer::Ready(Err(EAGAIN))
            } else {
                Transfer::WouldBlock
            };
        }
        let end = (queue.head + queue.count) % PIPE_BUF;
        let first = count.min(PIPE_BUF - end);
        queue.bytes[end..end + first].copy_from_slice(&bytes[..first]);
        queue.bytes[..count - first].copy_from_slice(&bytes[first..count]);
        queue.count += count;
        Transfer::Ready(Ok(count))
    }
}
