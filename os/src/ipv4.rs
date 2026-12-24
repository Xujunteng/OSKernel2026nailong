// SPDX-License-Identifier: GPL-3.0-only
//! Disk-suite IPv4 UDP and TCP endpoints on a local IPv4 interface and A's VirtIO Ethernet link.
use crate::{
    net,
    net_wire::{Device, DeviceBuffers},
    sync::UPSafeCell,
};
use alloc::{vec, vec::Vec};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::Medium,
    socket::udp as datagram,
    time::Instant,
    wire::{
        EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint,
        Ipv4Address,
    },
};

#[path = "ipv4/multicast.rs"]
mod multicast;
#[path = "ipv4/tcp.rs"]
pub(crate) mod tcp;
#[path = "ipv4/udp_rx.rs"]
mod udp_rx;
#[cfg(target_arch = "riscv64")]
pub(crate) use udp_rx::burst as local_burst;

use multicast::{Memberships, is_group};

const LOCAL: [u8; 4] = [127, 0, 0, 1];
const NIC: [u8; 4] = [10, 0, 2, 15]; // QEMU user networking default guest address
const WILDCARD: [u8; 4] = [0; 4];
const UDP_MAX: usize = 65_535 - 20 - 8;
// Datagram length and aggregate receive credit are different limits.
// Allow an unconfigured receiver one additional full datagram. Sender,
// explicit socket limits, packet count and the shared memory cap stay fixed.
const UDP_DEFAULT_RX: usize = 2 * UDP_MAX;
const WIRE_MAX: usize = 1500 - 20 - 8;
const WIRE_PACKETS: usize = 8;
const WIRE_BUFFER: usize = 2 * WIRE_MAX;
const FIRST_PORT: u16 = 49152;
const MAX_SOCKETS: usize = 32;
pub(crate) type SocketId = usize;

// Backpressure is a reason to recheck local network descriptors before the
// next device tick. It never establishes readiness or changes the timeout.
static PRESSURE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
pub(crate) fn pressure_epoch() -> usize {
    PRESSURE.load(core::sync::atomic::Ordering::Relaxed)
}
fn note_pressure() {
    PRESSURE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}
type Result<T> = core::result::Result<T, isize>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    pub addr: [u8; 4],
    pub port: u16,
}
const UNBOUND: Endpoint = Endpoint {
    addr: WILDCARD,
    port: 0,
};
impl Endpoint {
    fn overlaps(self, other: Self) -> bool {
        self.port == other.port
            && (self.addr == WILDCARD || other.addr == WILDCARD || self.addr == other.addr)
    }
    fn ip(self) -> IpAddress {
        IpAddress::Ipv4(Ipv4Address::from(self.addr))
    }
    fn listen(self) -> IpListenEndpoint {
        IpListenEndpoint {
            addr: (self.addr != WILDCARD).then(|| self.ip()),
            port: self.port,
        }
    }
}
fn endpoint(remote: IpEndpoint) -> Endpoint {
    let IpAddress::Ipv4(addr) = remote.addr;
    Endpoint {
        addr: addr.octets(),
        port: remote.port,
    }
}
fn now() -> Instant {
    #[cfg(target_arch = "riscv64")]
    let (ticks, frequency) = (
        crate::timer::get_time() as u64,
        crate::timer::frequency() as u64,
    );
    #[cfg(target_arch = "loongarch64")]
    let (ticks, frequency) = (
        crate::la::constant_clock::ticks(),
        crate::la::constant_clock::frequency().expect("constant clock"),
    );
    Instant::from_millis((ticks / (frequency / 1_000).max(1)) as i64)
}

// Allocate on bind, not socket creation. A failed reservation is reported before
// exposing the bind. The single-hart kernel has a bounded heap shared with the VFS.
fn buffer(capacity: usize) -> Result<datagram::PacketBuffer<'static>> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).map_err(|_| -105isize)?; // ENOBUFS
    bytes.resize(capacity, 0);
    Ok(datagram::PacketBuffer::new(
        vec![datagram::PacketMetadata::EMPTY; WIRE_PACKETS],
        bytes,
    ))
}

