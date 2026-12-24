// SPDX-License-Identifier: GPL-3.0-only
//! TCP stream lifecycle over the same smoltcp interfaces used for UDP.
//! A listener owns passive handshake slots. Accept transfers an established
//! slot intact, including data the peer sent before the application accepted.
use super::{
    BufferSizes, Endpoint, FIRST_PORT, LOCAL, MAX_SOCKETS, Memberships, NIC, Network, Result,
    SocketId, UNBOUND, WILDCARD, endpoint, now, with,
};
use alloc::{collections::VecDeque, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};
use smoltcp::{
    iface::{PollIngressSingleResult, PollResult, SocketHandle},
    socket::tcp::{self, State},
    time::{Duration, Instant},
    wire::IpEndpoint,
};

// Both suites use a single hart. This is just a hint to recheck readiness.
// It never replaces the descriptor lookup or polling for wire traffic.
static LOCAL_PROGRESS: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn local_progress() -> usize {
    LOCAL_PROGRESS.load(Ordering::Relaxed)
}

#[path = "tcp/local.rs"]
mod local;
#[cfg(target_arch = "loongarch64")]
pub(crate) use local::reply_reader;
pub(crate) use local::{recv_queued, resident_stream};

const RING: usize = 8192;
const MAX_RING: usize = 32 * 1024;
const LOCAL_RINGS: BufferSizes = BufferSizes {
    rx: 96 * 1024,
    tx: 32 * 1024,
};
// Leave most of the shared heap free for file mappings, I/O and future
// accepts. Explicitly sized sockets still use normal fallible allocation.
#[cfg(target_arch = "loongarch64")]
const AUTO_BUDGET: usize = 3 * 1024 * 1024;
#[cfg(target_arch = "riscv64")]
const AUTO_BUDGET: usize = 12 * 1024 * 1024;
const MAX_BACKLOG: usize = 8;
const CONNECT_LIMIT_MS: i64 = 30_000;
const EAGAIN: isize = -11;
const ENOTCONN: isize = -107;
const ENOBUFS: isize = -105;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Device {
    Local,
    Wire,
}
#[derive(Clone, Copy)]
struct Handle {
    device: Device,
    socket: SocketHandle,
}
enum Phase {
    Fresh,
    Listener { slots: Vec<Handle>, backlog: usize },
    Connecting { handle: Handle, since: Instant },
    Failed(i32),
    Stream(Handle),
}
struct Descriptor {
    id: SocketId,
    local: Endpoint,
    peer: Option<Endpoint>,
    phase: Phase,
    groups: Memberships,
    local_stream: local::Delivery,
    read_shut: bool,
    write_shut: bool,
    peer_fin: bool,
    pending_error: i32,
    reuse_address: bool,
    nodelay: bool,
    buffers: BufferSizes,
    // An explicit request, even for the default size, opts out of auto-sizing.
    buffers_fixed: bool,
}
impl Descriptor {
    fn fresh(id: SocketId) -> Self {
        Self {
            id,
            local: UNBOUND,
            peer: None,
            phase: Phase::Fresh,
            groups: Memberships::default(),
            local_stream: local::Delivery::default(),
            read_shut: false,
            write_shut: false,
            peer_fin: false,
            pending_error: 0,
            reuse_address: false,
            nodelay: false,
            buffers: BufferSizes::new(RING),
            buffers_fixed: false,
        }
    }
}
struct Closing {
    handle: Handle,
    local: Endpoint,
    reuse_address: bool,
}

// One page of compact tuples is enough to protect several generations of
// loopback ports without evicting a socket still delivering data or a FIN.
struct TimeWait {
    local: Endpoint,
    peer: Endpoint,
    reuse_address: bool,
    until: Instant,
}
const LOCAL_TIME_WAIT: usize = 4 * MAX_SOCKETS;
const _: () = assert!(core::mem::size_of::<TimeWait>() * LOCAL_TIME_WAIT <= 4096);

