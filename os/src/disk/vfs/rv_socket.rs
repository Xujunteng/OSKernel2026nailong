// SPDX-License-Identifier: GPL-3.0-only
//! Linux socket ABI. Descriptors use the normal VFS open-file table.
use super::{
    EBADF, EFAULT, EINVAL, FileState, IoError, O_CLOEXEC, O_NONBLOCK, O_PATH, Object, PIPE_BUF,
    Result, User, read_iovec, unix,
};
use crate::ipv4::{Endpoint, SocketId, tcp, udp};
use alloc::vec::Vec;

const AF_INET: u16 = 2;
const SOCK_STREAM: usize = 1;
const SOCK_DGRAM: usize = 2;
const SOL_SOCKET: usize = 1;
const SO_REUSEADDR: usize = 2;
const SO_ERROR: usize = 4;
const SO_SNDBUF: usize = 7;
const SO_RCVBUF: usize = 8;
const IPPROTO_IP: usize = 0;
const MCAST_JOIN_GROUP: usize = 42;
const MCAST_LEAVE_GROUP: usize = 45;
const IPPROTO_TCP: usize = 6;
const TCP_NODELAY: usize = 1;
const SO_RCVTIMEO: usize = 20;
const SO_SNDTIMEO: usize = 21;
const MSG_PEEK: usize = 0x02;
const MSG_TRUNC: usize = 0x20;
const MSG_DONTWAIT: usize = 0x40;
const MSG_NOSIGNAL: usize = 0x4000;
const MAX_DATAGRAM: usize = 65535 - 20 - 8;
const EAGAIN: isize = -11;
const EMSGSIZE: isize = -90;
const EOPNOTSUPP: isize = -95;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Stream,
    Datagram,
}

#[derive(Clone, Copy)]
pub(crate) struct SocketFile {
    id: SocketId,
    kind: Kind,
    receive_timeout_us: Option<u64>,
    send_timeout_us: Option<u64>,
}

