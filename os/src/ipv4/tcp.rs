// SPDX-License-Identifier: GPL-3.0-only
//! TCP stream lifecycle over the same smoltcp interfaces used for UDP.
//! A listener owns passive handshake slots. Accept transfers an established
//! slot intact, including data the peer sent before the application accepted.
use super::{
    BufferSizes, Endpoint, FIRST_PORT, LOCAL, MAX_SOCKETS, Memberships, NIC, Network, Result,
    SocketId, UNBOUND, WILDCARD, endpoint, now, with,
};
use alloc::vec::Vec;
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

const RING: usize = 8192;
const MAX_RING: usize = 32 * 1024;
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
    read_shut: bool,
    write_shut: bool,
    peer_fin: bool,
    pending_error: i32,
    reuse_address: bool,
    nodelay: bool,
    buffers: BufferSizes,
}
impl Descriptor {
    fn fresh(id: SocketId) -> Self {
        Self {
            id,
            local: UNBOUND,
            peer: None,
            phase: Phase::Fresh,
            groups: Memberships::default(),
            read_shut: false,
            write_shut: false,
            peer_fin: false,
            pending_error: 0,
            reuse_address: false,
            nodelay: false,
            // Make room for a burst of writes before advertising a zero
            // window. SO_RCVBUF and SO_SNDBUF override these independently.
            buffers: BufferSizes {
                rx: MAX_RING,
                tx: RING,
            },
        }
    }
}
struct Closing {
    handle: Handle,
    local: Endpoint,
    reuse_address: bool,
}

#[derive(Default)]
pub(super) struct Table {
    entries: Vec<Descriptor>,
    closing: Vec<Closing>,
    burst: Option<Burst>,
}
struct Burst {
    sender: SocketId,
    stamp: Instant,
    pending: bool,
}
impl Table {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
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
    fn pump(&mut self) {
        self.tcp.burst = None;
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
                            let _ = self.sock_mut(h).listen(local.listen());
                        }
                    }
                }
                _ => {}
            }
        }
        for i in (0..self.tcp.closing.len()).rev() {
            let h = self.tcp.closing[i].handle;
            if self.sock(h).state() == State::Closed {
                self.remove(h);
                // Preserve retirement order for bounded TIME_WAIT retention.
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
        let mut s = tcp_socket(listener.nodelay, listener.buffers)?;
        s.listen(local.listen()).map_err(|_| -22isize)?;
        Ok(self.install(device, s))
    }
    fn listen_tcp(&mut self, id: SocketId, backlog: usize) -> Result<()> {
        self.pump();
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
        accepted.buffers = self.tcp.entries[i].buffers;
        self.sock_mut(h).set_nagle_enabled(!accepted.nodelay);
        accepted.phase = Phase::Stream(h);
        self.tcp.entries.push(accepted);
        Ok((id, peer))
    }
    fn connect_tcp(&mut self, id: SocketId, mut to: Endpoint) -> Result<()> {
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
        }) {
            return Err(-99);
        }
        let e = &self.tcp.entries[i];
        let mut s = tcp_socket(e.nodelay, e.buffers)?;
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
        let h = self.install(device, s);
        let e = &mut self.tcp.entries[i];
        e.local = local;
        e.peer = Some(to);
        e.phase = Phase::Connecting {
            handle: h,
            since: now(),
        };
        e.pending_error = 0;
        self.pump();
        Err(-115)
    }
    fn connected_tcp(&mut self, id: SocketId) -> Result<()> {
        self.pump();
        let i = self.tcp_index(id)?;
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
                !entry.read_shut && self.sock(h).can_recv()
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
    // Larger rings must not let detached loopback TIME_WAIT sockets consume
    // the heap needed by accept. Keep the old 32 x 2 x 8 KiB budget, counting
    // buddy allocator blocks. Never evict a stream still flushing data or FIN.
    fn trim_local_time_wait(&mut self) {
        let mut bytes = 0;
        for i in (0..self.tcp.closing.len()).rev() {
            let h = self.tcp.closing[i].handle;
            if h.device != Device::Local || self.sock(h).state() != State::TimeWait {
                continue;
            }
            let s = self.sock(h);
            bytes += s.recv_capacity().next_power_of_two() + s.send_capacity().next_power_of_two();
            if bytes > MAX_SOCKETS * 2 * RING {
                self.tcp.closing.remove(i);
                self.remove(h);
            }
        }
    }
    fn retire(&mut self, h: Handle, local: Endpoint, reuse: bool) {
        self.sock_mut(h).close();
        if self.sock(h).state() == State::Closed {
            self.remove(h);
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
            }
            Phase::Connecting { handle, .. } | Phase::Stream(handle) => {
                self.retire(handle, e.local, e.reuse_address)
            }
            _ => {}
        }
        self.pump();
        self.trim_local_time_wait();
    }
    pub(super) fn reset_tcp(&mut self) {
        self.tcp.burst = None;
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
        Ok(())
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
pub(crate) fn connect(id: SocketId, to: Endpoint) -> Result<()> {
    with(|n| n.connect_tcp(id, to))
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
    mut copy: impl FnMut(&mut [u8]) -> Result<()>,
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
                match copy(&mut dst[..count]) {
                    Ok(()) => (count, Ok(true)),
                    Err(e) => (0, Err(e)),
                }
            })
            .map_err(|_| -32isize)??;
        let count = if direct {
            count
        } else {
            let mut bytes = staging(count)?;
            copy(&mut bytes)?;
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
pub(crate) fn recv(
    id: SocketId,
    len: usize,
    peek: bool,
    copy: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<usize> {
    with(|n| {
        let (i, h) = n.prepare_io(id, false, len)?;
        if n.tcp.entries[i].read_shut || len == 0 {
            return Ok(0);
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
        // Delay consumption until all user stores succeed, including
        // across a ring wrap. PEEK leaves both fragments queued.
        let count = len.min(s.recv_queue());
        let src = s.peek(count).map_err(|_| ENOTCONN)?;
        if src.len() == count {
            copy(src)?;
        } else {
            let mut bytes = staging(count)?;
            let seen = s.peek_slice(&mut bytes).map_err(|_| ENOTCONN)?;
            debug_assert_eq!(seen, count);
            copy(&bytes[..seen])?;
        }
        if !peek {
            let mut left = count;
            while left > 0 {
                left -= s
                    .recv(|part| {
                        let take = part.len().min(left);
                        (take, take)
                    })
                    .map_err(|_| ENOTCONN)?;
            }
        }
        n.pump();
        Ok(count)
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
        if !*polled {
            n.pump();
            *polled = true;
        }
        let Ok(i) = n.tcp_index(id) else {
            return (false, false, false, false, false);
        };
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
                let rdhup = e.read_shut || !socket.may_recv();
                (
                    rdhup || socket.can_recv() || error,
                    e.write_shut || socket.can_send() || !socket.may_send(),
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
