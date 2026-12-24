// SPDX-License-Identifier: GPL-3.0-only
//! Local delivery for two accepted endpoints on the same, lossless host.
//! smoltcp retains the connection, old data, handshake, FIN/RST and TIME_WAIT.
//! A direction can switch only after all older IP data has been acknowledged
//! and consumed. The extra queue belongs to the reader, not to a numeric fd.
use super::{
    AUTO_BUDGET, Descriptor, Device, EAGAIN, Handle, LOCAL_PROGRESS, Network, Ordering, Phase,
    Result, SocketId, State, tcp,
};
use alloc::vec::Vec;

#[derive(Default)]
pub(super) struct Delivery {
    peer: Option<SocketId>,
    // Avoid a scheduling round trip on the first reply of a new connection.
    #[cfg(target_arch = "loongarch64")]
    consumed: bool,
    queue: Option<tcp::SocketBuffer<'static>>,
}

impl Delivery {
    pub(super) fn storage(&self) -> usize {
        self.queue
            .as_ref()
            .map_or(0, |b| b.capacity().next_power_of_two())
    }

    pub(super) fn readable(&self) -> bool {
        self.queue.as_ref().is_some_and(|b| !b.is_empty())
    }

    // Promotion is per direction and cannot happen until IP data has
    // drained. An empty promoted receiver can park without an IP poll.
    pub(super) fn promoted(&self) -> bool {
        self.queue.is_some()
    }