impl SocketFile {
    fn transfer<U: User>(
        self,
        call: usize,
        [ptr, len, flags, addr, addr_len]: [usize; 5],
        status_flags: usize,
    ) -> Result<Option<Attempt>> {
        let send = matches!(call, 64 | 66 | 206);
        let flags = if matches!(call, 206 | 207) { flags } else { 0 };
        let allowed = MSG_DONTWAIT
            | if send {
                MSG_NOSIGNAL
            } else {
                MSG_PEEK | MSG_TRUNC
            };
        if flags & !allowed != 0 {
            return Err(EOPNOTSUPP);
        }
        // A single smoltcp stream operation can transfer at most one
        // ring's capacity. Avoid staging a datagram-sized copy on every
        // short write or read retry. Datagram writes remain atomic.
        let limit = match self.kind {
            Kind::Stream => tcp::buffer_capacity(self.id, send)?,
            Kind::Datagram => MAX_DATAGRAM,
        };
        let msg = Buffers::from_user::<U>(
            ptr,
            len,
            matches!(call, 65 | 66),
            send,
            limit,
            send && self.kind == Kind::Datagram,
        )?;
        let transfer = if send {
            match msg.send::<U>(
                self,
                if call == 206 && addr != 0 && self.kind == Kind::Datagram {
                    Some(address::<U>(addr, addr_len)?)
                } else {
                    None
                },
            ) {
                Ok(done) => return Ok(Some(done)),
                Err(error) => Err(error),
            }
        } else {
            let from = if call == 207 && addr != 0 {
                let size = if self.kind == Kind::Datagram { 16 } else { 0 };
                Some(Output::check::<U>(addr, addr_len, size)?)
            } else {
                None
            };
            msg.receive::<U>(self, flags, from)
        };
        #[cfg(target_arch = "riscv64")]
        if transfer == Err(-32) && flags & MSG_NOSIGNAL == 0 && self.kind == Kind::Stream {
            crate::task::disk_suite::signals::broken_pipe();
        }
        self.can_wait(
            status_flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0,
            send,
            transfer,
        )
    }
    fn get_option<U: User>(self, level: usize, name: usize, ptr: usize, size: usize) -> Result<()> {
        if level == IPPROTO_TCP && name == TCP_NODELAY && self.kind == Kind::Stream {
            let out = Output::check::<U>(ptr, size, 4)?;
            return out.store::<U>(&i32::from(tcp::nodelay(self.id)?).to_ne_bytes(), out.size);
        }
        if level != SOL_SOCKET {
            return Err(-92);
        }
        let len = match name {
            SO_REUSEADDR | 3 | 4 | SO_SNDBUF | SO_RCVBUF | 30 | 38 | 39 => 4,
            SO_RCVTIMEO | SO_SNDTIMEO => 16,
            _ => return Err(-92),
        };
        let out = Output::check::<U>(ptr, size, len)?;
        let mut raw = [0; 16];
        if len == 4 {
            let value: i32 = match name {
                SO_REUSEADDR => i32::from(match self.kind {
                    Kind::Stream => tcp::reuse_address(self.id)?,
                    Kind::Datagram => udp::reuse_address(self.id)?,
                }),
                SO_SNDBUF | SO_RCVBUF => match self.kind {
                    Kind::Stream => tcp::buffer_capacity(self.id, name == SO_SNDBUF)? as i32,
                    Kind::Datagram => udp::buffer_capacity(self.id, name == SO_SNDBUF)? as i32,
                },
                3 => {
                    if self.kind == Kind::Stream {
                        1
                    } else {
                        2
                    }
                } // SO_TYPE
                4 if self.kind == Kind::Stream => tcp::error(self.id)?,
                30 if self.kind == Kind::Stream => i32::from(tcp::listening(self.id)),
                38 => {
                    if self.kind == Kind::Stream {
                        6
                    } else {
                        17
                    }
                } // SO_PROTOCOL
                39 => i32::from(AF_INET),
                _ => 0,
            };
            raw[..4].copy_from_slice(&value.to_ne_bytes());
        } else {
            let us = if name == SO_RCVTIMEO {
                self.receive_timeout_us
            } else {
                self.send_timeout_us
            }
            .unwrap_or(0);
            raw[..8].copy_from_slice(&((us / 1_000_000) as i64).to_ne_bytes());
            raw[8..].copy_from_slice(&((us % 1_000_000) as i64).to_ne_bytes());
        }
        out.store::<U>(&raw, out.size)
    }
    fn set_option<U: User>(
        &mut self,
        level: usize,
        name: usize,
        ptr: usize,
        size: usize,
    ) -> Result<()> {
        if level == IPPROTO_IP && matches!(name, MCAST_JOIN_GROUP | MCAST_LEAVE_GROUP) {
            // LP64 group_req has a u32 ifindex, four padding bytes and an
            // aligned sockaddr_storage. Validate the whole user object.
            let mut req = [0; 136];
            if (size as i32) < req.len() as i32 {
                return Err(EINVAL);
            }
            U::load(ptr, &mut req)?;
            if u16::from_ne_bytes([req[8], req[9]]) != AF_INET {
                return Err(EINVAL);
            }
            let interface = u32::from_ne_bytes(req[..4].try_into().unwrap());
            let group = req[12..16].try_into().unwrap();
            let join = name == MCAST_JOIN_GROUP;
            return match self.kind {
                Kind::Stream => tcp::membership(self.id, group, interface, join),
                Kind::Datagram => udp::membership(self.id, group, interface, join),
            };
        }
        if (level == SOL_SOCKET && matches!(name, SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF))
            || (level == IPPROTO_TCP && name == TCP_NODELAY && self.kind == Kind::Stream)
        {
            if (size as i32) < 4 {
                return Err(EINVAL);
            }
            let mut raw = [0; 4];
            U::load(ptr, &mut raw)?;
            let value = i32::from_ne_bytes(raw);
            if level == SOL_SOCKET && matches!(name, SO_SNDBUF | SO_RCVBUF) {
                let send = name == SO_SNDBUF;
                // Linux accounts for packet overhead by doubling the request.
                // Bound the unsigned request before converting it to a ring size.
                let minimum = if send { 4608 } else { 2304 };
                let bytes = (value as u32).saturating_mul(2).max(minimum) as usize;
                return match self.kind {
                    Kind::Stream => tcp::set_buffer_capacity(self.id, send, bytes),
                    Kind::Datagram => udp::set_buffer_capacity(self.id, send, bytes),
                };
            }
            let enabled = value != 0;
            return match (level, self.kind) {
                (IPPROTO_TCP, _) => tcp::set_nodelay(self.id, enabled),
                (_, Kind::Stream) => tcp::set_reuse_address(self.id, enabled),
                (_, Kind::Datagram) => udp::set_reuse_address(self.id, enabled),
            };
        }
        if level != SOL_SOCKET || !matches!(name, SO_RCVTIMEO | SO_SNDTIMEO) {
            return Err(-92);
        }
        if (size as i32) < 16 {
            return Err(EINVAL);
        }
        let mut raw = [0; 16];
        U::load(ptr, &mut raw)?;
        let sec = i64::from_ne_bytes(raw[..8].try_into().unwrap());
        let us = i64::from_ne_bytes(raw[8..].try_into().unwrap());
        if !(0..1_000_000).contains(&us) {
            return Err(-33);
        }
        let timeout = if sec < 0 {
            Some(0)
        } else if sec == 0 && us == 0 {
            None
        } else {
            Some(
                (sec as u64)
                    .saturating_mul(1_000_000)
                    .saturating_add(us as u64),
            )
        };
        if name == SO_RCVTIMEO {
            self.receive_timeout_us = timeout;
        } else {
            self.send_timeout_us = timeout;
        }

        Ok(())
    }

