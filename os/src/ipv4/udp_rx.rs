// SPDX-License-Identifier: GPL-3.0-only
//! Resolve the final UDP receiver before charging its byte and packet limits.
use super::*;
use alloc::collections::VecDeque;
use core::mem::size_of;

// Bound metadata even for empty datagrams. A local burst can use the byte
// budget without inheriting the small Ethernet staging queue's eight slots.
const MAX_PACKETS: usize = 64;

// Limit retained payloads separately from SO_RCVBUF. LA has an 8 MiB heap
// and RV's disk suite has 32 MiB. Metadata is bounded by MAX_SOCKETS and
// MAX_PACKETS even for an arbitrarily long series of empty sends.
#[cfg(target_arch = "loongarch64")]
const MAX_STORAGE: usize = 512 * 1024;
#[cfg(target_arch = "riscv64")]
const MAX_STORAGE: usize = 2 * 1024 * 1024;

fn allocation(capacity: usize) -> usize {
    // Both kernels use buddy_system_allocator. A zero-capacity Vec owns no block.
    match capacity {
        0 => 0,
        n => n.next_power_of_two().max(size_of::<usize>()),
    }
}

// Idle buffers share the existing payload budget with queued data. Only
// recycle completely consumed packets and only at exactly the same length.
// No binding, source address or other metadata outlives the packet.
#[derive(Default)]
pub(super) struct Payloads {
    queued: usize,
    idle: usize,
    spare: Vec<Vec<u8>>,
}

impl Payloads {
    // Account buddy block sizes, like Queue::push. Idle buffers can
    // already be trimmed, so only unconsumed packets reduce this credit.
    fn room_for(&self, bytes: usize, count: usize) -> bool {
        count * allocation(bytes) <= MAX_STORAGE - self.queued
    }

    fn trim(&mut self) {
        self.spare.clear();
        self.idle = 0;
    }

    pub(super) fn close(&mut self, queue: &Queue, last: bool) {
        self.queued -= queue.storage();
        // Drop burst capacity on close, even with unrelated sockets
        // still open. Queued packets are charged separately throughout.
        if last || self.idle > MAX_STORAGE / 4 {
            self.trim();
        }
    }

    pub(super) fn take(&mut self, len: usize) -> Result<Vec<u8>> {
        if let Some(i) = self.spare.iter().rposition(|b| b.len() == len) {
            let data = self.spare.swap_remove(i);
            self.idle -= allocation(data.capacity());
            return Ok(data);
        }
        let mut data = Vec::new();
        if data.try_reserve_exact(len).is_err() {
            self.trim();
            data.try_reserve_exact(len).map_err(|_| -12isize)?;
        }
        data.resize(len, 0);
        Ok(data)
    }

    // A tiny idle packet can prevent a much larger buffer from fitting
    // even when the cache already holds almost enough free space. Only
    // replace a strictly smaller spare if that one swap is sufficient.
    fn reserve_idle(&mut self, bytes: usize) -> bool {
        // Retain at most three quarters of this pool and never more
        // than the previous RV allowance. No storage is preallocated.
        let limit = (MAX_STORAGE / 4 * 3).min(512 * 1024);
        if bytes > limit {
            return false;
        }
        if self.idle + bytes > limit {
            let needed = self.idle + bytes - limit;
            let Some(i) = self.spare.iter().position(|old| {
                let charge = allocation(old.capacity());
                charge >= needed && charge < bytes
            }) else {
                return false;
            };
            self.idle -= allocation(self.spare.swap_remove(i).capacity());
        }
        self.spare.len() < MAX_PACKETS && self.spare.try_reserve(1).is_ok()
    }

    fn recycle(&mut self, data: Vec<u8>) {
        let bytes = allocation(data.capacity());
        self.queued -= bytes;
        if bytes != 0 && self.reserve_idle(bytes) {
            self.idle += bytes;
            self.spare.push(data);
        }
    }
}

struct Message {
    peer: Endpoint,
    data: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Queue {
    packets: VecDeque<Message>,
    bytes: usize,
}

impl Queue {
    pub(super) fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    fn storage(&self) -> usize {
        self.packets
            .iter()
            .map(|m| allocation(m.data.capacity()))
            .sum()
    }

    fn push(
        &mut self,
        peer: Endpoint,
        data: Vec<u8>,
        limit: usize,
        storage: &mut Payloads,
    ) -> bool {
        let charge = allocation(data.capacity());
        // 零长度报文也占一个队列槽。包数、接收字节数和全局存储预算都必须满足。
        if self.packets.len() >= MAX_PACKETS
            || self.bytes + data.len() > limit
            || storage.queued + charge > MAX_STORAGE
            || self.packets.try_reserve(1).is_err()
        {
            return false;
        }
        storage.queued += charge;
        if storage.queued + storage.idle > MAX_STORAGE {
            storage.trim();
        }
        self.bytes += data.len();
        self.packets.push_back(Message { peer, data });
        true
    }