    pub(super) fn discard(&mut self) {
        if self.queue.take().is_some() {
            LOCAL_PROGRESS.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn full(&self) -> bool {
        self.queue.as_ref().is_some_and(|b| b.is_full())
    }

    // The cursor advances only after all fragments have been copied. A
    // fault on a wrapping send leaves even the first fragment unpublished.
    fn push(
        &mut self,
        len: usize,
        copy: &mut impl FnMut(usize, &mut [u8]) -> Result<()>,
    ) -> Option<Result<usize>> {
        let q = self.queue.as_mut()?;
        let count = q.window().min(len);
        if count == 0 {
            return Some(Err(EAGAIN));
        }
        let mut done = 0;
        while done < count {
            let dst = q.get_unallocated(done, count - done);
            if let Err(e) = copy(done, dst) {
                return Some(Err(e));
            }
            done += dst.len();
        }
        let wake = q.is_empty();
        // 一次写入可能跨过环形缓冲区末端。两段都复制成功后才推进队尾，避免对端读到失败写入的前半段。
        q.enqueue_unallocated(done);
        if wake {
            LOCAL_PROGRESS.fetch_add(1, Ordering::Relaxed);
        }
        if q.is_full() {
            super::super::note_pressure();
        }
        Some(Ok(done))
    }

    /// 队列跨环尾时可能分成两段。第一段复制失败要返回错误，后续段失败
    /// 则按已交付的前缀返回短读，调用方不能从头重试整次请求。
    pub(super) fn receive(
        &mut self,
        len: usize,
        peek: bool,
        copy: &mut impl FnMut(usize, &[u8]) -> Result<()>,
    ) -> Option<Result<usize>> {
        let q = self.queue.as_mut()?;
        if q.is_empty() {
            return None;
        }
        let count = q.len().min(len);
        let mut done = 0;
        while done < count {
            let src = q.get_allocated(done, count - done);
            if let Err(e) = copy(done, src) {
                if done == 0 {
                    return Some(Err(e));
                }
                break;
            }
            done += src.len();
        }
        // 窥读只复制数据。普通读取才按实际复制量推进队首，剩余字节留给下一次调用。
        if !peek {
            let blocked = q.is_full();
            q.dequeue_allocated(done);
            #[cfg(target_arch = "loongarch64")]
            {
                self.consumed |= done != 0;
            }
            if q.is_empty() {
                q.clear();
            }
            if blocked {
                LOCAL_PROGRESS.fetch_add(1, Ordering::Relaxed);
                super::super::note_pressure();
            }
        }
        Some(Ok(done))
    }
}

// A successful write on the single hart can wake a waiting reader
// immediately if this write alone made the return queue readable.
// Socket IDs remain stable across descriptor reuse and table moves.
#[cfg(target_arch = "loongarch64")]
pub(crate) fn reply_reader(id: SocketId, written: usize) -> Option<SocketId> {
    super::with(|n| {
        let i = n.tcp_index(id).ok()?;
        let j = n.local_peer(i)?;
        let peer = &n.tcp.entries[j];
        (n.tcp.entries[i].local_stream.consumed
            && peer.local_stream.consumed
            && peer.local_stream.queue.as_ref()?.len() == written)
            .then_some(peer.id)
    })
}

impl Network {
    pub(super) fn pair_after_accept(&mut self, accepted: &mut Descriptor, h: Handle) {
        if h.device != Device::Local || self.sock(h).state() != State::Established {
            return;
        }
        let peer = self.tcp.entries.iter().position(|e| {
            let Phase::Stream(client) = e.phase else {
                return false;
            };
            client.device == Device::Local
                && e.local_stream.peer.is_none()
                && self.sock(client).state() == State::Established
                && self.sock(client).local_endpoint() == self.sock(h).remote_endpoint()
                && self.sock(client).remote_endpoint() == self.sock(h).local_endpoint()
        });
        if let Some(i) = peer {
            // A promoted stream can be busy for longer than the active
            // open timeout without sending any more IP payload. Both SYNs
            // have completed. Keep FIN and TIME_WAIT timers on the stack.
            if let Phase::Stream(client) = self.tcp.entries[i].phase {
                self.sock_mut(client).set_timeout(None);
            }
            let active = &mut self.tcp.entries[i];
            accepted.local_stream.peer = Some(active.id);
            active.local_stream.peer = Some(accepted.id);
        }
    }

    fn local_peer(&self, i: usize) -> Option<usize> {
        // Socket IDs are monotonic. Indices and file descriptors can be
        // reused, including when swap_remove moved the other endpoint.
        self.tcp_index(self.tcp.entries[i].local_stream.peer?).ok()
    }

    pub(super) fn peer_unsettled(&self, i: usize) -> bool {
        self.local_peer(i)
            .is_none_or(|j| !self.tcp.entries[j].local_stream.promoted())
    }

    pub(super) fn peer_full(&self, i: usize) -> bool {
        self.local_peer(i)
            .is_some_and(|j| self.tcp.entries[j].local_stream.full())
    }

    fn reserve_delivery(&mut self, j: usize, len: usize, limit: usize) {
        let current = &self.tcp.entries[j].local_stream.queue;
        let pending = current.as_ref().map_or(0, |b| b.len());
        let room = current.as_ref().map_or(0, |b| b.capacity());
        if room == limit || pending + len < room {
            return;
        }
        // Keep request/response connections small. A stream may use at
        // most the existing receive and transmit credits combined.
        let cap = if pending + len < 4096 && room == 0 {
            (pending + len + 1)
                .next_power_of_two()
                .clamp(256, 4096)
                .min(limit)
        } else {
            limit
        };
        // 活动连接扩容优先。分配新的接收队列前先把空闲环形缓冲区
        // 归还给堆，沿用原来的总量上限和失败回退。
        self.tcp.idle_local.clear();
        if self.tcp_storage() + cap.next_power_of_two() > AUTO_BUDGET {
            return;
        }
        let mut memory = Vec::new();
        if memory.try_reserve_exact(cap).is_err() {
            return;
        }
        memory.resize(cap, 0);
        if let Some(q) = current {
            let mut n = 0;
            while n < pending {
                let part = q.get_allocated(n, pending - n);
                memory[n..n + part.len()].copy_from_slice(part);
                n += part.len();
            }
        }
        let mut q = tcp::SocketBuffer::new(memory);
        q.enqueue_unallocated(pending);
        self.tcp.entries[j].local_stream.queue = Some(q);
    }

    pub(super) fn deliver_stream(
        &mut self,
        i: usize,
        h: Handle,
        len: usize,
        copy: &mut impl FnMut(usize, &mut [u8]) -> Result<()>,
    ) -> Option<Result<usize>> {
        // 按连接身份重新查找对端。关闭后文件描述符和表下标都可能被另一条连接复用。
        let j = self.local_peer(i)?;
        let Phase::Stream(rx) = self.tcp.entries[j].phase else {
            return None;
        };
        if self.tcp.entries[j].read_shut
            || !self.sock(h).may_send()
            || !self.sock(rx).may_recv()
            || self.sock(h).send_queue() != 0
            || self.sock(rx).recv_queue() != 0
        {
            return None;
        }
        let limit = self.sock(rx).recv_capacity() + self.sock(h).send_capacity();
        self.reserve_delivery(j, len, limit);
        let result = self.tcp.entries[j].local_stream.push(len, copy);
        #[cfg(target_arch = "riscv64")]
        if matches!(result, Some(Ok(_))) {
            self.local_sender = Some(self.tcp.entries[i].id);
        }
        result
    }
}

#[cfg(target_arch = "riscv64")]
impl Network {
    pub(in crate::ipv4) fn stream_burst(&self, bytes: usize) -> bool {
        self.tcp.entries.iter().any(|entry| {
            entry
                .local_stream
                .queue
                .as_ref()
                .is_some_and(|q| q.len() > bytes)
        })
    }
}

/// A full, contiguous read from an accepted local stream can validate
/// the destination as part of the copy. If the peer already filled the
/// remaining send credit too, a second checked copy can drain that tail.
/// A fault there leaves the tail queued and returns the committed prefix.
pub(crate) fn recv_queued(
    id: SocketId,
    requested: usize,
    mut store: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Option<Result<usize>> {
    // An ordinary ring can cover small reads. Avoid a second table
    // lookup on short request/reply traffic and empty initial reads.
    if requested <= super::MAX_RING {
        return None;
    }
    let mut net = super::super::NETWORK.exclusive_access();
    let n = net.as_mut()?;
    let i = n.tcp_index(id).ok()?;
    let entry = &n.tcp.entries[i];
    let Phase::Stream(h) = entry.phase else {
        return None;
    };
    if h.device != Device::Local
        || entry.read_shut
        || entry.buffers.rx <= super::MAX_RING
        || n.sock(h).state() != State::Established
        || n.tcp.burst.as_ref().is_some_and(|b| b.pending)
    {
        return None;
    }
    let first = requested.min(entry.buffers.rx);
    let q = entry.local_stream.queue.as_ref()?;
    if first == 0 || q.get_allocated(0, first).len() != first {
        return None;
    }
    let extra = requested.min(q.len()) - first;
    let stream = &mut n.tcp.entries[i].local_stream;
    let done = stream.receive(first, false, &mut store)?;
    Some(done.map(|count| {
        if extra == 0 {
            return count;
        }
        let more = stream.receive(extra, false, &mut |offset, bytes| {
            store(count + offset, bytes)
        });
        count + more.and_then(Result::ok).unwrap_or(0)
    }))
}

// No pump, ring resize, waiter wakeup or voluntary yield while running on
// the temporary root. The regular path owns the first byte and both edges
// of backpressure. Read and write still use the same checked ring operations.
pub(crate) fn resident_stream(
    id: SocketId,
    send: bool,
    len: usize,
    mut load: impl FnMut(usize, &mut [u8]) -> Result<()>,
    mut store: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Option<usize> {
    let mut net = super::super::NETWORK.exclusive_access();
    let n = net.as_mut()?;
    let i = n.tcp_index(id).ok()?;
    let entry = &n.tcp.entries[i];
    let Phase::Stream(h) = entry.phase else {
        return None;
    };
    if h.device != Device::Local
        || n.sock(h).state() != State::Established
        || n.tcp.burst.as_ref().is_some_and(|b| b.pending)
        || len > entry.buffers.get(send)
    {
        return None;
    }
    if send {
        if entry.write_shut || !n.sock(h).can_send() {
            return None;
        }
        let j = n.local_peer(i)?;
        let q = n.tcp.entries[j].local_stream.queue.as_ref()?;
        if q.is_empty() || q.window() <= len {
            return None;
        }
        n.deliver_stream(i, h, len, &mut load)?.ok()
    } else {
        if entry.read_shut || entry.local_stream.full() {
            return None;
        }
        n.tcp.entries[i]
            .local_stream
            .receive(len, false, &mut store)?
            .ok()
    }
}