    pub(super) fn close(self) {
        match self.kind {
            Kind::Datagram => udp::close(self.id),
            Kind::Stream => tcp::close(self.id),
        }
    }

    pub(super) fn events(self) -> (u16, u16) {
        let (read, write, rdhup, hup, error) = match self.kind {
            Kind::Datagram => (
                udp::readable(self.id),
                udp::writable(self.id),
                false,
                false,
                false,
            ),
            Kind::Stream => tcp::events(self.id),
        };
        let ready = (u16::from(read) * (super::POLLIN | super::POLLRDNORM))
            | (u16::from(write) * (super::POLLOUT | super::POLLWRNORM))
            | (u16::from(rdhup) * super::POLLRDHUP);
        (
            ready,
            (u16::from(hup) * super::POLLHUP) | (u16::from(error) * super::POLLERR),
        )
    }

    fn can_wait(
        self,
        nonblocking: bool,
        send: bool,
        result: Result<usize>,
    ) -> Result<Option<Attempt>> {
        match result {
            Err(EAGAIN) if !nonblocking => Ok(Some(Attempt::Wait {
                socket: self.id,
                timeout_us: if send {
                    self.send_timeout_us
                } else {
                    self.receive_timeout_us
                },
            })),
            other => other.map(|count| Some(Attempt::Done(count))),
        }
    }
}

pub(crate) enum Attempt {
    Datagram(udp::Sent),
    Done(usize),
    WaitLocal(u64),
    Wait {
        socket: SocketId,
        timeout_us: Option<u64>,
    },
}

fn address<U: User>(ptr: usize, len: usize) -> Result<Endpoint> {
    if (len as i32) < 16 {
        return Err(EINVAL);
    }
    let mut bytes = [0; 16];
    U::load(ptr, &mut bytes)?;
    if u16::from_ne_bytes([bytes[0], bytes[1]]) != AF_INET {
        return Err(-97);
    }
    Ok(Endpoint {
        addr: bytes[4..8].try_into().unwrap(),
        port: u16::from_be_bytes([bytes[2], bytes[3]]),
    })
}

