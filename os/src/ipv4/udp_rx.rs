// SPDX-License-Identifier: GPL-3.0-only
//! Select the Linux UDP endpoint after smoltcp receives a unicast datagram.
//! A connected socket and a wildcard receiver can share one local port.
use super::*;
use alloc::collections::VecDeque;

struct Message {
    owner: SocketId,
    peer: Endpoint,
    data: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Queue(VecDeque<Message>);

impl Queue {
    pub(super) fn discard(&mut self, id: SocketId) {
        self.0.retain(|m| m.owner != id);
    }

    fn enqueue(&mut self, owner: SocketId, peer: Endpoint, data: &[u8], capacity: usize) {
        let mut count = 0;
        let mut total = data.len();
        for message in self.0.iter().filter(|m| m.owner == owner) {
            count += 1;
            total += message.data.len();
        }
        // Match the smoltcp packet/byte limits. A full receive queue drops
        // the new datagram, including when the kernel heap is exhausted.
        if count >= 8 || total > capacity || self.0.try_reserve(1).is_err() {
            return;
        }
        let mut copy = Vec::new();
        if copy.try_reserve_exact(data.len()).is_ok() {
            copy.extend_from_slice(data);
            self.0.push_back(Message {
                owner,
                peer,
                data: copy,
            });
        }
    }

    fn drain(&mut self, port: u16, entries: &[Socket], set: &mut SocketSet, wire: bool) {
        for entry in entries.iter().filter(|s| s.local.port == port) {
            let handle = if wire {
                entry.wire_handle
            } else {
                entry.local_handle
            };
            let Some(handle) = handle else { continue };
            let socket = set.get_mut::<datagram::Socket>(handle);
            while let Ok((data, meta)) = socket.recv() {
                let peer = endpoint(meta.endpoint);
                let Some(IpAddress::Ipv4(dst)) = meta.local_address else {
                    continue;
                };
                // smoltcp accepts by local address/port. Resolve its actual
                // destination before returning a shared-port packet to userland.
                let target = entries
                    .iter()
                    .filter(|s| {
                        s.local.port == port
                            && (s.local.addr == WILDCARD || s.local.addr == dst.octets())
                            && s.peer.is_none_or(|remote| remote == peer)
                    })
                    .max_by_key(|s| (s.peer.is_some(), s.local.addr != WILDCARD, s.id));
                if let Some(target) = target {
                    let capacity = if wire {
                        target.buffers.rx.min(WIRE_BUFFER)
                    } else {
                        target.buffers.rx
                    };
                    self.enqueue(target.id, peer, data, capacity);
                }
            }
        }
    }
}

pub(super) enum Ready {
    Queued(usize),
    Local(SocketHandle),
    Wire(SocketHandle),
}

fn matching(socket: &mut datagram::Socket<'_>, peer: Option<Endpoint>) -> bool {
    while let Ok((_, m)) = socket.peek() {
        if peer.is_none_or(|p| p == endpoint(m.endpoint)) {
            return true;
        }
        let _ = socket.recv();
    }
    false
}

impl Network {
    pub(super) fn route_datagrams(&mut self, port: u16) {
        if port == 0 {
            return;
        }
        // Shared ports and reduced receive budgets need per-recipient byte
        // accounting. Leave the common single default queue in smoltcp.
        let mut sockets = self.descriptors.iter().filter(|s| s.local.port == port);
        if let Some(first) = sockets.next()
            && (first.buffers.rx < UDP_MAX || sockets.next().is_some())
        {
            self.drain_port(port);
        }
    }

    /// Bind must preserve ownership of datagrams that were already received
    /// before a new socket joined the port.
    pub(super) fn drain_port(&mut self, port: u16) {
        self.received
            .drain(port, &self.descriptors, &mut self.sockets, false);
        if let Some(wire) = &mut self.wire {
            self.received
                .drain(port, &self.descriptors, &mut wire.sockets, true);
        }
    }

    pub(super) fn pending(&mut self, id: SocketId) -> Result<Ready> {
        let socket = self.get(id)?;
        if let Some(index) = self.received.0.iter().position(|m| m.owner == id) {
            return Ok(Ready::Queued(index));
        }
        let stamp = now();
        self.poll_local(stamp);
        let wire_status = if socket.wire_handle.is_some() {
            self.wire.as_mut().unwrap().poll(stamp)
        } else {
            Ok(())
        };
        self.route_datagrams(socket.local.port);
        if let Some(index) = self.received.0.iter().position(|m| m.owner == id) {
            return Ok(Ready::Queued(index));
        }
        if let Some(h) = socket.local_handle
            && matching(self.sockets.get_mut(h), socket.peer)
        {
            return Ok(Ready::Local(h));
        }
        wire_status?;
        if let Some(h) = socket.wire_handle
            && matching(self.wire.as_mut().unwrap().sockets.get_mut(h), socket.peer)
        {
            return Ok(Ready::Wire(h));
        }
        Err(-11)
    }

    pub(super) fn receive(
        &mut self,
        id: SocketId,
        buf: &mut [u8],
        peek: bool,
    ) -> Result<(usize, Endpoint)> {
        let socket = match self.pending(id)? {
            Ready::Queued(index) => {
                let m = &self.received.0[index];
                let n = buf.len().min(m.data.len());
                buf[..n].copy_from_slice(&m.data[..n]);
                let result = (m.data.len(), m.peer);
                if !peek {
                    self.received.0.remove(index);
                }
                return Ok(result);
            }
            Ready::Local(h) => self.sockets.get_mut::<datagram::Socket>(h),
            Ready::Wire(h) => self
                .wire
                .as_mut()
                .unwrap()
                .sockets
                .get_mut::<datagram::Socket>(h),
        };
        let (bytes, peer) = if peek {
            socket.peek().map(|(data, meta)| (data, meta.endpoint))
        } else {
            socket.recv().map(|(data, meta)| (data, meta.endpoint))
        }
        .map_err(|_| -11isize)?;
        let n = buf.len().min(bytes.len());
        buf[..n].copy_from_slice(&bytes[..n]);
        Ok((bytes.len(), endpoint(peer)))
    }
}