#[derive(Clone, Copy)]
struct BufferSizes {
    rx: usize,
    tx: usize,
}
impl BufferSizes {
    fn new(bytes: usize) -> Self {
        Self {
            rx: bytes,
            tx: bytes,
        }
    }
    fn get(self, send: bool) -> usize {
        if send { self.tx } else { self.rx }
    }
    fn set(&mut self, send: bool, bytes: usize) {
        if send {
            self.tx = bytes;
        } else {
            self.rx = bytes;
        }
    }
}

// smoltcp first selects a socket by address and port. Keep staging space
// independent of the final recipient's limits until UDP peer selection.
fn bound_socket(local: Endpoint, capacity: usize) -> Result<datagram::Socket<'static>> {
    let mut s = datagram::Socket::new(buffer(capacity)?, buffer(capacity)?);
    s.bind(local.listen()).map_err(|_| -22isize)?;
    Ok(s)
}

struct Wire {
    link: net::Link,
    buffers: DeviceBuffers,
    iface: Interface,
    sockets: SocketSet<'static>,
}
impl Wire {
    fn discover() -> Option<Self> {
        // SAFETY: the boot hart owns the identity-mapped VirtIO windows.
        // A's fixed driver claims its static DMA buffers exclusively.
        let mut link = match unsafe { net::open() } {
            Ok(nic) => nic?,
            Err(e) => {
                #[cfg(target_arch = "loongarch64")]
                crate::println!("[la-net] NIC initialization: {}", e);
                #[cfg(target_arch = "riscv64")]
                log::warn!("UDP NIC initialization: {}", e);
                return None;
            }
        };
        let mut buffers = DeviceBuffers::new();
        let mut cfg = Config::new(EthernetAddress(link.mac()).into());
        #[cfg(target_arch = "riscv64")]
        {
            cfg.random_seed = crate::timer::get_time() as u64;
        }
        #[cfg(target_arch = "loongarch64")]
        {
            cfg.random_seed = crate::la::constant_clock::ticks();
        }
        let mut iface = Interface::new(cfg, &mut Device::new(&mut link, &mut buffers), now());
        iface.update_ip_addrs(|ips| {
            ips.push(IpCidr::new(Ipv4Address::from(NIC).into(), 24))
                .unwrap()
        });
        iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::new(10, 0, 2, 2))
            .unwrap();
        Some(Self {
            link,
            buffers,
            iface,
            sockets: SocketSet::new(Vec::new()),
        })
    }
    fn poll(&mut self, timestamp: Instant) -> Result<()> {
        let mut device = Device::new(&mut self.link, &mut self.buffers);
        self.iface.poll(timestamp, &mut device, &mut self.sockets);
        device.take_error().map_or(Ok(()), |_| Err(-5))
    }
}

struct Socket {
    id: SocketId,
    local: Endpoint,
    peer: Option<Endpoint>,
    reuse_address: bool,
    buffers: BufferSizes,
    groups: Memberships,
    received: udp_rx::Queue,
    last_wire_poll: Option<Instant>,
    wire_handle: Option<SocketHandle>,
}
impl Socket {
    fn wire_peer(&self) -> bool {
        self.wire_handle.is_some()
            && self
                .peer
                .is_some_and(|p| p.addr[0] != 127 && p.addr != NIC && !is_group(p.addr))
    }
    fn receive_limit(&self) -> usize {
        if self.wire_peer() {
            self.buffers.rx.min(WIRE_BUFFER)
        } else {
            self.buffers.rx
        }
    }
}

#[cfg(target_arch = "loongarch64")]
use local_ip::Loopback;
#[cfg(not(target_arch = "loongarch64"))]
use smoltcp::phy::Loopback;

// The kernel's page-aligned buddy allocator can put both the socket ring
// and an IP packet at identical page indexes in QEMU's translation cache.
// Offset the packet by a page when this fits the existing allocation class.
// Give smoltcp exactly the original byte slice in both directions.
#[cfg(target_arch = "loongarch64")]
mod local_ip {
    use alloc::{collections::VecDeque, vec, vec::Vec};
    use smoltcp::{phy, time::Instant};