/// Linux value-result buffers copy only the caller's capacity and return the
/// full result length, including for a zero-capacity query.
struct Output {
    ptr: usize,
    len_ptr: usize,
    size: usize,
}

impl Output {
    fn check<U: User>(ptr: usize, len_ptr: usize, full: usize) -> Result<Self> {
        let mut len = [0; 4];
        U::load(len_ptr, &mut len)?;
        let capacity = i32::from_ne_bytes(len);
        if capacity < 0 {
            return Err(EINVAL);
        }
        let size = (capacity as usize).min(full);
        if !U::check(len_ptr, 4, true) || (size != 0 && !U::check(ptr, size, true)) {
            return Err(EFAULT);
        }
        Ok(Self { ptr, len_ptr, size })
    }

    fn store<U: User>(&self, bytes: &[u8], reported: usize) -> Result<()> {
        if self.size != 0 {
            U::store(self.ptr, &bytes[..self.size])?;
        }
        U::store(self.len_ptr, &(reported as u32).to_ne_bytes())
    }

    fn address<U: User>(&self, endpoint: Endpoint) -> Result<()> {
        let mut bytes = [0; 16];
        bytes[..2].copy_from_slice(&AF_INET.to_ne_bytes());
        bytes[2..4].copy_from_slice(&endpoint.port.to_be_bytes());
        bytes[4..8].copy_from_slice(&endpoint.addr);
        self.store::<U>(&bytes, bytes.len())
    }
}