#[derive(Default)]
pub(super) struct Table {
    entries: Vec<Descriptor>,
    closing: Vec<Closing>,
    quiet: VecDeque<TimeWait>,
    // 最多保留一对离线对象。按分配粒度计，两个方向合计至多 320 KiB。
    idle_local: Vec<tcp::Socket<'static>>,
    burst: Option<Burst>,
    settled: Option<Instant>,
}
struct Burst {
    sender: SocketId,
    stamp: Instant,
    pending: bool,
}
impl Table {
    #[inline(never)]
    fn release_idle(&mut self) {
        self.idle_local.clear();
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}
fn ring_storage(s: &tcp::Socket<'_>) -> usize {
    s.recv_capacity().next_power_of_two() + s.send_capacity().next_power_of_two()
}
fn tcp_socket(nodelay: bool, sizes: BufferSizes) -> Result<tcp::Socket<'static>> {
    fn buffer(bytes: usize) -> Result<tcp::SocketBuffer<'static>> {
        let mut data = Vec::new();
        data.try_reserve_exact(bytes).map_err(|_| ENOBUFS)?;
        data.resize(bytes, 0);
        Ok(tcp::SocketBuffer::new(data))
    }
    let mut s = tcp::Socket::new(buffer(sizes.rx)?, buffer(sizes.tx)?);
    // The cooperative polling path acknowledges received data promptly.
    // TCP_NODELAY independently controls coalescing of small writes.
    s.set_ack_delay(None);
    s.set_nagle_enabled(!nodelay);
    Ok(s)
}
fn established(state: State) -> bool {
    matches!(
        state,
        State::Established
            | State::CloseWait
            | State::FinWait1
            | State::FinWait2
            | State::Closing
            | State::LastAck
            | State::TimeWait
    )
}
impl Network {
    fn tcp_index(&self, id: SocketId) -> Result<usize> {
        self.tcp.entries.iter().position(|e| e.id == id).ok_or(-9)
    }
    fn tcp_fd(&mut self) -> Result<SocketId> {
        let id = self.new_id()?;
        self.tcp.entries.try_reserve(1).map_err(|_| ENOBUFS)?;
        self.tcp.entries.push(Descriptor::fresh(id));
        Ok(id)
    }
    fn sock(&self, h: Handle) -> &tcp::Socket<'static> {
        match h.device {
            Device::Local => self.sockets.get(h.socket),
            Device::Wire => self.wire.as_ref().unwrap().sockets.get(h.socket),
        }
    }
    fn sock_mut(&mut self, h: Handle) -> &mut tcp::Socket<'static> {
        match h.device {
            Device::Local => self.sockets.get_mut(h.socket),
            Device::Wire => self.wire.as_mut().unwrap().sockets.get_mut(h.socket),
        }
    }
    fn install(&mut self, device: Device, s: tcp::Socket<'static>) -> Handle {
        let socket = match device {
            Device::Local => self.sockets.add(s),
            Device::Wire => self.wire.as_mut().unwrap().sockets.add(s),
        };
        Handle { socket, device }
    }
    fn remove(&mut self, h: Handle) {
        match h.device {
            Device::Local => self.sockets.remove(h.socket),
            Device::Wire => self.wire.as_mut().unwrap().sockets.remove(h.socket),
        };
    }

    // 只接收已经可以从协议栈移除的连接。TIME_WAIT 元组仍按原期限
    // 单独保留。设备连接和未读完的数据一律不缓存。
    fn remove_completed(&mut self, h: Handle) {
        if h.device != Device::Local || self.tcp.idle_local.len() >= 2 {
            self.remove(h);
            return;
        }
        let smoltcp::socket::Socket::Tcp(mut s) = self.sockets.remove(h.socket) else {
            unreachable!()
        };
        // 只有双向队列均已清空、容量仍符合本机连接预算时才保留缓冲。
        // 连接状态已经结束不能单独证明应用已读尽最后一批数据。
        if s.recv_capacity() > LOCAL_RINGS.rx
            || s.send_capacity() > LOCAL_RINGS.tx
            || s.recv_queue() != 0
            || s.send_queue() != 0
            || !matches!(s.state(), State::Closed | State::TimeWait)
            || !self
                .tcp
                .entries
                .iter()
                .any(|e| matches!(e.phase, Phase::Listener { .. }))
            || self.tcp.idle_local.try_reserve_exact(1).is_err()
        {
            return;
        }
        // 此时已不在 SocketSet 中。abort 只将离线对象置回 Closed，不发包。
        s.abort();
        self.tcp.idle_local.push(s);
    }

    fn fresh_socket(
        &mut self,
        device: Device,
        nodelay: bool,
        sizes: BufferSizes,
    ) -> Result<tcp::Socket<'static>> {
        // 仅复用双向容量都精确匹配的本机缓冲区。异构流量不能改变显式
        // SO_SNDBUF/SO_RCVBUF 或回退路径。没有匹配项便把内存还给堆。
        let spare = &mut self.tcp.idle_local;
        let index = spare
            .iter()
            .position(|s| s.recv_capacity() == sizes.rx && s.send_capacity() == sizes.tx);
        let mut s = match (device, index) {
            (Device::Local, Some(i)) => spare.swap_remove(i),
            _ => {
                self.tcp.release_idle();
                return tcp_socket(nodelay, sizes);
            }
        };
        // smoltcp 的 listen/connect 在重新加入接口前重置队列、组装器和
        // 连接元组。配置项在这里按新端点重设，任何失败直接丢弃该对象。
        debug_assert_eq!(s.state(), State::Closed);
        s.set_timeout(None);
        s.set_ack_delay(None);
        s.set_nagle_enabled(!nodelay);
        Ok(s)
    }

    fn pump(&mut self) {
        self.tcp.burst = None;
        self.tcp.settled = None;
        let stamp = now();
        // A local SYN, SYN-ACK, and final ACK traverse the IP device. No
        // endpoint is promoted merely because a listening descriptor exists.
        // Drain incoming packets (including immediate replies) before
        // polling the transmit queues. Only egress can leave more local
        // traffic after that drain. Keep the bound for active exchanges.
        let mut changed = false;
        for _ in 0..4 {
            loop {
                match self
                    .iface
                    .poll_ingress_single(stamp, &mut self.loopback, &mut self.sockets)
                {
                    PollIngressSingleResult::None => break,
                    PollIngressSingleResult::SocketStateChanged => changed = true,
                    PollIngressSingleResult::PacketProcessed => {}
                }
            }
            if self
                .iface
                .poll_egress(stamp, &mut self.loopback, &mut self.sockets)
                == PollResult::None
            {
                self.tcp.settled = Some(stamp);
                break;
            }
        }
        if changed {
            LOCAL_PROGRESS.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(wire) = self.wire.as_mut() {
            let _ = wire.poll(stamp);
        }
        for i in 0..self.tcp.entries.len() {
            match self.tcp.entries[i].phase {
                Phase::Connecting { handle, since } => {
                    let state = self.sock(handle).state();
                    if established(state) {
                        self.tcp.entries[i].phase = Phase::Stream(handle);
                        self.sock_mut(handle).set_timeout(None);
                    } else if state == State::Closed
                        || stamp - since >= Duration::from_millis(CONNECT_LIMIT_MS as u64)
                    {
                        let errno =
                            if stamp - since >= Duration::from_millis(CONNECT_LIMIT_MS as u64) {
                                110
                            } else {
                                111
                            };
                        self.sock_mut(handle).abort();
                        self.remove(handle);
                        let e = &mut self.tcp.entries[i];
                        e.phase = Phase::Failed(errno);
                        if !e.buffers_fixed {
                            e.buffers = BufferSizes::new(RING);
                        }
                        e.pending_error = errno;
                    }
                }
                Phase::Stream(h) => {
                    let state = self.sock(h).state();
                    if matches!(
                        state,
                        State::CloseWait | State::Closing | State::LastAck | State::TimeWait
                    ) {
                        self.tcp.entries[i].peer_fin = true;
                    }
                    if state == State::Closed && !self.tcp.entries[i].peer_fin {
                        // Once a stream has established, Closed without a
                        // peer FIN is a reset. Report it only once.
                        self.tcp.entries[i].peer_fin = true;
                        self.tcp.entries[i].pending_error = 104;
                    }
                    if self.tcp.entries[i].read_shut {
                        while self.sock(h).can_recv() {
                            let _ = self.sock_mut(h).recv(|b| (b.len(), ()));
                        }
                    }
                }
                Phase::Listener { ref slots, .. } => {
                    let local = self.tcp.entries[i].local;
                    // A peer can reset a half-open connection before accept.
                    // Re-arm that slot instead of permanently losing capacity.
                    for j in 0..slots.len() {
                        let Phase::Listener { slots, .. } = &self.tcp.entries[i].phase else {
                            unreachable!()
                        };
                        let h = slots[j];
                        if self.sock(h).state() == State::Closed {
                            let listener = &self.tcp.entries[i];
                            if self.sock(h).recv_capacity() != listener.buffers.rx
                                && let Ok(s) = tcp_socket(listener.nodelay, listener.buffers)
                            {
                                *self.sock_mut(h) = s;
                            }
                            let _ = self.sock_mut(h).listen(local.listen());
                        }
                    }
                }
                _ => {}
            }
        }
        // The queue is chronological. Leave live handshakes and sockets on
        // the wire in smoltcp, without walking the retired tuples each poll.
        while self.tcp.quiet.front().is_some_and(|t| stamp >= t.until) {
            self.tcp.quiet.pop_front();
        }
        for i in (0..self.tcp.closing.len()).rev() {
            let entry = &self.tcp.closing[i];
            let h = entry.handle;
            let s = self.sock(h);
            if s.state() == State::Closed {
                self.remove_completed(h);
                self.tcp.closing.remove(i);
            } else if h.device == Device::Local
                && s.state() == State::TimeWait
                && let Some(remote) = s.remote_endpoint()
            {
                // Both local FINs have crossed the in-memory IP device.
                // Keep the endpoints for smoltcp 0.12's CLOSE_DELAY.
                let quiet = TimeWait {
                    local: entry.local,
                    peer: endpoint(remote),
                    reuse_address: entry.reuse_address,
                    until: stamp + Duration::from_secs(10),
                };
                if self.tcp.quiet.len() == LOCAL_TIME_WAIT {
                    self.tcp.quiet.pop_front();
                } else if self.tcp.quiet.try_reserve(1).is_err() {
                    // No room for a tuple. Keep the original socket instead.
                    continue;
                }
                self.tcp.quiet.push_back(quiet);
                self.remove_completed(h);
                self.tcp.closing.remove(i);
            }
        }
    }
    fn tcp_available(&self, addr: Endpoint, id: SocketId, reuse: bool) -> bool {
        self.tcp.entries.iter().all(|e| {
            e.id == id
                || !e.local.overlaps(addr)
                || (reuse && e.reuse_address && !matches!(e.phase, Phase::Listener { .. }))
        }) && self
            .tcp
            .closing
            .iter()
            .all(|e| !e.local.overlaps(addr) || (reuse && e.reuse_address))
            && self
                .tcp
                .quiet
                .iter()
                .all(|e| !e.local.overlaps(addr) || (reuse && e.reuse_address) || now() >= e.until)
    }
    fn tcp_bind(&mut self, id: SocketId, mut addr: Endpoint) -> Result<()> {
        let index = self.tcp_index(id)?;
        let e = &self.tcp.entries[index];
        if !matches!(e.phase, Phase::Fresh) || e.local.port != 0 {
            return Err(-22);
        }
        if addr.addr != WILDCARD
            && addr.addr[0] != 127
            && !(addr.addr == NIC && self.wire.is_some())
        {
            return Err(-99);
        }
        if addr.port == 0 {
            let start = self.next_port;
            loop {
                addr.port = self.next_port;
                self.next_port = addr.port.checked_add(1).unwrap_or(FIRST_PORT);
                if self.tcp_available(addr, id, false) {
                    break;
                }
                if start == self.next_port {
                    return Err(-98);
                }
            }
        } else if !self.tcp_available(addr, id, e.reuse_address) {
            return Err(-98);
        }
        self.tcp.entries[index].local = addr;
        Ok(())
    }
    fn passive(&mut self, device: Device, index: usize) -> Result<Handle> {
        let listener = &self.tcp.entries[index];
        let local = listener.local;
        let mut s = self.fresh_socket(device, listener.nodelay, listener.buffers)?;
        s.listen(local.listen()).map_err(|_| -22isize)?;
        Ok(self.install(device, s))
    }
    fn listen_tcp(&mut self, id: SocketId, backlog: usize) -> Result<()> {
        let index = self.tcp_index(id)?;
        if !matches!(
            self.tcp.entries[index].phase,
            Phase::Fresh | Phase::Listener { .. }
        ) {
            return Err(-22);
        }
        if self.tcp.entries[index].local.port == 0 {
            self.tcp_bind(id, UNBOUND)?;
        }
        let local = self.tcp.entries[index].local;
        if self.tcp.entries.iter().any(|e| {
            e.id != id && e.local.overlaps(local) && matches!(e.phase, Phase::Listener { .. })
        }) {
            return Err(-98);
        }
        let target = backlog.clamp(1, MAX_BACKLOG);
        let mut new = Vec::new();
        new.try_reserve(2 * target).map_err(|_| ENOBUFS)?;
        for device in [Device::Local, Device::Wire] {
            if device == Device::Wire && (self.wire.is_none() || local.addr[0] == 127) {
                continue;
            }
            let existing = match &self.tcp.entries[index].phase {
                Phase::Listener { slots, .. } => {
                    slots.iter().filter(|h| h.device == device).count()
                }
                _ => 0,
            };
            for _ in existing..target {
                match self.passive(device, index) {
                    Ok(h) => new.push(h),
                    Err(e) => {
                        for h in new {
                            self.remove(h);
                        }
                        return Err(e);
                    }
                }
            }
        }
        if let Phase::Listener { slots, backlog } = &mut self.tcp.entries[index].phase {
            *backlog = target;
            slots.append(&mut new);
        } else {
            self.tcp.entries[index].phase = Phase::Listener {
                slots: new,
                backlog: target,
            };
        }
        // Install passive slots before polling for any queued local SYN.
        self.pump();
        Ok(())
    }
    fn ready_slot(&self, index: usize) -> Result<Option<(usize, Handle)>> {
        let Phase::Listener { slots, .. } = &self.tcp.entries[index].phase else {
            return Err(-22);
        };
        Ok(slots
            .iter()
            .copied()
            .enumerate()
            .find(|(_, h)| matches!(self.sock(*h).state(), State::Established | State::CloseWait)))
    }
    fn accept_tcp(&mut self, id: SocketId) -> Result<(SocketId, Endpoint)> {
        self.pump();
        let i = self.tcp_index(id)?;
        let (at, h) = self.ready_slot(i)?.ok_or(EAGAIN)?;
        let local = endpoint(self.sock(h).local_endpoint().ok_or(ENOTCONN)?);
        let peer = endpoint(self.sock(h).remote_endpoint().ok_or(ENOTCONN)?);
        let Phase::Listener { slots, backlog } = &self.tcp.entries[i].phase else {
            unreachable!()
        };
        let refill = slots.iter().filter(|s| s.device == h.device).count() <= *backlog;
        let id = self.new_id()?;
        self.tcp.entries.try_reserve(1).map_err(|_| ENOBUFS)?;
        let new = if refill {
            Some(self.passive(h.device, i)?)
        } else {
            None
        };
        let Phase::Listener { slots, .. } = &mut self.tcp.entries[i].phase else {
            unreachable!()
        };
        if let Some(new) = new {
            slots[at] = new;
        } else {
            slots.swap_remove(at);
        }
        // IP memberships belong to the listener alone.
        let mut accepted = Descriptor::fresh(id);
        accepted.local = local;
        accepted.peer = Some(peer);
        accepted.reuse_address = self.tcp.entries[i].reuse_address;
        accepted.nodelay = self.tcp.entries[i].nodelay;
        // Report the rings actually used during the handshake.
        accepted.buffers = BufferSizes {
            rx: self.sock(h).recv_capacity(),
            tx: self.sock(h).send_capacity(),
        };
        self.sock_mut(h).set_nagle_enabled(!accepted.nodelay);
        accepted.phase = Phase::Stream(h);
        self.pair_after_accept(&mut accepted, h);
        self.tcp.entries.push(accepted);
        Ok((id, peer))
    }
    fn tcp_storage(&self) -> usize {
        let rings: usize = self
            .sockets
            .iter()
            .chain(self.wire.iter().flat_map(|w| w.sockets.iter()))
            .map(|(_, socket)| match socket {
                smoltcp::socket::Socket::Tcp(s) => ring_storage(s),
                _ => 0,
            })
            .sum();
        rings
            + self
                .tcp
                .entries
                .iter()
                .map(|e| e.local_stream.storage())
                .sum::<usize>()
    }
    // A passive slot has no peer until the stack processes a SYN. On
    // loopback only, a local connect lets us size one empty slot before
    // that SYN. Do not charge the larger ring to every backlog entry.
    // Replacing an idle listener must not disturb any in-flight handshake.
    // 只为可配对的本机端点准备两侧状态。若缺少匹配的监听者，
    // 调用方仍需按普通连接流程判断可达性和错误，不能在这里推断握手完成。
    fn prepare_local_pair(
        &mut self,
        to: Endpoint,
        nodelay: bool,
    ) -> Option<(tcp::Socket<'static>, Handle, tcp::Socket<'static>)> {
        let listener = self
            .tcp
            .entries
            .iter()
            .find(|e| matches!(e.phase, Phase::Listener { .. }) && e.local.overlaps(to))?;
        if listener.buffers_fixed {
            return None;
        }
        let Phase::Listener { slots, .. } = &listener.phase else {
            return None;
        };
        // smoltcp delivers to the first matching socket in set order.
        let h = slots
            .iter()
            .copied()
            .filter(|h| h.device == Device::Local && self.sock(*h).state() == State::Listen)
            .min_by_key(|h| h.socket)?;
        let (local, passive_nodelay) = (listener.local, listener.nodelay);
        // 匹配的空闲缓冲区将被取出，不匹配的会优先释放，按完整一对核算峰值。
        let used = self.tcp_storage();
        let extra = LOCAL_RINGS.rx.next_power_of_two() + LOCAL_RINGS.tx.next_power_of_two();
        if used + 2 * extra > AUTO_BUDGET {
            self.tcp.release_idle();
            return None;
        }
        let mut passive = self
            .fresh_socket(Device::Local, passive_nodelay, LOCAL_RINGS)
            .ok()?;
        passive.listen(local.listen()).ok()?;
        let active = self
            .fresh_socket(Device::Local, nodelay, LOCAL_RINGS)
            .ok()?;
        Some((active, h, passive))
    }
    fn connect_tcp(&mut self, id: SocketId, mut to: Endpoint, nonblocking: bool) -> Result<()> {
        self.pump();
        let i = self.tcp_index(id)?;
        match self.tcp.entries[i].phase {
            Phase::Fresh | Phase::Failed(_) => {}
            Phase::Connecting { .. } => return Err(-114),
            Phase::Stream(_) => return Err(-106),
            Phase::Listener { .. } => return Err(-22),
        }
        if to.addr == WILDCARD {
            to.addr = LOCAL;
        }
        let source = self.source(to)?;
        let device = if to.addr[0] == 127 || to.addr == NIC {
            Device::Local
        } else {
            Device::Wire
        };
        if self.tcp.entries[i].local.port == 0 {
            self.tcp_bind(
                id,
                Endpoint {
                    addr: source,
                    port: 0,
                },
            )?;
        }
        let mut local = self.tcp.entries[i].local;
        if local.addr == WILDCARD {
            local.addr = source;
        }
        if local.addr[0] == 127 && device == Device::Wire {
            return Err(-101);
        }
        if self.tcp.entries.iter().any(|other| {
            other.id != id
                && other.local == local
                && other.peer == Some(to)
                && matches!(other.phase, Phase::Stream(_) | Phase::Connecting { .. })
        }) || self.tcp.closing.iter().any(|e| {
            e.local == local && self.sock(e.handle).remote_endpoint().map(endpoint) == Some(to)
        }) || self
            .tcp
            .quiet
            .iter()
            .any(|t| t.local == local && t.peer == to)
        {
            return Err(-99);
        }
        let e = &self.tcp.entries[i];
        let (fixed, nodelay, buffers) = (e.buffers_fixed, e.nodelay, e.buffers);
        // Only auto-size a local pair when neither end pinned a buffer.
        // If allocation fails, fall back without disturbing the passive slot.
        let (mut s, pending) = if device == Device::Local
            && !fixed
            && let Some((active, h, passive)) = self.prepare_local_pair(to, nodelay)
        {
            (active, Some((h, passive)))
        } else {
            (self.fresh_socket(device, nodelay, buffers)?, None)
        };
        s.set_timeout(Some(Duration::from_millis(CONNECT_LIMIT_MS as u64)));
        let iface = match device {
            Device::Local => &mut self.iface,
            Device::Wire => &mut self.wire.as_mut().ok_or(-101isize)?.iface,
        };
        s.connect(
            iface.context(),
            IpEndpoint::new(to.ip(), to.port),
            local.listen(),
        )
        .map_err(|_| -99isize)?;
        if let Some((h, passive)) = pending {
            *self.sock_mut(h) = passive;
        }
        let sizes = BufferSizes {
            rx: s.recv_capacity(),
            tx: s.send_capacity(),
        };
        let h = self.install(device, s);
        let e = &mut self.tcp.entries[i];
        e.buffers = sizes;
        e.local = local;
        e.peer = Some(to);
        e.phase = Phase::Connecting {
            handle: h,
            since: now(),
        };
        e.pending_error = 0;
        // Let the normal interface poll dispatch a pending local SYN if
        // the peer is not listening yet. This is a single active open:
        // a received RST is final. Nonblocking callers poll immediately.
        if !nonblocking
            && device == Device::Local
            && !self
                .tcp
                .entries
                .iter()
                .any(|s| matches!(s.phase, Phase::Listener { .. }) && s.local.overlaps(to))
        {
            return Err(-115);
        }
        self.pump();
        // A local handshake or reset can finish in this very pump. Check
        // the actual result before parking a blocking caller. Keep the
        // nonblocking EINPROGRESS and subsequent SO_ERROR observation.
        if nonblocking {
            Err(-115)
        } else {
            self.connect_result(i)
        }
    }
    fn connected_tcp(&mut self, id: SocketId) -> Result<()> {
        self.pump();
        self.connect_result(self.tcp_index(id)?)
    }
    fn connect_result(&mut self, i: usize) -> Result<()> {
        match self.tcp.entries[i].phase {
            Phase::Stream(_) => Ok(()),
            Phase::Connecting { .. } => Err(EAGAIN),
            Phase::Failed(e) => {
                self.tcp.entries[i].pending_error = 0;
                Err(-(e as isize))
            }
            _ => Err(ENOTCONN),
        }
    }
    // Flush coalesced local segments before any read, even a peek.
    // Control states, empty requests and backpressure still force a poll.
    fn prepare_io(&mut self, id: SocketId, send: bool, len: usize) -> Result<(usize, Handle)> {
        let i = self.tcp_index(id)?;
        if !send && self.tcp.burst.as_ref().is_some_and(|b| b.pending) {
            self.pump();
            return Ok((i, self.stream(i)?));
        }
        let entry = &self.tcp.entries[i];
        if let Phase::Stream(h) = entry.phase
            && h.device == Device::Local
            && len != 0
            && self.sock(h).state() == State::Established
            && if send {
                !entry.write_shut && self.sock(h).can_send()
            } else {
                !entry.read_shut && (entry.local_stream.promoted() || self.sock(h).can_recv())
            }
        {
            return Ok((i, h));
        }
        self.pump();
        Ok((i, self.stream(i)?))
    }

    fn stream(&self, i: usize) -> Result<Handle> {
        match self.tcp.entries[i].phase {
            Phase::Stream(h) => Ok(h),
            Phase::Connecting { .. } => Err(EAGAIN),
            Phase::Failed(e) => Err(-(e as isize)),
            _ => Err(ENOTCONN),
        }
    }
    fn retire(&mut self, h: Handle, local: Endpoint, reuse: bool) {
        self.sock_mut(h).close();
        if self.sock(h).state() == State::Closed {
            self.remove_completed(h);
            return;
        }
        // Keep the smoltcp socket after the last fd closes so queued payload
        // and FIN can be delivered and acknowledged. Bound detached resources.
        if self.tcp.closing.len() >= MAX_SOCKETS {
            let old = self.tcp.closing.remove(0).handle;
            self.sock_mut(old).abort();
            self.poll_local(now());
            if let Some(wire) = self.wire.as_mut() {
                let _ = wire.poll(now());
            }
            self.remove(old);
        }
        self.tcp.closing.push(Closing {
            handle: h,
            local,
            reuse_address: reuse,
        });
    }
    fn close_tcp(&mut self, id: SocketId) {
        let Ok(i) = self.tcp_index(id) else {
            return;
        };
        let e = self.tcp.entries.swap_remove(i);
        match e.phase {
            Phase::Listener { slots, .. } => {
                // Queued connections already have a peer. smoltcp puts their
                // RST on the interface during dispatch, after abort returns.
                for &h in &slots {
                    self.sock_mut(h).abort();
                }
                self.pump();
                for h in slots {
                    self.remove(h);
                }
                self.tcp.release_idle();
            }
            Phase::Connecting { handle, .. } | Phase::Stream(handle) => {
                self.retire(handle, e.local, e.reuse_address)
            }
            _ => {}
        }
        self.pump();
    }
    pub(super) fn reset_tcp(&mut self) {
        self.tcp.burst = None;
        self.tcp.settled = None;
        while let Some(e) = self.tcp.entries.pop() {
            match e.phase {
                Phase::Listener { slots, .. } => {
                    for h in slots {
                        self.remove(h);
                    }
                }
                Phase::Connecting { handle, .. } | Phase::Stream(handle) => self.remove(handle),
                _ => {}
            }
        }
        while let Some(entry) = self.tcp.closing.pop() {
            self.remove(entry.handle);
        }
        self.tcp.quiet.clear();
        self.tcp.release_idle();
    }
}
pub(crate) fn membership(id: SocketId, group: [u8; 4], interface: u32, join: bool) -> Result<()> {
    with(|n| {
        let i = n.tcp_index(id)?;
        n.tcp.entries[i].groups.update(group, interface, join)
    })
}
pub(crate) fn reuse_address(id: SocketId) -> Result<bool> {
    with(|n| Ok(n.tcp.entries[n.tcp_index(id)?].reuse_address))
}
pub(crate) fn set_reuse_address(id: SocketId, enable: bool) -> Result<()> {
    with(|n| {
        let i = n.tcp_index(id)?;
        n.tcp.entries[i].reuse_address = enable;
        Ok(())
    })
}
pub(crate) fn buffer_capacity(id: SocketId, send: bool) -> Result<usize> {
    with(|n| Ok(n.tcp.entries[n.tcp_index(id)?].buffers.get(send)))
}
pub(crate) fn set_buffer_capacity(id: SocketId, send: bool, bytes: usize) -> Result<()> {
    with(|n| {
        let i = n.tcp_index(id)?;
        let e = &mut n.tcp.entries[i];
        let size = bytes.min(MAX_RING);
        // smoltcp borrows fixed rings through the handshake and data phase.
        // Never replace a live TCP socket and lose queued bytes or state.
        if !matches!(e.phase, Phase::Fresh | Phase::Failed(_)) && e.buffers.get(send) != size {
            return Err(-16); // EBUSY
        }
        e.buffers.set(send, size);
        e.buffers_fixed = true;
        Ok(())
    })
}
// Both SYNs on loopback advertise the local IP MTU less the IPv4 and
// TCP headers. A wire peer can advertise a different MSS which the
// current stack does not expose. Never substitute the local MTU there.
pub(crate) fn max_segment(id: SocketId) -> Result<usize> {
    use smoltcp::{
        phy::Device as _,
        wire::{IPV4_HEADER_LEN, TCP_HEADER_LEN},
    };
    with(|n| {
        let i = n.tcp_index(id)?;
        if let Phase::Stream(h) = n.tcp.entries[i].phase
            && h.device == Device::Local
        {
            Ok(n.loopback.capabilities().ip_mtu() - IPV4_HEADER_LEN - TCP_HEADER_LEN)
        } else {
            Err(-92)
        }
    })
}
pub(crate) fn nodelay(id: SocketId) -> Result<bool> {
    with(|n| Ok(n.tcp.entries[n.tcp_index(id)?].nodelay))
}
pub(crate) fn set_nodelay(id: SocketId, enable: bool) -> Result<()> {
    with(|n| {
        let i = n.tcp_index(id)?;
        n.tcp.entries[i].nodelay = enable;
        // A listener has no user payload. Accept applies the inherited setting
        // when a passive slot becomes a user-visible stream.
        if let Phase::Connecting { handle, .. } | Phase::Stream(handle) = n.tcp.entries[i].phase {
            n.sock_mut(handle).set_nagle_enabled(!enable);
            n.pump();
        }
        Ok(())
    })
}
pub(crate) fn open() -> Result<SocketId> {
    with(Network::tcp_fd)
}
pub(crate) fn close(id: SocketId) {
    with(|n| n.close_tcp(id))
}
pub(crate) fn bind(id: SocketId, local: Endpoint) -> Result<()> {
    with(|n| n.tcp_bind(id, local))
}
pub(crate) fn local(id: SocketId) -> Result<Endpoint> {
    with(|n| Ok(n.tcp.entries[n.tcp_index(id)?].local))
}
pub(crate) fn peer(id: SocketId) -> Result<Endpoint> {
    with(|n| {
        n.pump();
        let i = n.tcp_index(id)?;
        n.stream(i)?;
        n.tcp.entries[i].peer.ok_or(ENOTCONN)
    })
}
pub(crate) fn listen(id: SocketId, backlog: usize) -> Result<()> {
    with(|n| n.listen_tcp(id, backlog))
}
pub(crate) fn listening(id: SocketId) -> bool {
    with(|n| {
        n.tcp_index(id)
            .is_ok_and(|i| matches!(n.tcp.entries[i].phase, Phase::Listener { .. }))
    })
}
pub(crate) fn connect(id: SocketId, to: Endpoint, nonblocking: bool) -> Result<()> {
    with(|n| n.connect_tcp(id, to, nonblocking))
}
#[cfg(target_arch = "riscv64")]
pub(crate) fn connecting_locally(id: SocketId) -> bool {
    with(|n| {
        n.tcp_index(id).is_ok_and(|i| {
            matches!(n.tcp.entries[i].phase, Phase::Connecting {handle,..}
                if handle.device == Device::Local)
        })
    })
}
pub(crate) fn connected(id: SocketId) -> Result<()> {
    with(|n| n.connected_tcp(id))
}
pub(crate) fn accept(id: SocketId) -> Result<(SocketId, Endpoint)> {
    with(|n| n.accept_tcp(id))
}
// Staging is only needed when the accepted prefix straddles the ring end.
fn staging(count: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(count).map_err(|_| -12isize)?;
    data.resize(count, 0);
    Ok(data)
}

