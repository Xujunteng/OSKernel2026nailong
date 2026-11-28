//! SPDX-License-Identifier: GPL-3.0-only
//! Polled single-hart VirtIO Ethernet with a split RX and TX queue.
//! Register transports are supplied by the two QEMU virt platforms.

use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

pub(super) const QUEUE_SIZE: u16 = 8;
const PAGE: usize = 4096;
const FRAME_SIZE: usize = 1536;
const BUFFER_SIZE: usize = FRAME_SIZE + 12;
const POLL_LIMIT: usize = 20_000_000;
const MAC_FEATURE: u32 = 1 << 5;

const ACKNOWLEDGE: u8 = 1;
const DRIVER: u8 = 2;
const DRIVER_OK: u8 = 4;
const FEATURES_OK: u8 = 8;
const FAILED_OR_RESET: u8 = 0x80 | 0x40;

#[derive(Clone, Copy)]
pub(crate) struct Addresses {
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
}

pub(crate) trait Transport {
    #[cfg(any(target_arch = "loongarch64", feature = "net-platform"))]
    fn name(&self) -> &'static str;
    fn modern(&self) -> bool;
    fn status(&self) -> u8;
    fn set_status(&self, value: u8);
    fn features(&self, page: u32) -> u32;
    fn set_features(&self, page: u32, bits: u32);
    fn mac_address(&self) -> Result<[u8; 6], &'static str>;
    fn setup_queue(&mut self, queue: u16, addresses: Addresses) -> Result<(), &'static str>;
    fn notify(&self, queue: u16);
    fn acknowledge(&self);
    fn dma_address(&self, ptr: *const u8, len: usize) -> Option<u64>;
    fn barrier(&self);
    fn ticks(&self) -> u64;
    fn frequency(&self) -> Option<u64>;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    address: u64,
    length: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct Available {
    flags: u16,
    index: u16,
    entries: [u16; QUEUE_SIZE as usize],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UsedEntry {
    id: u32,
    length: u32,
}

#[repr(C)]
struct Used {
    flags: u16,
    index: u16,
    entries: [UsedEntry; QUEUE_SIZE as usize],
}

// The MMIO legacy transport derives both ring addresses from the single PFN.
// The same layout also meets the modern transport's independent alignments.
#[repr(C, align(4096))]
struct Queue {
    desc: [Descriptor; QUEUE_SIZE as usize],
    avail: Available,
    padding: [u8; PAGE - size_of::<[Descriptor; QUEUE_SIZE as usize]>() - size_of::<Available>()],
    used: Used,
}

const _: () = assert!(core::mem::offset_of!(Queue, avail) == 16 * QUEUE_SIZE as usize);
const _: () = assert!(core::mem::offset_of!(Queue, used) == PAGE);

#[repr(C)]
struct Dma {
    rx: Queue,
    tx: Queue,
    rx_packet: [u8; BUFFER_SIZE],
    tx_packet: [u8; BUFFER_SIZE],
}

// The device owns raw accesses to these integers and byte arrays while a
// descriptor is outstanding. Their addresses remain live even after timeout.
static mut DMA: Dma = unsafe { core::mem::zeroed() };
static TAKEN: AtomicBool = AtomicBool::new(false);

pub(crate) struct Device<T: Transport> {
    transport: T,
    dma: *mut Dma,
    mac: [u8; 6],
    header: usize,
    received: u16,
    transmitted: u16,
    timeout_ticks: u64,
    failed: bool,
}

impl<T: Transport> Device<T> {
    pub(super) fn open(transport: T) -> Result<Self, &'static str> {
        let timeout_ticks = transport
            .frequency()
            .and_then(|frequency| frequency.checked_mul(3))
            .filter(|&ticks| ticks != 0)
            .ok_or("invalid network timeout clock")?;
        if TAKEN.swap(true, Ordering::AcqRel) {
            return Err("network DMA is already in use");
        }
        let mut device = Self {
            header: if transport.modern() { 12 } else { 10 },
            transport,
            dma: addr_of_mut!(DMA),
            mac: [0; 6],
            received: 0,
            transmitted: 0,
            timeout_ticks,
            failed: false,
        };
        device.initialize()?;
        Ok(device)
    }

    /// MAC read during VirtIO device initialization.
    pub(crate) fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn reset(&self) -> bool {
        self.transport.set_status(0);
        let started = self.transport.ticks();
        for _ in 0..POLL_LIMIT {
            if self.transport.status() == 0 {
                return true;
            }
            if self.timed_out(started) {
                break;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn timed_out(&self, started: u64) -> bool {
        self.transport.ticks().wrapping_sub(started) >= self.timeout_ticks
    }

    fn initialize(&mut self) -> Result<(), &'static str> {
        if !self.reset() {
            return Err("network reset timed out");
        }
        let hardware = &self.transport;
        hardware.set_status(ACKNOWLEDGE);
        hardware.set_status(ACKNOWLEDGE | DRIVER);
        if hardware.features(0) & MAC_FEATURE == 0 {
            return Err("device lacks a configured MAC");
        }
        hardware.set_features(0, MAC_FEATURE);
        let status = if hardware.modern() {
            if hardware.features(1) & 1 == 0 {
                return Err("device lacks VIRTIO_F_VERSION_1");
            }
            hardware.set_features(1, 1);
            hardware.set_status(ACKNOWLEDGE | DRIVER | FEATURES_OK);
            if hardware.status() & FEATURES_OK == 0 {
                return Err("network features rejected");
            }
            ACKNOWLEDGE | DRIVER | FEATURES_OK
        } else {
            ACKNOWLEDGE | DRIVER
        };
        self.mac = hardware.mac_address()?;
        // SAFETY: a confirmed reset ended the device's access. This handle has
        // exclusive ownership until its next confirmed reset.
        unsafe { core::ptr::write_bytes(self.dma, 0, 1) };
        self.setup(0)?;
        self.setup(1)?;
        // SAFETY: the receive descriptor has not yet been exposed to the device.
        self.post_receive()?;
        self.transport.set_status(status | DRIVER_OK);
        self.transport.notify(0);
        Ok(())
    }

    fn setup(&mut self, index: u16) -> Result<(), &'static str> {
        // SAFETY: addresses refer to disjoint, static queue storage.
        let queue = unsafe {
            match index {
                0 => addr_of_mut!((*self.dma).rx),
                _ => addr_of_mut!((*self.dma).tx),
            }
        };
        // SAFETY: aligned ring fields are valid and currently driver-owned.
        let addresses = unsafe {
            write_volatile(addr_of_mut!((*queue).avail.flags), 1);
            Addresses {
                desc: self.address(addr_of!((*queue).desc))?,
                avail: self.address(addr_of!((*queue).avail))?,
                used: self.address(addr_of!((*queue).used))?,
            }
        };
        self.transport.barrier();
        self.transport.setup_queue(index, addresses)
    }

    fn address<U>(&self, ptr: *const U) -> Result<u64, &'static str> {
        self.transport
            .dma_address(ptr.cast(), size_of::<U>())
            .ok_or("network DMA outside guest RAM")
    }

    fn post_receive(&self) -> Result<(), &'static str> {
        // SAFETY: called before first submission or after the previous RX
        // descriptor was consumed. The only ring entry always points to 0.
        unsafe {
            let queue = addr_of_mut!((*self.dma).rx);
            write_volatile(
                addr_of_mut!((*queue).desc[0]),
                Descriptor {
                    address: self.address(addr_of!((*self.dma).rx_packet))?,
                    length: BUFFER_SIZE as u32,
                    flags: 2,
                    next: 0,
                },
            );
            self.transport.barrier();
            write_volatile(
                addr_of_mut!((*queue).avail.index),
                self.received.wrapping_add(1),
            );
            self.transport.barrier();
        }
        Ok(())
    }