impl FileState {
    fn new_socket<U: User>(
        &mut self,
        family: usize,
        flags: usize,
        protocol: usize,
    ) -> Result<usize> {
        if family != usize::from(AF_INET) {
            return Err(-97);
        } // EAFNOSUPPORT
        if flags & !(0xf | O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let kind = match (flags & 0xf, protocol) {
            (SOCK_DGRAM, 0 | 17) => Kind::Datagram,
            (SOCK_STREAM, 0 | 6) => Kind::Stream,
            _ => return Err(-93),
        };
        // A newly created network namespace has no configured interfaces.
        // Never attach new sockets to the initial namespace's IPv4 stack.
        // Inherited socket descriptions continue using the original stack.
        if self.processes[self.active].net != 0 {
            return Err(-100); // ENETDOWN
        }
        let number = self.next_open_fd::<U>()?;
        let socket = SocketFile {
            id: match kind {
                Kind::Datagram => udp::open()?,
                Kind::Stream => tcp::open()?,
            },
            kind,
            receive_timeout_us: None,
            send_timeout_us: None,
        };
        self.install(
            number,
            Object::Socket(socket),
            2 | (flags & (O_NONBLOCK | O_CLOEXEC)),
        );
        Ok(number)
    }

    fn accept<U: User>(
        &mut self,
        socket: SocketFile,
        listener_flags: usize,
        address: usize,
        address_len: usize,
        flags: usize,
    ) -> Result<Option<Attempt>> {
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let number = self.next_open_fd::<U>()?;
        let accepted = tcp::accept(socket.id);
        let (child, peer) = match accepted {
            Ok(pair) => pair,
            Err(e) => return socket.can_wait(listener_flags & O_NONBLOCK != 0, false, Err(e)),
        };
        // Only a successful accept has a peer to copy out. A non-listener
        // or an empty nonblocking queue must not touch either user pointer.
        if address != 0
            && let Err(e) =
                Output::check::<U>(address, address_len, 16).and_then(|out| out.address::<U>(peer))
        {
            tcp::close(child);
            return Err(e);
        }
        self.install(
            number,
            Object::Socket(SocketFile {
                id: child,
                ..socket
            }),
            2 | flags,
        );
        Ok(Some(Attempt::Done(number)))
    }

    pub(crate) fn socket_call<U: User>(
        &mut self,
        call: usize,
        [fd, b, c, d, e, f]: [usize; 6],
        expected: Option<SocketId>,
    ) -> Result<Option<Attempt>> {
        if call == 198 {
            if fd == usize::from(unix::AF_UNIX) {
                return Ok(None);
            }
            return Ok(Some(Attempt::Done(self.new_socket::<U>(fd, b, c)?)));
        }
        let (slot, file) = self.open_file(fd)?;
        if file.flags & O_PATH != 0 {
            return if (63..=66).contains(&call) {
                Ok(None)
            } else {
                Err(EBADF)
            };
        }
        if matches!(file.object, Object::UnixSocket(_)) {
            if expected.is_some() {
                return Err(EBADF);
            }
            return Ok(None);
        }
        if let Object::UnixStream(stream) = file.object {
            if expected.is_some() {
                return Err(EBADF);
            }
            return self.local_socket::<U>(stream, call, [b, c, d, e, f], file.flags);
        }
        let Object::Socket(socket) = file.object else {
            if expected.is_some() {
                return Err(EBADF);
            }
            return if (63..=66).contains(&call) {
                Ok(None)
            } else {
                Err(-88)
            };
        };
        if expected.is_some_and(|id| id != socket.id) {
            return Err(EBADF);
        }
        if matches!(call, 63..=66 | 206 | 207) {
            return socket.transfer::<U>(call, [b, c, d, e, f], file.flags);
        }
        match call {
            200 => {
                let local = address::<U>(b, c)?;
                // Check the caller at bind time, including inherited sockets.
                // Port zero requests an automatically assigned local port.
                if (1..1024).contains(&local.port)
                    && !self
                        .credentials
                        .capable(crate::linux_credentials::CAP_NET_BIND_SERVICE)
                {
                    return Err(-13); // EACCES
                }
                match socket.kind {
                    Kind::Stream => tcp::bind(socket.id, local)?,
                    Kind::Datagram => udp::bind(socket.id, local)?,
                }
            }
            201 if socket.kind == Kind::Stream => {
                // Linux clamps a negative backlog to the implementation maximum.
                tcp::listen(socket.id, b as i32 as u32 as usize)?;
            }
            202 | 242 if socket.kind == Kind::Stream => {
                return self.accept::<U>(socket, file.flags, b, c, if call == 242 { d } else { 0 });
            }
            203 if socket.kind == Kind::Stream => {
                let result = if expected.is_some() {
                    tcp::connected(socket.id)
                } else {
                    tcp::connect(socket.id, address::<U>(b, c)?)
                };
                if file.flags & O_NONBLOCK == 0 && matches!(result, Err(-115 | EAGAIN)) {
                    return socket.can_wait(false, true, Err(EAGAIN));
                }
                result?;
            }
            203 => {
                if (c as i32) < 2 {
                    return Err(EINVAL);
                }
                let mut family = [0; 2];
                U::load(b, &mut family)?;
                let to = if u16::from_ne_bytes(family) == 0 {
                    None
                } else {
                    Some(address::<U>(b, c)?)
                };
                udp::connect(socket.id, to)?;
            }
            204 | 205 => {
                let endpoint = match (call, socket.kind) {
                    (204, Kind::Datagram) => udp::local(socket.id)?,
                    (204, Kind::Stream) => tcp::local(socket.id)?,
                    (_, Kind::Datagram) => udp::peer(socket.id)?,
                    (_, Kind::Stream) => tcp::peer(socket.id)?,
                };
                Output::check::<U>(b, c, 16)?.address::<U>(endpoint)?;
            }
            210 if socket.kind == Kind::Stream => tcp::shutdown(socket.id, b)?,
            208 => {
                let Object::Socket(ref mut stored) = self.files[slot].as_mut().unwrap().object
                else {
                    unreachable!()
                };
                stored.set_option::<U>(b, c, d, e)?;
            }
            209 => socket.get_option::<U>(b, c, d, e)?,
            _ => return Err(EOPNOTSUPP),
        }
        Ok(Some(Attempt::Done(0)))
    }

    fn local_socket<U: User>(
        &mut self,
        stream: unix::Stream,
        call: usize,
        [ptr, len, flags, addr, addr_len]: [usize; 5],
        status_flags: usize,
    ) -> Result<Option<Attempt>> {
        if !matches!(call, 63..=66 | 206 | 207) {
            match call {
                204 | 205 => {
                    let name = unix::AF_UNIX.to_ne_bytes();
                    Output::check::<U>(ptr, len, name.len())?.store::<U>(&name, name.len())?;
                }
                209 if ptr == SOL_SOCKET => {
                    let value: i32 = match len {
                        3 | 39 => 1,             // SO_TYPE and SO_DOMAIN
                        SO_ERROR | 30 | 38 => 0, // SO_ACCEPTCONN and SO_PROTOCOL
                        SO_SNDBUF | SO_RCVBUF => PIPE_BUF as i32,
                        _ => return Err(-92), // ENOPROTOOPT
                    };
                    let output = Output::check::<U>(flags, addr, size_of::<i32>())?;
                    let value = if len == SO_ERROR {
                        self.pipes.take_stream_error(stream.receive)
                    } else {
                        value
                    };
                    output.store::<U>(&value.to_ne_bytes(), output.size)?;
                }
                208 | 209 => return Err(-92),
                210 => stream.shutdown(&mut self.pipes, ptr as u32)?,
                _ => return Err(EOPNOTSUPP),
            }
            return Ok(Some(Attempt::Done(0)));
        }
        let send = matches!(call, 64 | 66 | 206);
        let flags = if matches!(call, 206 | 207) { flags } else { 0 };
        let allowed = MSG_DONTWAIT | if send { MSG_NOSIGNAL } else { MSG_PEEK };
        if flags & !allowed != 0 {
            return Err(EOPNOTSUPP);
        }
        if call == 206 && addr != 0 {
            return Err(-106); // EISCONN
        }
        let nonblock = status_flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0;
        let buffers =
            Buffers::from_user::<U>(ptr, len, matches!(call, 65 | 66), send, PIPE_BUF, false)?;
        let mut bytes = buffers.buffer()?;
        let result = if send {
            buffers.gather::<U>(&mut bytes)?;
            self.pipes.push(
                &mut self.ram.borrow_mut(),
                stream.send,
                &bytes,
                nonblock,
                true,
            )
        } else {
            let from = if call == 207 && addr != 0 {
                Some(Output::check::<U>(addr, addr_len, 0)?)
            } else {
                None
            };
            let peeked =
                self.pipes
                    .peek_stream(&self.ram.borrow(), stream.receive, &mut bytes, nonblock);
            peeked.and_then(|count| {
                buffers.scatter::<U>(&bytes[..count])?;
                if let Some(from) = from {
                    from.store::<U>(&[], 0)?;
                }
                if flags & MSG_PEEK == 0 {
                    self.pipes
                        .consume(&mut self.ram.borrow_mut(), stream.receive, count);
                }
                Ok(count)
            })
        };
        match result {
            Ok(count) => Ok(Some(Attempt::Done(count))),
            Err(IoError::WouldBlock) => Ok(Some(Attempt::WaitLocal(self.pipe_generation()))),
            Err(IoError::Errno(error)) => {
                #[cfg(target_arch = "riscv64")]
                if error == -32 && flags & MSG_NOSIGNAL == 0 {
                    crate::task::disk_suite::signals::broken_pipe();
                }
                Err(error)
            }
        }
    }
}

/// Datagram writes must remain atomic. Streams may transfer a prefix. Validate
/// the scatter/gather output before consuming bytes from either socket.
struct Buffers {
    // Keep the common scalar case inline. Larger vectors still have all
    // their ranges checked before the first byte moves.
    first: Option<(usize, usize)>,
    rest: Vec<(usize, usize)>,
    capacity: usize,
}

impl Buffers {
    fn from_user<U: User>(
        ptr: usize,
        len: usize,
        vectored: bool,
        send: bool,
        limit: usize,
        atomic: bool,
    ) -> Result<Self> {
        let count = if vectored { len } else { 1 };
        if count > 1024 {
            return Err(EINVAL);
        }
        let mut first = None;
        let mut rest = Vec::new();
        rest.try_reserve_exact(count.saturating_sub(1))
            .map_err(|_| -12isize)?;
        let mut capacity: usize = 0;
        for index in 0..count {
            let (addr, size) = if vectored {
                read_iovec::<U>(ptr.checked_add(index * 16).ok_or(EFAULT)?)?
            } else {
                (ptr, len)
            };
            if atomic && size > limit - capacity {
                return Err(EMSGSIZE);
            }
            let part = size.min(limit - capacity);
            if part != 0 && !U::check(addr, part, !send) {
                return Err(EFAULT);
            }
            if index == 0 {
                first = Some((addr, part));
            } else {
                rest.push((addr, part));
            }
            capacity += part;
        }
        Ok(Self {
            first,
            rest,
            capacity,
        })
    }