pub(crate) fn send(
    id: SocketId,
    len: usize,
    mut copy: impl FnMut(usize, &mut [u8]) -> Result<()>,
) -> Result<usize> {
    with(|n| {
        // A write before connect uses the same EPIPE/SIGPIPE path as a
        // write after shutdown. Reads and peer queries retain ENOTCONN.
        let (i, h) = n
            .prepare_io(id, true, len)
            .map_err(|e| if e == ENOTCONN { -32 } else { e })?;
        if n.tcp.entries[i].write_shut {
            return Err(-32);
        }
        if h.device == Device::Local
            && len != 0
            && let Some(result) = n.deliver_stream(i, h, len, &mut copy)
        {
            return result;
        }
        let s = n.sock_mut(h);
        if !s.may_send() {
            return Err(-32);
        }
        if len == 0 {
            return Ok(0);
        }
        if !s.can_send() {
            return Err(EAGAIN);
        }
        let count = len.min(s.send_capacity() - s.send_queue());
        // Returning zero on a copy fault leaves the write cursor unchanged.
        let direct = s
            .send(|dst| {
                if dst.len() < count {
                    return (0, Ok(false));
                }
                match copy(0, &mut dst[..count]) {
                    Ok(()) => (count, Ok(true)),
                    Err(e) => (0, Err(e)),
                }
            })
            .map_err(|_| -32isize)??;
        let count = if direct {
            count
        } else {
            let mut bytes = staging(count)?;
            copy(0, &mut bytes)?;
            s.send_slice(&bytes).map_err(|_| -32isize)?
        };
        // Dispatch the first write immediately. After its ACK, consecutive
        // short writes to this local stream may share a segment in the same
        // clock tick. A read, readiness poll, close, NODELAY or pressure
        // forces the usual IP/TCP processing. No extra payload allocation.
        let small = h.device == Device::Local
            && s.state() == State::Established
            && s.send_queue() < s.send_capacity() / 2
            && !n.tcp.entries[i].nodelay;
        if small
            && let Some(b) = n.tcp.burst.as_mut()
            && b.sender == id
            && b.stamp == now()
        {
            b.pending = true;
            return Ok(count);
        }
        n.pump();
        // A local pump includes immediate ACKs. Bytes still queued after
        // that exchange signal backpressure, even if our ring has space.
        // Give the peer a turn before both rings fill and each short read
        // has to reopen a zero window for just one more segment.
        if h.device == Device::Local {
            let socket = n.sock(h);
            if !socket.can_send()
                || (socket.state() == State::Established && socket.send_queue() != 0)
            {
                super::note_pressure();
            }
        }
        if small && n.sock(h).send_queue() == 0 && n.sock(h).state() == State::Established {
            n.tcp.burst = Some(Burst {
                sender: id,
                stamp: now(),
                pending: false,
            });
        }
        Ok(count)
    })
}
// 进入这里时已发送 done 字节。后续可用空间或本轮预算不足时保留进度，
// 再次取用户数据也从成功前缀之后开始，不能重复发送首段。
/// A synchronous local ACK can free a whole transmit ring before the
/// writer returns. Use at most one peer window of extra work per syscall.
/// A later fault or a full queue never rolls back the committed prefix.
pub(crate) fn extend_send(
    id: SocketId,
    requested: usize,
    mut done: usize,
    mut copy: impl FnMut(usize, &mut [u8]) -> Result<()>,
) -> usize {
    let budget = with(|n| {
        let i = n.tcp_index(id).ok()?;
        let h = n.stream(i).ok()?;
        let sizes = n.tcp.entries[i].buffers;
        (h.device == Device::Local && sizes.rx > MAX_RING && n.sock(h).send_queue() == 0)
            .then_some(sizes.rx + sizes.tx)
    });
    let Some(budget) = budget else {
        return done;
    };
    let ring = done;
    let limit = requested.min(budget);
    while done < limit && ring != 0 {
        let size = (limit - done).min(ring);
        let Ok(sent) = send(id, size, |offset, dst| copy(done + offset, dst)) else {
            break;
        };
        done += sent;
        if sent < size {
            break;
        }
    }
    done
}

