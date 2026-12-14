// SPDX-License-Identifier: GPL-3.0-only
//! Single-hart pipe queues backed by the shared VFS page pool.
//! The scheduler consumes WouldBlock after releasing the fd lock.
use super::ram::{BLOCK, Ram};
use alloc::collections::VecDeque;

const EAGAIN: isize = -11;
const ENOMEM: isize = -12;
const EBUSY: isize = -16;
const EINVAL: isize = -22;
const EPIPE: isize = -32;
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
const ECONNRESET: i32 = 104;
// A surviving Unix socket may retain two channels after its peer closes.
// The open-file table still bounds the number of live endpoints.
const SLOTS: usize = 2 * super::MAX_OPEN_FILES;
pub(super) const PIPE_BUF: usize = 4096;
pub(super) const DEFAULT_CAPACITY: usize = 16 * BLOCK;
const MAX_CAPACITY: usize = 32 << 20;

struct Queue {
    members: u16,
    fifo: Option<Fifo>,
    readers: u16,
    writers: u16,
    peer_reset: bool,
    packet_mode: bool,
    owner_uid: u32,
    capacity: usize,
    head_off: usize,
    count: usize,
    pages: VecDeque<u16>,
    packets: VecDeque<usize>,
}

impl Queue {
    const EMPTY: Self = Self {
        members: 0,
        fifo: None,
        readers: 0,
        writers: 0,
        peer_reset: false,
        packet_mode: false,
        owner_uid: 0,
        capacity: DEFAULT_CAPACITY,
        head_off: 0,
        count: 0,
        pages: VecDeque::new(),
        packets: VecDeque::new(),
    };