    pub(super) struct Packet {
        storage: Vec<u8>,
        start: usize,
    }

    pub(super) struct Loopback(VecDeque<Packet>);

    impl Loopback {
        pub(super) fn new(medium: phy::Medium) -> Self {
            debug_assert_eq!(medium, phy::Medium::Ip);
            Self(VecDeque::new())
        }
    }

    impl phy::Device for Loopback {
        type RxToken<'a> = Packet;
        type TxToken<'a> = &'a mut Self;

        fn capabilities(&self) -> phy::DeviceCapabilities {
            phy::Loopback::new(phy::Medium::Ip).capabilities()
        }

        fn receive(&mut self, _: Instant) -> Option<(Packet, &mut Self)> {
            Some((self.0.pop_front()?, self))
        }

        fn transmit(&mut self, _: Instant) -> Option<&mut Self> {
            Some(self)
        }
    }

    impl phy::TxToken for &mut Loopback {
        fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, emit: F) -> R {
            let page = crate::la::mm::PAGE_SIZE;
            let start = if len.next_power_of_two() - len >= page {
                page
            } else {
                0
            };
            let mut storage = vec![0; len + start];
            let result = emit(&mut storage[start..]);
            self.0.push_back(Packet { storage, start });
            result
        }
    }

    impl phy::RxToken for Packet {
        fn consume<R, F: FnOnce(&[u8]) -> R>(self, receive: F) -> R {
            receive(&self.storage[self.start..])
        }
    }
}

