// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart pipe queues. The scheduler consumes WouldBlock after releasing the fd lock.

const EAGAIN: isize = -11;
const EPIPE: isize = -32;
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
const ECONNRESET: i32 = 104;
// A surviving Unix socket may retain two channels after its peer closes.
// The open-file table still bounds the number of live endpoints.
const SLOTS: usize = 2 * super::MAX_OPEN_FILES;
pub(super) const PIPE_BUF: usize = 4096;

struct Queue {
    members: u16,
    fifo: Option<Fifo>,
    reader: bool,
    writer: bool,
    peer_reset: bool,
    head: usize,
    count: usize,
    bytes: [u8; PIPE_BUF],
}

impl Queue {
    const EMPTY: Self = Self {
        members: 0,
        fifo: None,
        reader: false,
        writer: false,
        peer_reset: false,
        head: 0,
        count: 0,
        bytes: [0; PIPE_BUF],
    };
}

// The arrays are indexed first by reader, then by writer.
struct Fifo {
    inode: u32,
    open: [u16; 2],
    arrivals: [u64; 2],
}

#[derive(Clone, Copy)]
pub(super) struct FifoEnd {
    pub(super) inode: u32,
    pub(super) queue: usize,
    pub(super) access: usize,
    peer_arrivals: u64,
    suppress_initial_hup: bool,
}

pub(super) struct Pipes {
    queues: [Queue; SLOTS],
    pub(super) generation: u64,
    // Poll observes readiness, including close and peer reset, rather than
    // each successful transfer while the same endpoint remains ready.
    pub(super) poll_generation: u64,
}

pub(super) enum IoError {
    Errno(isize),
    WouldBlock,
}

impl From<isize> for IoError {
    fn from(value: isize) -> Self {
        Self::Errno(value)
    }
}

pub(super) type IoResult = core::result::Result<usize, IoError>;

impl Pipes {
    pub(super) const fn new() -> Self {
        Self {
            queues: [const { Queue::EMPTY }; SLOTS],
            generation: 0,
            poll_generation: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        for queue in &mut self.queues {
            queue.members = 0;
            queue.fifo = None;
            queue.reader = false;
            queue.writer = false;
            queue.peer_reset = false;
            queue.count = 0;
            queue.head = 0;
        }
    }

    pub(super) fn free_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.queues
            .iter()
            .enumerate()
            .filter_map(|(index, queue)| (queue.members == 0).then_some(index))
    }

    pub(super) fn activate(&mut self, index: usize) {
        let queue = &mut self.queues[index];
        assert_eq!(queue.members, 0);
        queue.members = 2;
        queue.reader = true;
        queue.writer = true;
        queue.peer_reset = false;
        queue.head = 0;
        queue.count = 0;
    }

    pub(super) fn has_fifo(&self, inside: impl Fn(u32) -> bool) -> bool {
        self.queues
            .iter()
            .any(|queue| queue.fifo.as_ref().is_some_and(|fifo| inside(fifo.inode)))
    }

    pub(super) fn open_fifo(
        &mut self,
        inode: u32,
        access: usize,
        nonblock: bool,
    ) -> super::Result<(FifoEnd, bool)> {
        let existing = self
            .queues
            .iter()
            .position(|queue| queue.fifo.as_ref().is_some_and(|fifo| fifo.inode == inode));
        if access == 1 && nonblock && existing.is_none_or(|index| !self.queues[index].reader) {
            return Err(-6); // ENXIO
        }
        let index = if let Some(index) = existing {
            index
        } else {
            self.free_slots().next().ok_or(super::ENFILE)?
        };
        let queue = &mut self.queues[index];
        if queue.members == 0 {
            queue.fifo = Some(Fifo {
                inode,
                open: [0; 2],
                arrivals: [0; 2],
            });
            queue.head = 0;
            queue.count = 0;
            queue.peer_reset = false;
        }
        let fifo = queue.fifo.as_mut().expect("FIFO queue");
        let peer = usize::from(access == 0);
        let connected = fifo.open[peer] != 0;
        let end = FifoEnd {
            inode,
            queue: index,
            access,
            peer_arrivals: fifo.arrivals[peer],
            suppress_initial_hup: access == 0 && nonblock && !connected,
        };
        for (side, included) in [access != 1, access != 0].into_iter().enumerate() {
            if included {
                fifo.open[side] += 1;
                fifo.arrivals[side] = fifo.arrivals[side].wrapping_add(1);
            }
        }
        queue.members += 1;
        [queue.reader, queue.writer] = fifo.open.map(|count| count != 0);
        self.generation = self.generation.wrapping_add(1);
        self.poll_generation = self.poll_generation.wrapping_add(1);
        Ok((end, connected || nonblock || access == 2))
    }

    pub(super) fn fifo_connected(&self, end: FifoEnd) -> bool {
        let fifo = self.queues[end.queue].fifo.as_ref().expect("FIFO queue");
        let peer = usize::from(end.access == 0);
        // An opener that arrived and closed before this task was scheduled
        // still completed the handshake.
        fifo.open[peer] != 0 || fifo.arrivals[peer] != end.peer_arrivals
    }