    fn receive(
        &mut self,
        storage: &mut Payloads,
        peek: bool,
        copy: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(usize, Endpoint)> {
        let m = self.packets.front().ok_or(-11isize)?;
        copy(&m.data)?;
        let result = (m.data.len(), m.peer);
        if !peek {
            self.bytes -= m.data.len();
            storage.recycle(self.packets.pop_front().unwrap().data);
        }
        Ok(result)
    }
}

impl Socket {
    fn accepts(&self, to: Endpoint, peer: Endpoint) -> bool {
        self.local.port == to.port
            && (self.local.addr == WILDCARD || self.local.addr == to.addr)
            && self.peer.is_none_or(|remote| remote == peer)
    }

    // Apply the same queue limits and scheduling hints to each local copy.
    // A full receiver drops its own datagram without blocking the sender.
    fn enqueue_local(
        &mut self,
        sender: SocketId,
        peer: Endpoint,
        data: Vec<u8>,
        storage: &mut Payloads,
        sent: &mut udp::Sent,
    ) {
        let queue = &mut self.received;
        if !queue.push(peer, data, self.buffers.rx, storage) {
            // A sender can run again before the receiver gets scheduled.
            // Preserve UDP drop semantics but keep yielding on a full FIFO.
            sent.pressure |=
                self.id != sender && !queue.is_empty() && sent.bytes <= self.buffers.rx;
            return;
        }
        if queue.packets.len() == 1 {
            // One direct wakeup per send. Other readers recheck their queues
            // on the existing bounded network tick.
            sent.readable.get_or_insert(self.id);
        }
        // Yield before the next comparable datagram would encounter either
        // the socket limit or aggregate pressure across parallel receivers.
        if self.id != sender
            && (queue.packets.len() == MAX_PACKETS
                || queue.bytes + receive_margin(sent.bytes, queue.packets.len()) > self.buffers.rx
                || !storage.room_for(sent.bytes, 1))
        {
            sent.pressure = true;
            note_pressure();
        }
    }
}

// A connected receiver can share its local port with a wildcard socket.
// Address and peer selection is identical for host-local and NIC delivery.
fn recipient(entries: &mut [Socket], to: Endpoint, peer: Endpoint) -> Option<&mut Socket> {
    entries
        .iter_mut()
        .filter(|s| s.accepts(to, peer))
        .max_by_key(|s| (s.peer.is_some(), s.local.addr != WILDCARD, s.id))
}

impl Network {
    pub(super) fn deliver_local(
        &mut self,
        sender: SocketId,
        to: Endpoint,
        peer: Endpoint,
        data: Vec<u8>,
    ) -> udp::Sent {
        let mut sent = udp::Sent::new(data.len());
        if let Some(target) = recipient(&mut self.descriptors, to, peer) {
            target.enqueue_local(sender, peer, data, &mut self.udp_storage, &mut sent);
            #[cfg(target_arch = "loongarch64")]
            if sent.readable.is_some() && target.id != sender {
                // Two opposite empty-to-readable transitions suggest a
                // reply. This is only a scheduling hint. Interleaved traffic
                // may lose the hint, never a wakeup. Socket IDs do not repeat.
                let previous = self.udp_turn.replace((sender, target.id));
                sent.reply = previous == Some((target.id, sender));
            }
            #[cfg(target_arch = "riscv64")]
            if sent.readable.is_some() && !sent.pressure && target.id != sender {
                self.local_sender = Some(sender);
            }
        }
        sent
    }

    pub(super) fn deliver_multicast(
        &mut self,
        sender: SocketId,
        to: Endpoint,
        peer: Endpoint,
        data: Vec<u8>,
    ) -> udp::Sent {
        let mut sent = udp::Sent::new(data.len());
        let mut targets = self
            .descriptors
            .iter_mut()
            .filter(|s| s.accepts(to, peer) && s.groups.contains(to.addr));
        // Give the last matching socket the original allocation. Even when
        // a copy fails, other subscribers can still receive the datagram.
        let Some(last) = targets.next_back() else {
            return sent;
        };
        for target in targets {
            let mut copy = Vec::new();
            if copy.try_reserve_exact(data.len()).is_ok() {
                copy.extend_from_slice(&data);
                target.enqueue_local(sender, peer, copy, &mut self.udp_storage, &mut sent);
            }
        }
        last.enqueue_local(sender, peer, data, &mut self.udp_storage, &mut sent);
        sent
    }