struct Network {
    loopback: Loopback,
    iface: Interface,
    sockets: SocketSet<'static>,
    wire: Option<Wire>,
    descriptors: Vec<Socket>,
    udp_storage: udp_rx::Payloads,
    tcp: tcp::Table,
    next_id: SocketId,
    #[cfg(target_arch = "riscv64")]
    local_sender: Option<SocketId>,
    #[cfg(target_arch = "loongarch64")]
    udp_turn: Option<(SocketId, SocketId)>,
    next_port: u16,
}
impl Network {
    fn new() -> Self {
        let mut loopback = Loopback::new(Medium::Ip);
        let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut loopback, now());
        let wire = Wire::discover();
        iface.update_ip_addrs(|ips| {
            ips.push(IpCidr::new(Ipv4Address::from(LOCAL).into(), 8))
                .unwrap();
            if wire.is_some() {
                ips.push(IpCidr::new(Ipv4Address::from(NIC).into(), 32))
                    .unwrap();
            }
        });
        // /8 local aliases use the same loopback device as 127.0.0.1.
        iface.set_any_ip(true);
        iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::from(LOCAL))
            .unwrap();
        Self {
            loopback,
            iface,
            sockets: SocketSet::new(Vec::new()),
            wire,
            descriptors: Vec::new(),
            udp_storage: udp_rx::Payloads::default(),
            tcp: tcp::Table::default(),
            next_id: 1,
            #[cfg(target_arch = "riscv64")]
            local_sender: None,
            #[cfg(target_arch = "loongarch64")]
            udp_turn: None,
            next_port: FIRST_PORT,
        }
    }
    fn slot(&self, id: SocketId) -> Result<usize> {
        self.descriptors.iter().position(|s| s.id == id).ok_or(-9)
    }
    fn get(&self, id: SocketId) -> Result<&Socket> {
        Ok(&self.descriptors[self.slot(id)?])
    }
    fn new_id(&mut self) -> Result<SocketId> {
        if self.descriptors.len() + self.tcp.len() >= MAX_SOCKETS {
            return Err(-23);
        }
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(-23isize)?;
        Ok(id)
    }
    fn create(&mut self) -> Result<SocketId> {
        let id = self.new_id()?;
        self.descriptors.try_reserve(1).map_err(|_| -105isize)?;
        self.descriptors.push(Socket {
            id,
            local: UNBOUND,
            peer: None,
            reuse_address: false,
            buffers: BufferSizes {
                rx: UDP_DEFAULT_RX,
                tx: UDP_MAX,
            },
            groups: Memberships::default(),
            received: udp_rx::Queue::default(),
            last_wire_poll: None,
            wire_handle: None,
        });
        Ok(id)
    }
    fn close(&mut self, id: SocketId) {
        if let Ok(i) = self.slot(id) {
            self.drain_port(self.descriptors[i].local.port);
            let s = self.descriptors.swap_remove(i);
            self.udp_storage
                .close(&s.received, self.descriptors.is_empty());
            if let Some(h) = s.wire_handle {
                self.wire.as_mut().unwrap().sockets.remove(h);
            }
        }
    }
    fn poll_local(&mut self, time: Instant) {
        // smoltcp polls ingress before egress. Process outbound IP packets in a
        // second pass so a local TCP peer can receive now.
        self.iface.poll(time, &mut self.loopback, &mut self.sockets);
        self.iface.poll(time, &mut self.loopback, &mut self.sockets);
    }
    fn available(&self, local: Endpoint, reuse: bool) -> bool {
        self.descriptors
            .iter()
            .all(|s| !s.local.overlaps(local) || (reuse && s.reuse_address))
    }
    fn bind(&mut self, id: SocketId, mut local: Endpoint) -> Result<()> {
        let index = self.slot(id)?;
        if self.descriptors[index].local.port != 0 {
            return Err(-22);
        }
        if local.addr != WILDCARD
            && local.addr[0] != 127
            && !is_group(local.addr)
            && !(local.addr == NIC && self.wire.is_some())
        {
            return Err(-99);
        }
        if local.port == 0 {
            let first = self.next_port;
            loop {
                local.port = self.next_port;
                self.next_port = local.port.checked_add(1).unwrap_or(FIRST_PORT);
                if self.available(local, false) {
                    break;
                }
                if self.next_port == first {
                    return Err(-98);
                }
            }
        } else if !self.available(local, self.descriptors[index].reuse_address) {
            return Err(-98);
        }
        let wire_socket = if self.wire.is_some() && local.addr[0] != 127 && !is_group(local.addr) {
            Some(bound_socket(local, WIRE_BUFFER)?)
        } else {
            None
        };
        if self.descriptors.iter().any(|s| s.local.port == local.port) {
            self.drain_port(local.port);
        }
        let s = &mut self.descriptors[index];
        s.wire_handle = wire_socket.map(|udp| self.wire.as_mut().unwrap().sockets.add(udp));
        s.local = local;
        Ok(())
    }
    fn source(&self, dest: Endpoint) -> Result<[u8; 4]> {
        if dest.port == 0 {
            return Err(-22);
        }
        if dest.addr[0] == 127 || dest.addr == WILDCARD {
            return Ok(LOCAL);
        }
        if self.wire.is_some() {
            Ok(NIC)
        } else {
            Err(-101)
        }
    }
    fn udp_source(&self, dest: Endpoint) -> Result<[u8; 4]> {
        if is_group(dest.addr) && dest.port != 0 {
            return Ok(LOCAL);
        }
        self.source(dest)
    }
    fn connect(&mut self, id: SocketId, to: Option<Endpoint>) -> Result<()> {
        let index = self.slot(id)?;
        if let Some(dest) = to {
            let source = self.udp_source(dest)?;
            if self.descriptors[index].local.port == 0 {
                self.bind(
                    id,
                    Endpoint {
                        addr: source,
                        port: 0,
                    },
                )?;
            }
        }
        self.drain_port(self.descriptors[index].local.port);
        self.descriptors[index].peer = to.map(|mut e| {
            if e.addr == WILDCARD {
                e.addr = LOCAL;
            }
            e
        });
        Ok(())
    }
    fn udp_peer(&self, s: &Socket, source: [u8; 4]) -> Endpoint {
        Endpoint {
            addr: if s.local.addr == WILDCARD || is_group(s.local.addr) {
                source
            } else {
                s.local.addr
            },
            port: s.local.port,
        }
    }
    // 没有逐包指定目标时才使用已连接的默认对端。先确定本次报文的目标，
    // 再选择源地址，不能沿用上一份发往不同目的地的报文所选的路由。
    fn send(&mut self, id: SocketId, to: Option<Endpoint>, data: Vec<u8>) -> Result<udp::Sent> {
        let before = self.get(id)?;
        let mut to = to.or(before.peer).ok_or(-89isize)?;
        let source = self.udp_source(to)?;
        if to.addr == WILDCARD {
            to.addr = LOCAL;
        }
        let multicast = is_group(to.addr);
        let is_local = to.addr[0] == 127 || to.addr == NIC || multicast;
        if data.len() > before.buffers.tx || (!is_local && data.len() > WIRE_MAX) {
            return Err(-90);
        }
        if !is_local && before.local.addr[0] == 127 {
            return Err(-101);
        }
        let s = if before.local.port == 0 {
            self.bind(id, UNBOUND)?;
            self.get(id)?
        } else {
            before
        };
        let peer = self.udp_peer(s, source);
        if multicast {
            return Ok(self.deliver_multicast(id, to, peer, data));
        }
        if is_local {
            // UDP send completion does not depend on the recipient having
            // space. Transfer the validated payload, including empty datagrams.
            return Ok(self.deliver_local(id, to, peer, data));
        }
        let tx = s.buffers.tx;
        let handle = s.wire_handle.ok_or(-101isize)?;
        let mut meta = datagram::UdpMetadata::from(IpEndpoint::new(to.ip(), to.port));
        meta.local_address = Some(peer.ip());
        let stamp = now();
        let wire = self.wire.as_mut().ok_or(-101isize)?;
        wire.poll(stamp)?;
        let socket = wire.sockets.get_mut::<datagram::Socket>(handle);
        if socket.send_queue() + data.len() > tx {
            return Err(-11);
        }
        socket.send_slice(&data, meta).map_err(|e| match e {
            datagram::SendError::BufferFull => -11isize,
            datagram::SendError::Unaddressable => -22,
        })?;
        wire.poll(stamp)?;
        Ok(udp::Sent::new(data.len()))
    }
}
static NETWORK: UPSafeCell<Option<Network>> = unsafe { UPSafeCell::new(None) };
fn with<T>(f: impl FnOnce(&mut Network) -> T) -> T {
    f(NETWORK.exclusive_access().get_or_insert_with(Network::new))
}
// A hint for one voluntary yield before parking, never proof of readiness.
// IDs do not repeat. A stale hint can only cost a single retry.
#[cfg(target_arch = "riscv64")]
pub(crate) fn take_local_turn(id: SocketId) -> bool {
    with(|n| n.local_sender.take() == Some(id))
}