    fn used(&mut self, queue: *const Queue, completed: u16) -> Result<Option<u32>, &'static str> {
        if self.failed || self.transport.status() & FAILED_OR_RESET != 0 {
            return Err("network device requires reset");
        }
        // SAFETY: the device writes this split ring. Only its completed slots
        // are read, with a DMA barrier after observing the used index.
        unsafe {
            let next = read_volatile(addr_of!((*queue).used.index));
            if next == completed {
                return Ok(None);
            }
            self.transport.barrier();
            let entry = read_volatile(addr_of!(
                (*queue).used.entries[usize::from(completed % QUEUE_SIZE)]
            ));
            if next != completed.wrapping_add(1) || entry.id != 0 {
                self.failed = true;
                return Err("invalid network completion");
            }
            self.transport.acknowledge();
            Ok(Some(entry.length))
        }
    }

    /// Submit one raw Ethernet frame. The caller's bytes are copied to DMA.
    pub(super) fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if self.failed || !(14..=FRAME_SIZE).contains(&frame.len()) {
            return Err("network unavailable or invalid Ethernet frame length");
        }
        // SAFETY: the device never uses this queue and packet between completed
        // transmissions. Any failed transmission permanently closes this handle.
        let queue = unsafe {
            let packet = addr_of_mut!((*self.dma).tx_packet);
            let address = self.address(packet)?;
            let bytes = packet.cast::<u8>();
            core::ptr::write_bytes(bytes, 0, self.header);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), bytes.add(self.header), frame.len());
            let queue = addr_of_mut!((*self.dma).tx);
            write_volatile(
                addr_of_mut!((*queue).desc[0]),
                Descriptor {
                    address,
                    length: (self.header + frame.len()) as u32,
                    flags: 0,
                    next: 0,
                },
            );
            self.transport.barrier();
            write_volatile(
                addr_of_mut!((*queue).avail.index),
                self.transmitted.wrapping_add(1),
            );
            self.transport.barrier();
            queue
        };
        self.transport.notify(1);
        let started = self.transport.ticks();
        for _ in 0..POLL_LIMIT {
            match self.used(queue, self.transmitted) {
                Ok(Some(_)) => {
                    self.transmitted = self.transmitted.wrapping_add(1);
                    return Ok(());
                }
                Ok(None) if self.timed_out(started) => break,
                Ok(None) => core::hint::spin_loop(),
                Err(reason) => {
                    self.failed = true;
                    return Err(reason);
                }
            }
        }
        self.failed = true;
        Err("network transmit timed out")
    }

    /// Poll for a frame, consume and replace its receive buffer when ready.
    pub(super) fn receive(&mut self, frame: &mut [u8]) -> Result<Option<usize>, &'static str> {
        // SAFETY: the static RX ring and its backing array remain live.
        let queue = unsafe { addr_of!((*self.dma).rx) };
        let Some(length) = self.used(queue, self.received)? else {
            return Ok(None);
        };
        let length = length as usize;
        if !(self.header + 14..=BUFFER_SIZE).contains(&length) {
            self.failed = true;
            return Err("invalid received frame length");
        }
        let length = length - self.header;
        let outcome = if length <= frame.len() {
            // SAFETY: completion returned the bounded receive buffer to the
            // driver, and it will not be reused until post_receive().
            unsafe {
                core::ptr::copy_nonoverlapping(
                    addr_of!((*self.dma).rx_packet)
                        .cast::<u8>()
                        .add(self.header),
                    frame.as_mut_ptr(),
                    length,
                );
            }
            Ok(Some(length))
        } else {
            Err("receive destination too small")
        };
        self.received = self.received.wrapping_add(1);
        self.post_receive()?;
        self.transport.notify(0);
        outcome
    }
}