    fn release_pages(&mut self, ram: &mut Ram) {
        while let Some(slot) = self.pages.pop_front() {
            ram.free_pipe_page(slot);
        }
        self.packets.clear();
        self.head_off = 0;
        self.count = 0;
    }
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
    pub(super) write_generation: u64,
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
            write_generation: 0,
        }
    }

    pub(super) fn reset(&mut self, ram: &mut Ram) {
        for queue in &mut self.queues {
            queue.release_pages(ram);
            queue.members = 0;
            queue.fifo = None;
            queue.readers = 0;
            queue.writers = 0;
            queue.peer_reset = false;
            queue.packet_mode = false;
            queue.owner_uid = 0;
            queue.capacity = DEFAULT_CAPACITY;
        }
    }

    pub(super) fn free_slots(&self) -> impl Iterator<Item = usize> + '_ {
        self.queues
            .iter()
            .enumerate()
            .filter_map(|(index, queue)| (queue.members == 0).then_some(index))
    }

    fn user_pages(&self, uid: u32) -> usize {
        self.queues
            .iter()
            .filter(|q| q.members != 0 && q.owner_uid == uid)
            .map(|q| q.capacity / BLOCK)
            .sum()
    }

    pub(super) fn activate(&mut self, index: usize, packet_mode: bool) {
        self.activate_for_user(index, packet_mode, 0, true);
    }

    pub(super) fn activate_for_user(
        &mut self,
        index: usize,
        packet_mode: bool,
        owner_uid: u32,
        privileged: bool,
    ) {
        let initial_cap = if privileged {
            DEFAULT_CAPACITY
        } else {
            let max_size = super::procfs::pipe_max_size();
            let soft = super::procfs::pipe_user_pages_soft();
            if max_size < DEFAULT_CAPACITY || (soft != 0 && self.user_pages(owner_uid) >= soft) {
                PIPE_BUF
            } else {
                DEFAULT_CAPACITY.min(max_size)
            }
        };
        let queue = &mut self.queues[index];
        assert_eq!(queue.members, 0);
        debug_assert!(queue.pages.is_empty());
        queue.members = 2;
        queue.readers = 1;
        queue.writers = 1;
        queue.peer_reset = false;
        queue.packet_mode = packet_mode;
        queue.owner_uid = owner_uid;
        queue.capacity = initial_cap;
        queue.head_off = 0;
        queue.count = 0;
        queue.packets.clear();
    }

    pub(super) fn capacity(&self, index: usize) -> usize {
        self.queues[index].capacity
    }

    pub(super) fn queued(&self, index: usize) -> usize {
        self.queues[index].count
    }

    pub(super) fn free_space(&self, index: usize) -> usize {
        let queue = &self.queues[index];
        queue.capacity.saturating_sub(queue.count)
    }

    pub(super) fn set_packet_mode(&mut self, index: usize, enabled: bool) -> super::Result<()> {
        let queue = &mut self.queues[index];
        if queue.packet_mode == enabled {
            return Ok(());
        }
        let mut packets = VecDeque::new();
        if enabled {
            packets
                .try_reserve(queue.count.div_ceil(PIPE_BUF))
                .map_err(|_| ENOMEM)?;
            let mut remaining = queue.count;
            while remaining != 0 {
                let chunk = remaining.min(PIPE_BUF);
                packets.push_back(chunk);
                remaining -= chunk;
            }
        }
        queue.packets = packets;
        queue.packet_mode = enabled;
        Ok(())
    }

    pub(super) fn resize(
        &mut self,
        ram: &Ram,
        index: usize,
        requested: usize,
        can_exceed_limit: bool,
    ) -> super::Result<usize> {
        // Linux round_pipe_size rejects values above 1 << 31 with EINVAL.
        if requested > (1usize << 31) {
            return Err(EINVAL);
        }
        let pages = requested.max(BLOCK).div_ceil(BLOCK);
        let new_cap = pages
            .checked_next_power_of_two()
            .and_then(|p| p.checked_mul(BLOCK))
            .filter(|&bytes| bytes <= (1usize << 31))
            .ok_or(EINVAL)?;
        let queue = &mut self.queues[index];
        // The sysctl applies to growth only. A caller that dropped the
        // capability may still shrink an existing oversized pipe.
        if new_cap > queue.capacity && new_cap > super::procfs::pipe_max_size() && !can_exceed_limit
        {
            return Err(-1); // EPERM
        }
        if new_cap < queue.count {
            return Err(EBUSY);
        }
        let max_pool_bytes = (ram.pipe_available_pages() + queue.pages.len()).saturating_mul(BLOCK);
        if new_cap > MAX_CAPACITY || new_cap > max_pool_bytes.max(DEFAULT_CAPACITY) {
            return Err(ENOMEM);
        }
        let was_full = queue.count >= queue.capacity;
        queue.capacity = new_cap;
        let is_full = queue.count >= queue.capacity;
        if was_full != is_full {
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(new_cap)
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
        if access == 1 && nonblock && existing.is_none_or(|index| self.queues[index].readers == 0) {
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
            queue.capacity = DEFAULT_CAPACITY;
            queue.packet_mode = false;
            queue.head_off = 0;
            queue.count = 0;
            queue.peer_reset = false;
            queue.packets.clear();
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
        [queue.readers, queue.writers] = fifo.open;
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

    pub(super) fn close_fifo(&mut self, ram: &mut Ram, end: FifoEnd) {
        let queue = &mut self.queues[end.queue];
        let fifo = queue.fifo.as_mut().expect("FIFO queue");
        for (side, included) in [end.access != 1, end.access != 0].into_iter().enumerate() {
            if included {
                fifo.open[side] -= 1;
            }
        }
        [queue.readers, queue.writers] = fifo.open;
        queue.members -= 1;
        if queue.members == 0 {
            queue.fifo = None;
            queue.release_pages(ram);
            queue.capacity = DEFAULT_CAPACITY;
            queue.packet_mode = false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.poll_generation = self.poll_generation.wrapping_add(1);
        self.write_generation = self.write_generation.wrapping_add(1);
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

    pub(super) fn reopen(&mut self, index: usize, reader: bool) {
        let queue = &mut self.queues[index];
        queue.members += 1;
        if reader {
            queue.readers += 1;
        } else {
            queue.writers += 1;
        }
        self.generation = self.generation.wrapping_add(1);
        self.poll_generation = self.poll_generation.wrapping_add(1);
    }

    pub(super) fn close(&mut self, ram: &mut Ram, index: usize, reader: bool) {
        let queue = &mut self.queues[index];
        let count = if reader {
            &mut queue.readers
        } else {
            &mut queue.writers
        };
        if *count != 0 {
            *count -= 1;
            if *count == 0 {
                self.generation = self.generation.wrapping_add(1);
                self.poll_generation = self.poll_generation.wrapping_add(1);
                self.write_generation = self.write_generation.wrapping_add(1);
            }
        }
        queue.members -= 1;
        if queue.members == 0 {
            queue.release_pages(ram);
            queue.capacity = DEFAULT_CAPACITY;
            queue.packet_mode = false;
        }
    }

    pub(super) fn shutdown(&mut self, index: usize, reader: bool) {
        let queue = &mut self.queues[index];
        let count = if reader {
            &mut queue.readers
        } else {
            &mut queue.writers
        };
        if *count != 0 {
            *count = 0;
            self.generation = self.generation.wrapping_add(1);
            self.poll_generation = self.poll_generation.wrapping_add(1);
            self.write_generation = self.write_generation.wrapping_add(1);
        }
    }

    pub(super) fn close_stream(&mut self, ram: &mut Ram, receive: usize, send: usize) {
        let unread = self.queues[receive].count;
        if unread != 0 {
            // The send channel is the surviving endpoint's receive channel.
            if self.queues[send].members == 2 && !self.queues[send].peer_reset {
                self.queues[send].peer_reset = true;
                self.poll_generation = self.poll_generation.wrapping_add(1);
            }
            self.consume(ram, receive, unread);
        }
        self.close(ram, receive, true);
        self.close(ram, send, false);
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
        ram: &Ram,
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
        self.peek(ram, receive, output, nonblock)
    }

    pub(super) fn stream_events(&self, receive: usize, send: usize) -> (u16, u16) {
        let rx = &self.queues[receive];
        let tx = &self.queues[send];
        let read_ended = rx.readers == 0 || rx.writers == 0;
        let write_ended = tx.readers == 0 || tx.writers == 0;
        let readable = u16::from(rx.count != 0 || read_ended) * (super::POLLIN | super::POLLRDNORM);
        let writable =
            u16::from(tx.count < tx.capacity || write_ended) * (super::POLLOUT | super::POLLWRNORM);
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
                if queue.writers != 0 {
                    0
                } else {
                    super::POLLHUP
                },
            )
        } else {
            (
                u16::from(queue.capacity.saturating_sub(queue.count) >= PIPE_BUF)
                    * (super::POLLOUT | super::POLLWRNORM),
                if queue.readers != 0 {
                    0
                } else {
                    super::POLLERR
                },
            )
        }
    }

    pub(super) fn is_packet_mode(&self, index: usize) -> bool {
        self.queues[index].packet_mode
    }

    pub(super) fn peek(
        &self,
        ram: &Ram,
        index: usize,
        output: &mut [u8],
        nonblock: bool,
    ) -> IoResult {
        let queue = &self.queues[index];
        let available = if queue.packet_mode {
            queue.packets.front().copied().unwrap_or(0)
        } else {
            queue.count
        };
        let count = output.len().min(available);
        if count == 0 && !output.is_empty() && queue.readers != 0 && queue.writers != 0 {
            return if nonblock {
                Err(EAGAIN.into())
            } else {
                Err(IoError::WouldBlock)
            };
        }
        let mut read = 0;
        while read < count {
            let pos = queue.head_off + read;
            let page_idx = pos / BLOCK;
            let within = pos % BLOCK;
            let chunk = (BLOCK - within).min(count - read);
            ram.edit_pipe_page(queue.pages[page_idx], |page| {
                output[read..read + chunk].copy_from_slice(&page[within..within + chunk]);
            });
            read += chunk;
        }
        Ok(count)
    }

    pub(super) fn consume(&mut self, ram: &mut Ram, index: usize, count: usize) {
        let queue = &mut self.queues[index];
        if count == 0 {
            return;
        }
        let discard = if queue.packet_mode {
            queue.packets.pop_front().unwrap_or(count)
        } else {
            count
        };
        assert!(discard <= queue.count);
        let was_full = queue.capacity.saturating_sub(queue.count) < PIPE_BUF;
        queue.count -= discard;
        queue.head_off += discard;
        while queue.head_off >= BLOCK {
            if let Some(slot) = queue.pages.pop_front() {
                ram.free_pipe_page(slot);
            }
            queue.head_off -= BLOCK;
        }
        if queue.count == 0 {
            queue.release_pages(ram);
        }
        if was_full || queue.count == 0 {
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
        self.generation = self.generation.wrapping_add(1);
    }

    pub(super) fn push(
        &mut self,
        ram: &mut Ram,
        index: usize,
        bytes: &[u8],
        nonblock: bool,
        large: bool,
    ) -> IoResult {
        if bytes.is_empty() {
            return Ok(0);
        }
        let queue = &mut self.queues[index];
        if queue.readers == 0 || queue.writers == 0 {
            return Err(EPIPE.into());
        }
        let available = queue.capacity.saturating_sub(queue.count);
        let count = bytes.len().min(available);
        if count == 0 || (!large && count != bytes.len()) {
            return if nonblock {
                Err(EAGAIN.into())
            } else {
                Err(IoError::WouldBlock)
            };
        }
        let tail_span = queue.head_off + queue.count;
        let needed_pages = (tail_span + count).div_ceil(BLOCK);
        let extra = needed_pages.saturating_sub(queue.pages.len());
        if extra > 0 {
            queue.pages.try_reserve(extra).map_err(|_| ENOMEM)?;
        }
        if queue.packet_mode {
            queue
                .packets
                .try_reserve(count.div_ceil(PIPE_BUF))
                .map_err(|_| ENOMEM)?;
        }
        let mut allocated = 0;
        while allocated < extra {
            match ram.alloc_pipe_page() {
                Ok(slot) => {
                    queue.pages.push_back(slot);
                    allocated += 1;
                }
                Err(_) => {
                    for _ in 0..allocated {
                        if let Some(slot) = queue.pages.pop_back() {
                            ram.free_pipe_page(slot);
                        }
                    }
                    return Err(ENOMEM.into());
                }
            }
        }
        let mut written = 0;
        while written < count {
            let pos = tail_span + written;
            let page_idx = pos / BLOCK;
            let within = pos % BLOCK;
            let chunk = (BLOCK - within).min(count - written);
            ram.edit_pipe_page(queue.pages[page_idx], |page| {
                page[within..within + chunk].copy_from_slice(&bytes[written..written + chunk]);
            });
            written += chunk;
        }
        let was_empty = queue.count == 0;
        queue.count += count;
        if queue.packet_mode {
            let mut rem = count;
            while rem > 0 {
                let pkt = rem.min(PIPE_BUF);
                queue.packets.push_back(pkt);
                rem -= pkt;
            }
        }
        if was_empty || queue.capacity.saturating_sub(queue.count) < PIPE_BUF {
            self.poll_generation = self.poll_generation.wrapping_add(1);
        }
        self.generation = self.generation.wrapping_add(1);
        self.write_generation = self.write_generation.wrapping_add(1);
        Ok(count)
    }

    pub(super) fn has_reader(&self, index: usize) -> bool {
        self.queues[index].readers != 0
    }

    pub(super) fn has_writer(&self, index: usize) -> bool {
        self.queues[index].writers != 0
    }

    pub(super) fn peek_at(&self, ram: &Ram, index: usize, skip: usize, output: &mut [u8]) -> usize {
        let queue = &self.queues[index];
        let avail = queue.count.saturating_sub(skip);
        let target = avail.min(output.len());
        if target == 0 {
            return 0;
        }
        let abs_start = queue.head_off + skip;
        let mut page_idx = abs_start / BLOCK;
        let mut off = abs_start % BLOCK;
        let mut copied = 0;
        while copied < target {
            let slot = queue.pages[page_idx];
            let chunk = (BLOCK - off).min(target - copied);
            ram.edit_pipe_page(slot, |page| {
                output[copied..copied + chunk].copy_from_slice(&page[off..off + chunk]);
            });
            copied += chunk;
            page_idx += 1;
            off = 0;
        }
        copied
    }
}