    fn buffer(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.capacity)
            .map_err(|_| -12isize)?;
        bytes.resize(self.capacity, 0);
        Ok(bytes)
    }

    fn gather<U: User>(&self, bytes: &mut [u8]) -> Result<()> {
        let mut cursor = 0;
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            if len != 0 {
                U::load(ptr, &mut bytes[cursor..cursor + len])?;
            }
            cursor += len;
        }
        Ok(())
    }

    fn scatter<U: User>(&self, mut bytes: &[u8]) -> Result<()> {
        for &(ptr, len) in self.first.iter().chain(&self.rest) {
            let (chunk, rest) = bytes.split_at(len.min(bytes.len()));
            if !chunk.is_empty() {
                U::store(ptr, chunk)?;
            }
            bytes = rest;
            if bytes.is_empty() {
                break;
            }
        }
        Ok(())
    }

    fn send<U: User>(&self, socket: SocketFile, to: Option<Endpoint>) -> Result<Attempt> {
        let mut bytes = self.buffer()?;
        self.gather::<U>(&mut bytes)?;
        match socket.kind {
            Kind::Stream => tcp::send(socket.id, &bytes).map(Attempt::Done),
            Kind::Datagram => {
                let dest = match to {
                    Some(ep) => ep,
                    None => udp::peer(socket.id).map_err(|e| if e == -107 { -89 } else { e })?,
                };
                udp::send(socket.id, dest, bytes).map(Attempt::Datagram)
            }
        }
    }

    fn receive<U: User>(
        &self,
        socket: SocketFile,
        flags: usize,
        from: Option<Output>,
    ) -> Result<usize> {
        let peek = flags & MSG_PEEK != 0;
        let (full, sender) = match socket.kind {
            Kind::Stream => {
                let mut bytes = self.buffer()?;
                let n = tcp::recv(socket.id, &mut bytes, peek)?;
                if flags & MSG_TRUNC == 0 {
                    self.scatter::<U>(&bytes[..n.min(bytes.len())])?;
                }
                (n, None)
            }
            Kind::Datagram => {
                // Copy only the requested prefix directly from the front packet.
                // A failed copy or MSG_PEEK must leave the packet on the queue.
                let (n, ep) = udp::recv(socket.id, peek, |bytes| self.scatter::<U>(bytes))?;
                (n, Some(ep))
            }
        };
        let copied = full.min(self.capacity);
        if let Some(out) = from {
            if let Some(peer) = sender {
                out.address::<U>(peer)?;
            } else {
                out.store::<U>(&[], 0)?;
            }
        }
        Ok(if flags & MSG_TRUNC != 0 { full } else { copied })
    }
}