    /// Resolve queued wire traffic under the binding, peer and receive budget
    /// in force before another bind, connect, resize or close changes them.
    pub(super) fn drain_port(&mut self, port: u16) {
        if port == 0 {
            return;
        }
        let Some(wire) = &mut self.wire else { return };
        for i in 0..self.descriptors.len() {
            let entry = &self.descriptors[i];
            if entry.local.port != port {
                continue;
            }
            let Some(handle) = entry.wire_handle else {
                continue;
            };
            let socket = wire.sockets.get_mut::<datagram::Socket>(handle);
            while let Ok((data, meta)) = socket.recv() {
                let peer = endpoint(meta.endpoint);
                let Some(IpAddress::Ipv4(dst)) = meta.local_address else {
                    continue;
                };
                let to = Endpoint {
                    addr: dst.octets(),
                    port,
                };
                let Some(target) = recipient(&mut self.descriptors, to, peer) else {
                    continue;
                };
                // The wire ring bounds staging. The final queue belongs to
                // this receiver and may also contain local datagrams.
                let mut copy = Vec::new();
                if copy.try_reserve_exact(data.len()).is_ok() {
                    copy.extend_from_slice(data);
                    target
                        .received
                        .push(peer, copy, target.receive_limit(), &mut self.udp_storage);
                }
            }
        }
    }

    pub(super) fn pending(&mut self, i: usize, tcp_polled: bool) -> Result<()> {
        let socket = &mut self.descriptors[i];
        let mut status = Ok(());
        if socket.wire_handle.is_some() {
            // A busy local FIFO must still let the NIC and ARP make progress.
            // now() has millisecond resolution. Poll immediately on an empty FIFO.
            let stamp = now();
            if socket.received.is_empty() || socket.last_wire_poll != Some(stamp) {
                socket.last_wire_poll = Some(stamp);
                let port = socket.local.port;
                // A preceding TCP readiness check in this same synchronous
                // scan also polled the shared NIC. Still route staged packets
                // for this port under the current binding and peer filters.
                if !tcp_polled {
                    status = self.wire.as_mut().unwrap().poll(stamp);
                }
                self.drain_port(port);
            }
        }
        if self.descriptors[i].received.is_empty() {
            status?;
            return Err(-11);
        }
        Ok(())
    }

    pub(super) fn receive(
        &mut self,
        id: SocketId,
        peek: bool,
        copy: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(usize, Endpoint)> {
        let i = self.slot(id)?;
        self.pending(i, false)?;
        self.descriptors[i]
            .received
            .receive(&mut self.udp_storage, peek, copy)
    }
}

// Only use the resident window in the middle of a burst. No auto-bind,
// receiver wakeup, pressure transition, device access or scheduling is
// possible here. A miss replays the original call on the full kernel stack.
#[cfg(target_arch = "riscv64")]
pub(crate) fn burst(bytes: usize) -> bool {
    NETWORK.exclusive_access().as_ref().is_some_and(|n| {
        n.descriptors.iter().any(|s| s.received.packets.len() > 1) || n.stream_burst(bytes)
    })
}

pub(crate) fn push_resident(
    id: SocketId,
    to: Option<Endpoint>,
    len: usize,
    copy: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Option<usize> {
    let mut net = NETWORK.exclusive_access();
    let n = net.as_mut()?;
    let sender = n.get(id).ok()?;
    let to = to.or(sender.peer)?;
    if to.addr[0] != 127 || sender.local.port == 0 || len > sender.buffers.tx {
        return None;
    }
    let peer = n.udp_peer(sender, n.udp_source(to).ok()?);
    let target = recipient(&mut n.descriptors, to, peer)?;
    let queue = &mut target.received;
    let limit = target.buffers.rx;
    if queue.is_empty()
        || queue.packets.len() + 1 >= MAX_PACKETS
        || queue.bytes + len + receive_margin(len, queue.packets.len() + 1) > limit
        || !n.udp_storage.room_for(len, 2)
    {
        return None;
    }
    let mut data = n.udp_storage.take(len).ok()?;
    copy(&mut data).ok()?;
    queue
        .push(peer, data, limit, &mut n.udp_storage)
        .then_some(len)
}

// 驻留路径只在本轮无需轮询网卡时直接读队首。返回 None 可能表示需要
// 普通路径先推进设备，并不能说明没有待收报文。
pub(crate) fn pop_resident(
    id: SocketId,
    copy: impl FnOnce(&[u8], Endpoint) -> Result<()>,
) -> Option<usize> {
    let mut net = NETWORK.exclusive_access();
    let n = net.as_mut()?;
    let i = n.slot(id).ok()?;
    let s = &mut n.descriptors[i];
    // The ordinary pending() must run if a NIC poll is due. Check once
    // and use the queue directly so the clock cannot introduce a poll.
    if s.wire_handle.is_some() && s.last_wire_poll != Some(now()) {
        return None;
    }
    let peer = s.received.packets.front()?.peer;
    s.received
        .receive(&mut n.udp_storage, false, |data| copy(data, peer))
        .ok()
        .map(|(n, _)| n)
}

// 仅用于本机 UDP 的调度提示。首包会通知读端，留出下一包的空间即可。
// LA 上一旦出现积压，在字节额度耗尽前再留一包余量，让读端有机会先排空。
// 长度均经 UDP_MAX 检查。实际接收上限和丢包规则仍由 Queue::push 独立执行。
#[inline]
fn receive_margin(bytes: usize, queued: usize) -> usize {
    if cfg!(target_arch = "loongarch64") && queued > 1 {
        2 * bytes
    } else {
        bytes
    }
}