    pub(super) fn close_fifo(&mut self, end: FifoEnd) {
        let queue = &mut self.queues[end.queue];
        let fifo = queue.fifo.as_mut().expect("FIFO queue");
        for (side, included) in [end.access != 1, end.access != 0].into_iter().enumerate() {
            if included {
                fifo.open[side] -= 1;
            }
        }
        [queue.reader, queue.writer] = fifo.open.map(|count| count != 0);
        queue.members -= 1;
        if queue.members == 0 {
            queue.fifo = None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.poll_generation = self.poll_generation.wrapping_add(1);
    }

    pub(super) fn fifo_events(&self, end: FifoEnd) -> (u16, u16) {
        let (mut ready, mut always) = (0, 0);
        if end.access != 1 {
            (ready, always) = self.events(end.queue, true);
            if end.suppress_initial_hup && !self.fifo_connected(end) {
                always &= !super::POLLHUP;
            }
        }
        if end.access != 0 {
            let (write_ready, write_always) = self.events(end.queue, false);
            ready |= write_ready;
            always |= write_always;
        }
        (ready, always)
    }

    pub(super) fn close(&mut self, index: usize, reader: bool) {
        self.shutdown(index, reader);
        self.queues[index].members -= 1;
    }

    pub(super) fn shutdown(&mut self, index: usize, reader: bool) {
        let queue = &mut self.queues[index];
        let open = if reader {
            &mut queue.reader
        } else {
            &mut queue.writer
        };
        if *open {
            *open = false;
            self.generation = self.generation.wrapping_add(1);
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
    }

    pub(super) fn close_stream(&mut self, receive: usize, send: usize) {
        let unread = self.queues[receive].count;
        if unread != 0 {
            // The send channel is the surviving endpoint's receive channel.
            if self.queues[send].members == 2 && !self.queues[send].peer_reset {
                self.queues[send].peer_reset = true;
                self.poll_generation = self.poll_generation.wrapping_add(1);
            }
            self.consume(receive, unread);
        }
        self.close(receive, true);
        self.close(send, false);
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn take_stream_error(&mut self, receive: usize) -> i32 {
        if core::mem::take(&mut self.queues[receive].peer_reset) {
            self.poll_generation = self.poll_generation.wrapping_add(1);
            ECONNRESET
        } else {
            0
        }
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn peek_stream(
        &mut self,
        receive: usize,
        output: &mut [u8],
        nonblock: bool,
    ) -> IoResult {
        // Deliver queued data before reporting a pending reset. EOF follows it.
        if !output.is_empty() && self.queues[receive].count == 0 {
            let error = self.take_stream_error(receive);
            if error != 0 {
                return Err((-(error as isize)).into());
            }
        }
        self.peek(receive, output, nonblock)
    }

    pub(super) fn stream_events(&self, receive: usize, send: usize) -> (u16, u16) {
        let rx = &self.queues[receive];
        let tx = &self.queues[send];
        let read_ended = !rx.reader || !rx.writer;
        let write_ended = !tx.reader || !tx.writer;
        let readable = u16::from(rx.count != 0 || read_ended) * (super::POLLIN | super::POLLRDNORM);
        let writable =
            u16::from(tx.count < PIPE_BUF || write_ended) * (super::POLLOUT | super::POLLWRNORM);
        let half_closed = u16::from(read_ended) * super::POLLRDHUP;
        let hung_up = u16::from(read_ended && write_ended) * super::POLLHUP;
        let error = u16::from(rx.peer_reset) * super::POLLERR;
        (readable | writable | half_closed, hung_up | error)
    }

    pub(super) fn events(&self, index: usize, read: bool) -> (u16, u16) {
        let queue = &self.queues[index];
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

    pub(super) fn peek(&self, index: usize, output: &mut [u8], nonblock: bool) -> IoResult {
        let queue = &self.queues[index];
        let count = output.len().min(queue.count);
        if count == 0 && !output.is_empty() && queue.reader && queue.writer {
            return if nonblock {
                Err(EAGAIN.into())
            } else {
                Err(IoError::WouldBlock)
            };
        }
        let first = count.min(PIPE_BUF - queue.head);
        output[..first].copy_from_slice(&queue.bytes[queue.head..queue.head + first]);
        output[first..count].copy_from_slice(&queue.bytes[..count - first]);
        Ok(count)
    }

    pub(super) fn consume(&mut self, index: usize, count: usize) {
        let queue = &mut self.queues[index];
        assert!(count <= queue.count);
        if count == 0 {
            return;
        }
        if queue.count == PIPE_BUF || queue.count == count {
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
        queue.count -= count;
        self.generation = self.generation.wrapping_add(1);
        queue.head = (queue.head + count) % PIPE_BUF;
    }

    pub(super) fn push(
        &mut self,
        index: usize,
        bytes: &[u8],
        nonblock: bool,
        large: bool,
    ) -> IoResult {
        if bytes.is_empty() {
            return Ok(0);
        }
        let queue = &mut self.queues[index];
        if !queue.reader || !queue.writer {
            return Err(EPIPE.into());
        }
        let count = bytes.len().min(PIPE_BUF - queue.count);
        if count == 0 || (!large && count != bytes.len()) {
            return if nonblock {
                Err(EAGAIN.into())
            } else {
                Err(IoError::WouldBlock)
            };
        }
        let end = (queue.head + queue.count) % PIPE_BUF;
        let first = count.min(PIPE_BUF - end);
        queue.bytes[end..end + first].copy_from_slice(&bytes[..first]);
        queue.bytes[..count - first].copy_from_slice(&bytes[first..count]);
        if queue.count == 0 || queue.count + count == PIPE_BUF {
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
        queue.count += count;
        self.generation = self.generation.wrapping_add(1);
        Ok(count)
    }
}
