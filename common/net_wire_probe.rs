// SPDX-License-Identifier: GPL-3.0-only
//! Two isolated Ethernet peers for a real no-heap ARP, TCP and UDP round trip.

use crate::net_wire::{Device, DeviceBuffers, Ethernet, FRAME_BYTES};
use smoltcp::iface::{Config, Interface, SocketSet, SocketStorage};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, IpCidr, Ipv4Address};

const CLIENT: Ipv4Address = Ipv4Address::new(192, 0, 2, 1);
const SERVER: Ipv4Address = Ipv4Address::new(192, 0, 2, 2);
const TCP_PAYLOAD: &[u8] = b"stream-data";
const UDP_PAYLOAD: &[u8] = b"datagram-data";
const QUEUE_DEPTH: usize = 4;

struct FrameQueue {
    data: [[u8; FRAME_BYTES]; QUEUE_DEPTH],
    sizes: [usize; QUEUE_DEPTH],
    head: usize,
    len: usize,
    arp: usize,
    ipv4: usize,
}

impl FrameQueue {
    const fn new() -> Self {
        Self {
            data: [[0; FRAME_BYTES]; QUEUE_DEPTH],
            sizes: [0; QUEUE_DEPTH],
            head: 0,
            len: 0,
            arp: 0,
            ipv4: 0,
        }
    }
}

struct Link<'a> {
    rx: &'a mut FrameQueue,
    tx: &'a mut FrameQueue,
}

impl Ethernet for Link<'_> {
    fn receive(&mut self, frame: &mut [u8]) -> Result<Option<usize>, &'static str> {
        if self.rx.len == 0 {
            return Ok(None);
        }
        let head = self.rx.head;
        let size = self.rx.sizes[head];
        let output = frame.get_mut(..size).ok_or("wire probe RX capacity")?;
        output.copy_from_slice(&self.rx.data[head][..size]);
        self.rx.head = (head + 1) % QUEUE_DEPTH;
        self.rx.len -= 1;
        Ok(Some(size))
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if self.tx.len == QUEUE_DEPTH {
            return Err("wire probe queue full");
        }
        let tail = (self.tx.head + self.tx.len) % QUEUE_DEPTH;
        self.tx.data[tail][..frame.len()].copy_from_slice(frame);
        self.tx.sizes[tail] = frame.len();
        self.tx.len += 1;
        match &frame[12..14] {
            [0x08, 0x06] => self.tx.arp += 1,
            [0x08, 0x00] => self.tx.ipv4 += 1,
            _ => {}
        }
        Ok(())
    }
}

struct SocketBuffers {
    tcp_rx: [u8; 256],
    tcp_tx: [u8; 256],
    udp_rx: [u8; 256],
    udp_tx: [u8; 256],
    udp_rx_meta: [udp::PacketMetadata; 2],
    udp_tx_meta: [udp::PacketMetadata; 2],
}

impl SocketBuffers {
    const fn new() -> Self {
        Self {
            tcp_rx: [0; 256],
            tcp_tx: [0; 256],
            udp_rx: [0; 256],
            udp_tx: [0; 256],
            udp_rx_meta: [udp::PacketMetadata::EMPTY; 2],
            udp_tx_meta: [udp::PacketMetadata::EMPTY; 2],
        }
    }
}

/// The one-time boot probe keeps frame buffers out of the kernel stack.
pub struct ProbeStorage {
    frames: [FrameQueue; 2],
    devices: [DeviceBuffers; 2],
    sockets: [SocketBuffers; 2],
}

impl ProbeStorage {
    pub const fn new() -> Self {
        Self {
            frames: [const { FrameQueue::new() }; 2],
            devices: [const { DeviceBuffers::new() }; 2],
            sockets: [const { SocketBuffers::new() }; 2],
        }
    }
}

pub struct ResultCounts {
    pub tcp_bytes: usize,
    pub udp_bytes: usize,
    pub arp_frames: usize,
    pub ipv4_frames: usize,
}

fn interface<Link: Ethernet>(
    link: &mut Link,
    buffers: &mut DeviceBuffers,
    ip: Ipv4Address,
    mac: [u8; 6],
) -> Interface {
    let mut config = Config::new(EthernetAddress(mac).into());
    config.random_seed = u64::from(mac[5]);
    let mut iface = Interface::new(config, &mut Device::new(link, buffers), Instant::ZERO);
    iface.update_ip_addrs(|addresses| addresses.push(IpCidr::new(ip.into(), 24)).unwrap());
    iface
}