pub(crate) fn recv(
    id: SocketId,
    len: usize,
    peek: bool,
    mut copy: impl FnMut(usize, &[u8]) -> Result<()>,
) -> Result<usize> {
    with(|n| {
        let (i, h) = n.prepare_io(id, false, len)?;
        if n.tcp.entries[i].read_shut || len == 0 {
            return Ok(0);
        }
        if let Some(result) = n.tcp.entries[i].local_stream.receive(len, peek, &mut copy) {
            return result;
        }
        if !n.sock(h).can_recv() {
            let err = core::mem::take(&mut n.tcp.entries[i].pending_error);
            if err != 0 {
                return Err(-(err as isize));
            }
            return if n.sock(h).may_recv() {
                Err(EAGAIN)
            } else {
                Ok(0)
            };
        }
        let s = n.sock_mut(h);
        let full = h.device == Device::Local && !peek && s.recv_queue() == s.recv_capacity();
        let count = len.min(s.recv_queue());
        let mut moved = 0;
        if peek {
            let src = s.peek(count).map_err(|_| ENOTCONN)?;
            if src.len() == count {
                copy(0, src)?;
            } else {
                let mut bytes = staging(count)?;
                let seen = s.peek_slice(&mut bytes).map_err(|_| ENOTCONN)?;
                debug_assert_eq!(seen, count);
                copy(0, &bytes[..seen])?;
            }
            moved = count;
        }
        // All output ranges were checked up front. For a ring wrap copy
        // each contiguous fragment directly into its part of the iovec.
        // Only consume a fragment after a successful store. A later fault
        // returns the transferred prefix without discarding the tail.
        while moved < count {
            let result = s
                .recv(|part| {
                    let take = part.len().min(count - moved);
                    match copy(moved, &part[..take]) {
                        Ok(()) => (take, Ok(take)),
                        Err(error) => (0, Err(error)),
                    }
                })
                .map_err(|_| ENOTCONN)?;
            match result {
                Ok(n) if n != 0 => moved += n,
                Err(e) if moved == 0 => return Err(e),
                _ => break,
            }
        }
        // Adjacent short reads can share a loopback window update.
        // Flush an opening window, the last byte of a burst and any
        // state transition immediately. Wire polls remain unconditional.
        if full
            || h.device != Device::Local
            || s.state() != State::Established
            || !s.can_recv()
            || n.tcp.settled != Some(now())
        {
            n.pump();
        }
        if full {
            super::note_pressure();
        }
        Ok(moved)
    })
}
pub(crate) fn shutdown(id: SocketId, how: usize) -> Result<()> {
    if how > 2 {
        return Err(-22);
    }
    with(|n| {
        n.pump();
        let i = n.tcp_index(id)?;
        let h = n.stream(i)?;
        if how != 1 {
            n.tcp.entries[i].read_shut = true;
            n.tcp.entries[i].local_stream.discard();
        }
        if how != 0 {
            n.tcp.entries[i].write_shut = true;
            n.sock_mut(h).close();
        }
        n.pump();
        Ok(())
    })
}
/// Inspect the state produced by the last pump without recursing into it.
pub(crate) fn retry_ready(id: SocketId, send: bool) -> bool {
    let mut polled = true;
    let (read, write, _, hung_up, error) = events(id, &mut polled);
    hung_up || error || if send { write } else { read }
}
/// One pump advances all TCP sockets. Share its result only within a single
/// synchronous descriptor scan, never across sleeps or user-mode execution.
pub(crate) fn events(id: SocketId, polled: &mut bool) -> (bool, bool, bool, bool, bool) {
    with(|n| {
        let Ok(i) = n.tcp_index(id) else {
            return (false, false, false, false, false);
        };
        // Re-read live queue state, but don't re-run a drained loopback
        // device at the same stack timestamp. A later wire fd in this
        // scan must still get its own device poll.
        if !*polled {
            let settled = matches!(
                n.tcp.entries[i].phase,
                Phase::Stream(h) if h.device == Device::Local && n.sock(h).state() == State::Established
            ) && !n.tcp.burst.as_ref().is_some_and(|b| b.pending)
                && (n.tcp.settled == Some(now())
                    || (n.tcp.entries[i].local_stream.promoted() && !n.peer_unsettled(i)));
            if !settled {
                n.pump();
                *polled = true;
            }
        }
        let e = &n.tcp.entries[i];
        let error = e.pending_error != 0;
        match e.phase {
            Phase::Listener { .. } => (
                n.ready_slot(i).is_ok_and(|s| s.is_some()),
                false,
                false,
                false,
                error,
            ),
            Phase::Stream(h) => {
                let socket = n.sock(h);
                let queued = e.local_stream.readable();
                let rdhup = e.read_shut || !socket.may_recv();
                let writable = socket.can_send() && !n.peer_full(i);
                (
                    rdhup || queued || socket.can_recv() || error,
                    e.write_shut || writable || !socket.may_send(),
                    rdhup,
                    !socket.may_recv() && !socket.may_send(),
                    error,
                )
            }
            Phase::Failed(_) => (true, true, true, true, error),
            _ => (false, false, false, false, error),
        }
    })
}
pub(crate) fn error(id: SocketId) -> Result<i32> {
    with(|n| {
        n.pump();
        let i = n.tcp_index(id)?;
        Ok(core::mem::take(&mut n.tcp.entries[i].pending_error))
    })
}