impl<T: Transport> Drop for Device<T> {
    fn drop(&mut self) {
        // Retain the claim if the device cannot be confirmed quiescent.
        if self.reset() {
            TAKEN.store(false, Ordering::Release);
        }
    }
}

impl<T: Transport> crate::net_wire::Ethernet for Device<T> {
    fn receive(&mut self, frame: &mut [u8]) -> Result<Option<usize>, &'static str> {
        self.receive(frame)
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        self.send(frame)
    }
}

#[cfg(any(target_arch = "loongarch64", feature = "net-platform"))]
pub(super) fn probe<T: Transport>(mut device: Device<T>) -> Result<(), &'static str> {
    let mac = device.mac();
    crate::println!(
        "[net-platform] transport={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        device.transport.name(),
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5]
    );
    if mac[..5] == [2, 0, 0, 0, 2] && matches!(mac[5], 1 | 2) {
        let frequency = device
            .transport
            .frequency()
            .ok_or("network time frequency")?;
        let start = device.transport.ticks();
        crate::net_wire_probe::verify_peer(&mut device, mac, |device| {
            let ticks = device.transport.ticks().wrapping_sub(start);
            (u128::from(ticks) * 1000 / u128::from(frequency)) as i64
        })?;
        crate::println!("[net-platform] peer={} tcp_bytes=11 udp_bytes=13", mac[5]);
        return Ok(());
    }
    // QEMU user networking, restricted to its own local virtual gateway.
    let local = [10, 0, 2, 15];
    let gateway = [10, 0, 2, 2];
    let mut packet = [0; 60]; // Ethernet minimum length, without the FCS.
    packet[..6].fill(0xff);
    packet[6..12].copy_from_slice(&mac);
    packet[12..22].copy_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
    packet[22..28].copy_from_slice(&mac);
    packet[28..32].copy_from_slice(&local);
    packet[38..42].copy_from_slice(&gateway);
    device.send(&packet)?;
    let mut frame = [0; FRAME_SIZE];
    let started = device.transport.ticks();
    for _ in 0..POLL_LIMIT {
        if device.timed_out(started) {
            break;
        }
        let Some(length) = device.receive(&mut frame)? else {
            core::hint::spin_loop();
            continue;
        };
        if length >= 42
            && frame[..6] == mac
            && frame[6..12] == frame[22..28]
            && frame[12..22] == [0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 2]
            && frame[28..32] == gateway
            && frame[32..38] == mac
            && frame[38..42] == local
        {
            let sender = frame[22..28].try_into().unwrap();
            crate::println!(
                "[net-platform] arp-reply ipv4=10.0.2.2 mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                frame[22],
                frame[23],
                frame[24],
                frame[25],
                frame[26],
                frame[27]
            );
            return echo_gateway(&mut device, sender, local, gateway);
        }
    }
    Err("no ARP reply from QEMU virtual gateway")
}