fn poll(
    iface: &mut Interface,
    sockets: &mut SocketSet<'_>,
    buffers: &mut DeviceBuffers,
    rx: &mut FrameQueue,
    tx: &mut FrameQueue,
    now: Instant,
) -> Result<(), &'static str> {
    let mut link = Link { rx, tx };
    let mut device = Device::new(&mut link, buffers);
    iface.poll(now, &mut device, sockets);
    match device.take_error() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub fn verify(storage: &mut ProbeStorage) -> Result<ResultCounts, &'static str> {
    let [client_frames, server_frames] = &mut storage.frames;
    for queue in [&mut *client_frames, &mut *server_frames] {
        queue.head = 0;
        queue.len = 0;
        queue.arp = 0;
        queue.ipv4 = 0;
    }
    let [client_device, server_device] = &mut storage.devices;
    let [client_buffers, server_buffers] = &mut storage.sockets;
    let mut client = interface(
        &mut Link {
            rx: client_frames,
            tx: server_frames,
        },
        client_device,
        CLIENT,
        [2, 0, 0, 0, 0, 1],
    );
    let mut server = interface(
        &mut Link {
            rx: server_frames,
            tx: client_frames,
        },
        server_device,
        SERVER,
        [2, 0, 0, 0, 0, 2],
    );
    let mut client_slots = [SocketStorage::EMPTY; 2];
    let mut server_slots = [SocketStorage::EMPTY; 2];
    let mut clients = SocketSet::new(&mut client_slots[..]);
    let mut servers = SocketSet::new(&mut server_slots[..]);

    let (client_tcp, client_udp) = add_sockets(&mut clients, client_buffers);
    let (server_tcp, server_udp) = add_sockets(&mut servers, server_buffers);
    let tcp_server = servers.get_mut::<tcp::Socket>(server_tcp);
    tcp_server.listen(9001).map_err(|_| "wire TCP listen")?;
    clients
        .get_mut::<tcp::Socket>(client_tcp)
        .connect(client.context(), (SERVER, 9001), 9003)
        .map_err(|_| "wire TCP connect")?;
    let udp_client = clients.get_mut::<udp::Socket>(client_udp);
    udp_client.bind(9004).map_err(|_| "wire UDP client bind")?;
    udp_client
        .send_slice(UDP_PAYLOAD, (SERVER, 9002))
        .map_err(|_| "wire UDP send")?;
    servers
        .get_mut::<udp::Socket>(server_udp)
        .bind(9002)
        .map_err(|_| "wire UDP server bind")?;

    let mut tcp_sent = false;
    let mut tcp_received = false;
    let mut udp_received = false;
    let mut payload = [0; 32];
    for tick in 0..200 {
        let now = Instant::from_millis(i64::from(tick) * 5);
        poll(
            &mut client,
            &mut clients,
            client_device,
            client_frames,
            server_frames,
            now,
        )?;
        poll(
            &mut server,
            &mut servers,
            server_device,
            server_frames,
            client_frames,
            now,
        )?;
        let tcp_client = clients.get_mut::<tcp::Socket>(client_tcp);
        if !tcp_sent && tcp_client.can_send() {
            let count = tcp_client
                .send_slice(TCP_PAYLOAD)
                .map_err(|_| "wire TCP send")?;
            if count != TCP_PAYLOAD.len() {
                return Err("wire TCP short send");
            }
            tcp_sent = true;
        }
        let tcp_server = servers.get_mut::<tcp::Socket>(server_tcp);
        if !tcp_received && tcp_server.can_recv() {
            let count = tcp_server
                .recv_slice(&mut payload)
                .map_err(|_| "wire TCP receive")?;
            if &payload[..count] != TCP_PAYLOAD {
                return Err("wire TCP payload mismatch");
            }
            tcp_received = true;
        }
        let udp_server = servers.get_mut::<udp::Socket>(server_udp);
        if !udp_received && udp_server.can_recv() {
            let (count, source) = udp_server
                .recv_slice(&mut payload)
                .map_err(|_| "wire UDP receive")?;
            if &payload[..count] != UDP_PAYLOAD || source.endpoint != (CLIENT, 9004).into() {
                return Err("wire UDP payload or source mismatch");
            }
            udp_received = true;
        }
        if tcp_received && udp_received {
            return Ok(ResultCounts {
                tcp_bytes: TCP_PAYLOAD.len(),
                udp_bytes: UDP_PAYLOAD.len(),
                arp_frames: client_frames.arp + server_frames.arp,
                ipv4_frames: client_frames.ipv4 + server_frames.ipv4,
            });
        }
    }
    Err("wire probe timed out")
}

fn add_sockets<'a>(
    sockets: &mut SocketSet<'a>,
    buffers: &'a mut SocketBuffers,
) -> (smoltcp::iface::SocketHandle, smoltcp::iface::SocketHandle) {
    let tcp_handle = sockets.add(tcp::Socket::new(
        tcp::SocketBuffer::new(&mut buffers.tcp_rx[..]),
        tcp::SocketBuffer::new(&mut buffers.tcp_tx[..]),
    ));
    let udp_handle = sockets.add(udp::Socket::new(
        udp::PacketBuffer::new(&mut buffers.udp_rx_meta[..], &mut buffers.udp_rx[..]),
        udp::PacketBuffer::new(&mut buffers.udp_tx_meta[..], &mut buffers.udp_tx[..]),
    ));
    (tcp_handle, udp_handle)
}