/// The local IP device is installed once and has no carrier transitions.
pub(crate) fn loopback_up() -> bool {
    with(|net| net.iface.has_ip_addr(Ipv4Address::from(LOCAL)))
}

pub(crate) fn reset() {
    if let Some(n) = NETWORK.exclusive_access().as_mut() {
        n.reset_tcp();
        while let Some(s) = n.descriptors.last() {
            n.close(s.id);
        }
        n.poll_local(now());
        if let Some(w) = n.wire.as_mut() {
            let _ = w.poll(now());
        }
    }
}

pub(crate) mod udp {
    pub(crate) use super::udp_rx::{pop_resident, push_resident};
    use super::*;
    pub(crate) fn membership(
        id: SocketId,
        group: [u8; 4],
        interface: u32,
        join: bool,
    ) -> Result<()> {
        with(|n| {
            let i = n.slot(id)?;
            n.descriptors[i].groups.update(group, interface, join)
        })
    }
    pub(crate) fn reuse_address(id: SocketId) -> Result<bool> {
        with(|n| Ok(n.get(id)?.reuse_address))
    }
    pub(crate) fn set_reuse_address(id: SocketId, enable: bool) -> Result<()> {
        with(|n| {
            let i = n.slot(id)?;
            n.descriptors[i].reuse_address = enable;
            Ok(())
        })
    }
    pub(crate) fn buffer_capacity(id: SocketId, send: bool) -> Result<usize> {
        with(|n| {
            let s = n.get(id)?;
            let bytes = s.buffers.get(send);
            if s.wire_peer() {
                Ok(bytes.min(WIRE_BUFFER))
            } else {
                Ok(bytes)
            }
        })
    }
    pub(crate) fn set_buffer_capacity(id: SocketId, send: bool, bytes: usize) -> Result<()> {
        with(|n| {
            let i = n.slot(id)?;
            let socket = &n.descriptors[i];
            // Account already received packets under their previous limit.
            if !send && socket.local.port != 0 {
                n.drain_port(socket.local.port);
            }
            n.descriptors[i].buffers.set(send, bytes.min(UDP_MAX));
            Ok(())
        })
    }
    pub(crate) fn open() -> Result<SocketId> {
        with(Network::create)
    }
    pub(crate) fn close(id: SocketId) {
        with(|n| n.close(id));
    }
    pub(crate) fn bind(id: SocketId, local: Endpoint) -> Result<()> {
        with(|n| n.bind(id, local))
    }
    pub(crate) fn local(id: SocketId) -> Result<Endpoint> {
        with(|n| Ok(n.get(id)?.local))
    }
    pub(crate) fn connect(id: SocketId, to: Option<Endpoint>) -> Result<()> {
        with(|n| n.connect(id, to))
    }
    pub(crate) fn peer(id: SocketId) -> Result<Endpoint> {
        with(|n| n.get(id)?.peer.ok_or(-107))
    }
    pub(crate) struct Sent {
        pub bytes: usize,
        pub readable: Option<SocketId>,
        pub pressure: bool,
        #[cfg(target_arch = "loongarch64")]
        pub reply: bool,
    }
    impl Sent {
        pub(super) fn new(bytes: usize) -> Self {
            Self {
                bytes,
                readable: None,
                pressure: false,
                #[cfg(target_arch = "loongarch64")]
                reply: false,
            }
        }
    }
    // As with recv, copy is synchronous and must not schedule or re-enter
    // the network. Publish only a completely overwritten datagram.
    pub(crate) fn send(
        id: SocketId,
        to: Option<Endpoint>,
        len: usize,
        copy: impl FnOnce(&mut [u8]) -> Result<()>,
    ) -> Result<Sent> {
        with(|n| {
            let mut data = n.udp_storage.take(len)?;
            copy(&mut data)?;
            n.send(id, to, data)
        })
    }
    // User ranges have already been checked. The copy runs synchronously
    // on this hart and must not re-enter the network or schedule a task.
    pub(crate) fn recv(
        id: SocketId,
        peek: bool,
        copy: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<(usize, Endpoint)> {
        with(|n| n.receive(id, peek, copy))
    }
    // A waiter only needs to recheck the local queue before parking.
    // The ordinary timed retry still polls the NIC.
    pub(crate) fn queued(id: SocketId) -> Option<bool> {
        with(|n| n.get(id).ok().map(|s| !s.received.is_empty()))
    }
    pub(crate) fn events(id: SocketId, tcp_polled: bool) -> (bool, bool) {
        with(|n| {
            let Ok(i) = n.slot(id) else {
                return (false, false);
            };
            let read = n.pending(i, tcp_polled).is_ok();
            let s = &n.descriptors[i];
            // Local delivery has no outstanding transmit queue. Unconnected
            // sockets can choose a local destination even if the NIC is busy.
            if s.peer
                .is_some_and(|p| p.addr[0] == 127 || p.addr == NIC || is_group(p.addr))
            {
                return (read, true);
            }
            let unconnected = s.peer.is_none();
            let tx = s.buffers.tx;
            let (Some(h), Some(w)) = (s.wire_handle, n.wire.as_mut()) else {
                return (read, unconnected);
            };
            let status = w.poll(now());
            let socket = w.sockets.get::<datagram::Socket>(h);
            (
                read,
                unconnected || (status.is_ok() && socket.can_send() && socket.send_queue() < tx),
            )
        })
    }
}