#[cfg(any(target_arch = "loongarch64", feature = "net-platform"))]
fn checksum(bytes: &[u8]) -> u16 {
    let sum = bytes.chunks(2).fold(0u32, |sum, part| {
        let word = u16::from_be_bytes([part[0], part.get(1).copied().unwrap_or(0)]);
        sum + u32::from(word)
    });
    let folded = (sum >> 16) + (sum & 0xffff);
    !((folded + (folded >> 16)) as u16)
}

#[cfg(any(target_arch = "loongarch64", feature = "net-platform"))]
fn echo_gateway<T: Transport>(
    device: &mut Device<T>,
    gateway_mac: [u8; 6],
    local: [u8; 4],
    gateway: [u8; 4],
) -> Result<(), &'static str> {
    const BODY: &[u8] = b"nailong-virtio";
    const IPV4_LEN: usize = 20;
    const ICMP_LEN: usize = 8 + BODY.len();
    const FRAME_LEN: usize = 14 + IPV4_LEN + ICMP_LEN;
    let mut frame = [0; FRAME_SIZE];
    frame[..6].copy_from_slice(&gateway_mac);
    frame[6..12].copy_from_slice(&device.mac);
    frame[12..14].copy_from_slice(&[0x08, 0]);
    let ip = &mut frame[14..34];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&((IPV4_LEN + ICMP_LEN) as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = 1;
    ip[12..16].copy_from_slice(&local);
    ip[16..20].copy_from_slice(&gateway);
    let ip_checksum = checksum(ip);
    ip[10..12].copy_from_slice(&ip_checksum.to_be_bytes());
    let icmp = &mut frame[34..FRAME_LEN];
    icmp[0] = 8;
    icmp[4..8].copy_from_slice(&[0x6e, 0x6c, 0, 1]);
    icmp[8..].copy_from_slice(BODY);
    let icmp_checksum = checksum(icmp);
    icmp[2..4].copy_from_slice(&icmp_checksum.to_be_bytes());
    device.send(&frame[..60])?;

    let started = device.transport.ticks();
    for _ in 0..POLL_LIMIT {
        if device.timed_out(started) {
            break;
        }
        let Some(length) = device.receive(&mut frame)? else {
            core::hint::spin_loop();
            continue;
        };
        if length < FRAME_LEN
            || frame[..6] != device.mac
            || frame[6..12] != gateway_mac
            || frame[12..14] != [0x08, 0]
        {
            continue;
        }
        let ip = &frame[14..34];
        let icmp = &frame[34..FRAME_LEN];
        if ip[0] == 0x45
            && u16::from_be_bytes([ip[2], ip[3]]) as usize == IPV4_LEN + ICMP_LEN
            && ip[9] == 1
            && ip[12..16] == gateway
            && ip[16..20] == local
            && checksum(ip) == 0
            && icmp[..2] == [0, 0]
            && icmp[4..8] == [0x6e, 0x6c, 0, 1]
            && &icmp[8..] == BODY
            && checksum(icmp) == 0
        {
            crate::println!(
                "[net-platform] icmp-reply ipv4=10.0.2.2 payload_bytes={}",
                BODY.len()
            );
            return Ok(());
        }
    }
    Err("no valid ICMP reply from QEMU virtual gateway")
}