/// Exchange real TCP and UDP traffic with an isolated second guest.
#[cfg(feature = "net-platform")]
pub fn verify_peer<Link: Ethernet>(
    link: &mut Link,
    mac: [u8; 6],
    millis: impl Fn(&Link) -> i64,
) -> Result<(), &'static str> {
    let is_client = mac[5] == 1;
    let (local, peer, udp_port, peer_port) = if is_client {
        (CLIENT, SERVER, 9004, 9002)
    } else {
        (SERVER, CLIENT, 9002, 9004)
    };
    let mut device_buffers = DeviceBuffers::new();
    let mut iface = interface(link, &mut device_buffers, local, mac);
    let mut buffers = SocketBuffers::new();
    let mut slots = [SocketStorage::EMPTY; 2];
    let mut sockets = SocketSet::new(&mut slots[..]);
    let (tcp_handle, udp_handle) = add_sockets(&mut sockets, &mut buffers);
    let tcp = sockets.get_mut::<tcp::Socket>(tcp_handle);
    if is_client {
        tcp.connect(iface.context(), (peer, 9001), 9003)
            .map_err(|_| "hardware TCP connect")?;
    } else {
        tcp.listen(9001).map_err(|_| "hardware TCP listen")?;
    }
    sockets
        .get_mut::<udp::Socket>(udp_handle)
        .bind(udp_port)
        .map_err(|_| "hardware UDP bind")?;
    let mut tcp_sent = false;
    let mut tcp_received = 0;
    let mut tcp_payload = [0; TCP_PAYLOAD.len()];
    let mut udp_received = false;
    let mut next_datagram = 0;
    let mut complete_at = None;
    while millis(link) < 5_000 {
        let now = millis(link);
        let mut device = Device::new(link, &mut device_buffers);
        iface.poll(Instant::from_millis(now), &mut device, &mut sockets);
        if let Some(error) = device.take_error() {
            return Err(error);
        }
        let tcp = sockets.get_mut::<tcp::Socket>(tcp_handle);
        if !tcp_sent && tcp.can_send() {
            tcp_sent = tcp
                .send_slice(TCP_PAYLOAD)
                .map_err(|_| "hardware TCP send")?
                == TCP_PAYLOAD.len();
            if !tcp_sent {
                return Err("hardware TCP short send");
            }
        }
        if tcp_received < TCP_PAYLOAD.len() && tcp.can_recv() {
            tcp_received += tcp
                .recv_slice(&mut tcp_payload[tcp_received..])
                .map_err(|_| "hardware TCP receive")?;
        }
        let udp = sockets.get_mut::<udp::Socket>(udp_handle);
        if !udp_received && udp.can_recv() {
            let (payload, meta) = udp.recv().map_err(|_| "hardware UDP receive")?;
            if payload != UDP_PAYLOAD || meta.endpoint != (peer, peer_port).into() {
                return Err("hardware UDP payload or source mismatch");
            }
            udp_received = true;
        }
        if now >= next_datagram && udp.can_send() {
            udp.send_slice(UDP_PAYLOAD, (peer, peer_port))
                .map_err(|_| "hardware UDP send")?;
            next_datagram = now + 100;
        }
        if tcp_sent && tcp_received == TCP_PAYLOAD.len() && udp_received {
            if tcp_payload != TCP_PAYLOAD {
                return Err("hardware TCP payload mismatch");
            }
            if now - *complete_at.get_or_insert(now) >= 300 {
                return Ok(());
            }
        }
        core::hint::spin_loop();
    }
    Err("hardware TCP/UDP peer timed out")
}

#[cfg(feature = "net-platform")]
pub fn boot_probe() {
    use core::sync::atomic::{AtomicBool, Ordering};

    static STARTED: AtomicBool = AtomicBool::new(false);
    static mut STORAGE: ProbeStorage = ProbeStorage::new();
    assert!(!STARTED.swap(true, Ordering::AcqRel));
    // SAFETY: this is the only access to the probe's private storage.
    let storage = unsafe { &mut *core::ptr::addr_of_mut!(STORAGE) };
    let result = verify(storage).expect("ARP/TCP/UDP wire probe");
    crate::println!(
        "[a-net-wire] tcp_bytes={} udp_bytes={} arp_frames={} ipv4_frames={}",
        result.tcp_bytes,
        result.udp_bytes,
        result.arp_frames,
        result.ipv4_frames,
    );
}
