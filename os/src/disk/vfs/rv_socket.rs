// SPDX-License-Identifier: GPL-3.0-only
//! Linux socket ABI. Descriptors use the normal VFS open-file table.
use super::socket_io::{Buffers, Message, Output};
use super::{
    EBADF, EFAULT, EINVAL, FileState, IoError, O_CLOEXEC, O_NONBLOCK, O_PATH, Object, PIPE_BUF,
    Result, User, unix,
};
use crate::ipv4::{Endpoint, SocketId, tcp, udp};

#[path = "socket_window.rs"]
mod socket_window;
use socket_window::Window;

const AF_INET: u16 = 2;
const SOCK_STREAM: usize = 1;
const SOCK_DGRAM: usize = 2;
const SOL_SOCKET: usize = 1;
const SO_REUSEADDR: usize = 2;
const SO_ERROR: usize = 4;
const SO_SNDBUF: usize = 7;
const SO_RCVBUF: usize = 8;
const SO_OOBINLINE: usize = 10;
const IPPROTO_IP: usize = 0;
const MCAST_JOIN_GROUP: usize = 42;
const MCAST_LEAVE_GROUP: usize = 45;
const IPPROTO_TCP: usize = 6;
const IPPROTO_UDP: usize = 17;
const IPPROTO_UDPLITE: usize = 136;
const TCP_NODELAY: usize = 1;
const TCP_MAXSEG: usize = 2;
const SO_RCVTIMEO: usize = 20;
const SO_SNDTIMEO: usize = 21;
const MSG_PEEK: usize = 0x02;
const MSG_TRUNC: usize = 0x20;
const MSG_DONTWAIT: usize = 0x40;
const MSG_NOSIGNAL: usize = 0x4000;
const MAX_DATAGRAM: usize = 65535 - 20 - 8;
const EAGAIN: isize = -11;
const ENOPROTOOPT: isize = -92;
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
    // Shared by dup and copied into accepted sockets. smoltcp keeps all
    // payload inline and does not expose a separate TCP urgent byte.
    oob_inline: bool,
    receive_timeout_us: Option<u64>,
    send_timeout_us: Option<u64>,
}

impl SocketFile {
    fn send_batch<U: User>(self, args: [usize; 3], status: usize) -> Result<Option<Attempt>> {
        use super::pipe::IoError;
        let mut datagrams = alloc::vec::Vec::new();
        if self.kind == Kind::Datagram {
            datagrams
                .try_reserve_exact(args[1].min(1024))
                .map_err(|_| -12isize)?;
        }
        // 批内每条消息都按非阻塞方式尝试，等待策略留给批处理结果决定。
        // 流式短写会结束本批，已送出的数据报则要随完成数量一起交给上层。
        let result = super::socket_io::send_batch::<U>(args, |ptr, flags| {
            let requested = Message::stream_send_len::<U>(ptr, self.kind == Kind::Stream)?;
            match self.transfer::<U>(211, [ptr, flags, 0, 0, 0], status | O_NONBLOCK)? {
                Some(Attempt::Done(n)) => Ok((n, n < requested)),
                Some(Attempt::Datagram(sent)) => {
                    let result = (sent.bytes, sent.pressure);
                    datagrams.push(sent);
                    Ok(result)
                }
                _ => Err(EAGAIN.into()),
            }
        });
        match result {
            Ok(n) if !datagrams.is_empty() => Ok(Some(Attempt::Batch(n, datagrams))),
            Ok(n) => Ok(Some(Attempt::Done(n))),
            Err(IoError::Errno(EAGAIN)) => self.can_wait(
                status & O_NONBLOCK != 0 || args[2] & MSG_DONTWAIT != 0,
                true,
                Err(EAGAIN),
            ),
            Err(IoError::Errno(e)) => Err(e),
            Err(IoError::WouldBlock) => Err(EAGAIN),
        }
    }

    fn scalar_datagram<U: User>(
        self,
        ptr: usize,
        len: usize,
        flags: usize,
        send: bool,
        nonblocking: bool,
    ) -> Result<Option<Attempt>> {
        // A contiguous payload with no ancillary outputs is atomic.
        // The checked copy is the validation: enqueue only after load
        // succeeds and consume the packet only after store succeeds.
        let size = len.min(MAX_DATAGRAM);
        let result = if send {
            if size != len {
                return Err(super::socket_io::EMSGSIZE);
            }
            match udp::send(self.id, None, size, |b| {
                if b.is_empty() {
                    Ok(())
                } else {
                    U::load(ptr, b)
                }
            }) {
                Ok(sent) => return Ok(Some(Attempt::Datagram(sent))),
                Err(e) => Err(e),
            }
        } else {
            let checked = || size == 0 || U::check(ptr, size, true);
            let packet = udp::recv(self.id, flags & MSG_PEEK != 0, |b| {
                // Check an unused suffix too, just like the vector path.
                if b.len() < size && !checked() {
                    return Err(EFAULT);
                }
                let n = b.len().min(size);
                if n != 0 {
                    U::store(ptr, &b[..n])?;
                }
                Ok(())
            });
            match packet {
                Ok((n, _)) if flags & MSG_TRUNC != 0 => Ok(n),
                Ok((n, _)) => Ok(n.min(size)),
                Err(e) if e != EFAULT && !checked() => Err(EFAULT),
                Err(e) => Err(e),
            }
        };
        self.can_wait(nonblocking, send, result)
    }

    fn transfer<U: User>(
        self,
        call: usize,
        args: [usize; 5],
        status_flags: usize,
    ) -> Result<Option<Attempt>> {
        let send = matches!(call, 64 | 66 | 206 | 211);
        let header = match call {
            211 | 212 => Some(Message::load::<U>(args[0], send)?),
            _ => None,
        };
        // Map msghdr onto the same vectored I/O and address handling as
        // readv/writev and recvfrom/sendto. The flags are a syscall argument.
        let [ptr, len, flags, addr, addr_len] = if let Some(h) = &header {
            if send && h.space != 0 {
                h.inet_control::<U>()?;
            }
            let name_len = if send { h.namelen } else { h.ptr + 8 };
            [h.iov, h.count, args[1], h.name, name_len]
        } else if matches!(call, 206 | 207) {
            args
        } else {
            [args[0], args[1], 0, 0, 0]
        };
        // The stack has no queued extended errors and no TCP urgent byte.
        // Neither query may consume ordinary data or enter the blocking path.
        if !send && flags & 0x2000 != 0 {
            return Err(EAGAIN);
        }
        if !send && flags & 1 != 0 && self.kind == Kind::Stream {
            return Err(EINVAL);
        }
        // 先拒绝不支持的接收标志，再访问队列。应用在 EOPNOTSUPP 后仍可用普通 recv 读取原数据。
        let allowed = MSG_DONTWAIT
            | if send {
                MSG_NOSIGNAL
            } else {
                MSG_PEEK | MSG_TRUNC
            };
        if flags & !allowed != 0 {
            return Err(EOPNOTSUPP);
        }
        if self.kind == Kind::Datagram && addr == 0 && matches!(call, 63 | 64 | 206 | 207) {
            return self.scalar_datagram::<U>(
                ptr,
                len,
                flags,
                send,
                status_flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0,
            );
        }
        // Vectors, header outputs, PEEK and TRUNC retain the normal
        // preflight. An ordinary scalar read has just one destination.
        if self.kind == Kind::Stream
            && matches!(call, 63 | 207)
            && addr == 0
            && flags & !MSG_DONTWAIT == 0
            && len != 0
            && let Some(done) = tcp::recv_queued(self.id, len, |off, bytes| {
                U::store(ptr.checked_add(off).ok_or(EFAULT)?, bytes)
            })
        {
            return done.map(|n| Some(Attempt::Done(n)));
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
            matches!(call, 65 | 66) || header.is_some(),
            send,
            limit,
            send && self.kind == Kind::Datagram,
        )?;
        let transfer = if send {
            let before = crate::ipv4::pressure_epoch();
            match msg.send::<U>(
                self,
                if addr != 0 && self.kind == Kind::Datagram {
                    Some(address::<U>(addr, addr_len)?)
                } else {
                    None
                },
            ) {
                Ok(Attempt::Done(mut n)) if self.kind == Kind::Stream => {
                    // Advance a contiguous pointer only. A vector or msghdr
                    // still has its regular short-transfer semantics.
                    if matches!(call, 64 | 206) && n == limit && n > 0 && len > n {
                        n = tcp::extend_send(self.id, len, n, |off, bytes| {
                            U::load(ptr.checked_add(off).ok_or(EFAULT)?, bytes)
                        });
                    }
                    return Ok(Some(if n != 0 && before != crate::ipv4::pressure_epoch() {
                        Attempt::Yield(n)
                    } else {
                        Attempt::Done(n)
                    }));
                }
                Ok(done) => return Ok(Some(done)),
                Err(error) => Err(error),
            }
        } else {
            let from = if addr != 0 {
                let size = if self.kind == Kind::Datagram { 16 } else { 0 };
                Some(Output::check::<U>(addr, addr_len, size)?)
            } else {
                None
            };
            msg.receive::<U>(self, flags, from, header.as_ref())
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
        if level == IPPROTO_TCP
            && self.kind == Kind::Stream
            && matches!(name, TCP_NODELAY | TCP_MAXSEG)
        {
            let out = Output::check::<U>(ptr, size, 4)?;
            let value = if name == TCP_NODELAY {
                i32::from(tcp::nodelay(self.id)?)
            } else {
                tcp::max_segment(self.id)? as i32
            };
            return out.store::<U>(&value.to_ne_bytes(), out.size);
        }
        // A foreign protocol level fails before looking at user memory.
        // A known level with an unknown option instead yields ENOPROTOOPT.
        let len = match (level, self.kind, name) {
            (
                SOL_SOCKET,
                _,
                SO_REUSEADDR | 3 | SO_ERROR | SO_SNDBUF | SO_RCVBUF | SO_OOBINLINE | 30 | 38 | 39,
            ) => 4,
            (SOL_SOCKET, _, SO_RCVTIMEO | SO_SNDTIMEO) => 16,
            (SOL_SOCKET | IPPROTO_IP, _, _)
            | (IPPROTO_TCP, Kind::Stream, _)
            | (IPPROTO_UDP | IPPROTO_UDPLITE, Kind::Datagram, _) => {
                // Only optlen is an input. An unknown option never writes optval.
                let mut raw = [0; 4];
                U::load(size, &mut raw)?;
                return Err(if i32::from_ne_bytes(raw) < 0 {
                    EINVAL
                } else {
                    ENOPROTOOPT
                });
            }
            _ => return Err(EOPNOTSUPP),
        };
        let out = Output::check::<U>(ptr, size, len)?;
        let mut raw = [0; 16];
        if len == 4 {
            let value: i32 = match name {
                SO_OOBINLINE => i32::from(self.oob_inline),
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
                SO_ERROR if self.kind == Kind::Stream => tcp::error(self.id)?,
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
        if (size as i32) < 0 {
            return Err(EINVAL);
        }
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
        if (level == SOL_SOCKET
            && matches!(name, SO_REUSEADDR | SO_SNDBUF | SO_RCVBUF | SO_OOBINLINE))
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
            if name == SO_OOBINLINE {
                self.oob_inline = enabled;
                return Ok(());
            }
            return match (level, self.kind) {
                (IPPROTO_TCP, _) => tcp::set_nodelay(self.id, enabled),
                (_, Kind::Stream) => tcp::set_reuse_address(self.id, enabled),
                (_, Kind::Datagram) => udp::set_reuse_address(self.id, enabled),
            };
        }
        if level != SOL_SOCKET || !matches!(name, SO_RCVTIMEO | SO_SNDTIMEO) {
            return Err(ENOPROTOOPT);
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

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn wait_key(self) -> (SocketId, bool) {
        (self.id, self.kind == Kind::Stream)
    }

    pub(super) fn events(self, tcp_polled: &mut bool) -> (u16, u16) {
        let (read, write, rdhup, hup, error) = match self.kind {
            Kind::Datagram => {
                let (read, write) = udp::events(self.id, *tcp_polled);
                (read, write, false, false, false)
            }
            Kind::Stream => tcp::events(self.id, tcp_polled),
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
                tcp_send: (self.kind == Kind::Stream).then_some(send),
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
    Batch(usize, alloc::vec::Vec<udp::Sent>),
    Done(usize),
    // A completed write filled both ends of a local TCP connection.
    // Offer the peer a turn after releasing all network and file borrows.
    Yield(usize),
    WaitLocal(u64),
    Wait {
        socket: SocketId,
        tcp_send: Option<bool>,
        timeout_us: Option<u64>,
    },
}

fn address<U: User>(ptr: usize, len: usize) -> Result<Endpoint> {
    if (len as i32) < 16 {
        return Err(EINVAL);
    }
    let mut bytes = [0; 16];
    U::load(ptr, &mut bytes)?;
    decode_address(bytes)
}

fn decode_address(bytes: [u8; 16]) -> Result<Endpoint> {
    if u16::from_ne_bytes([bytes[0], bytes[1]]) != AF_INET {
        return Err(-97);
    }
    Ok(Endpoint {
        addr: bytes[4..8].try_into().unwrap(),
        port: u16::from_be_bytes([bytes[2], bytes[3]]),
    })
}

fn encode_address(endpoint: Endpoint) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..2].copy_from_slice(&AF_INET.to_ne_bytes());
    bytes[2..4].copy_from_slice(&endpoint.port.to_be_bytes());
    bytes[4..8].copy_from_slice(&endpoint.addr);
    bytes
}

impl Output {
    fn address<U: User>(&self, endpoint: Endpoint) -> Result<()> {
        let bytes = encode_address(endpoint);
        self.store::<U>(&bytes, bytes.len())
    }
}

fn checked_endpoint(
    addr: usize,
    size: usize,
    view: impl Fn(usize, usize, bool) -> Option<Window>,
) -> Option<Endpoint> {
    if (size as i32) < 16 {
        return None;
    }
    let mut raw = [0; 16];
    view(addr, 16, false)?.load(0, &mut raw).ok()?;
    decode_address(raw).ok()
}

struct PeerOutput {
    name: Window,
    capacity: Window,
    n: usize,
}

impl PeerOutput {
    fn checked(
        addr: usize,
        size: usize,
        view: impl Fn(usize, usize, bool) -> Option<Window>,
    ) -> Option<Self> {
        let mut capacity = [0; 4];
        view(size, 4, false)?.load(0, &mut capacity).ok()?;
        let n = usize::try_from(i32::from_ne_bytes(capacity)).ok()?.min(16);
        // Be conservative even when the caller accepts a truncated address.
        Some(Self {
            name: view(addr, 16, true)?,
            capacity: view(size, 4, true)?,
            n,
        })
    }

    fn store(self, peer: Endpoint) -> Result<()> {
        // Preserve the payload, address, length order for aliased outputs.
        self.name.store(0, &encode_address(peer)[..self.n])?;
        self.capacity.store(0, &16u32.to_ne_bytes())
    }
}

impl FileState {
    /// Never fault, allocate user pages or switch tasks in a resident entry.
    /// # Safety
    /// lookup must check the requested access on each page fragment and
    /// keep those translations stable on this hart until this call returns.
    pub(crate) unsafe fn resident_socket_io(
        &self,
        op: usize,
        [fd, ptr, len, flags, addr, size]: [usize; 6],
        lookup: impl Fn(usize, usize, bool) -> Option<*mut u8>,
    ) -> Option<usize> {
        let allowed = MSG_DONTWAIT | if op == 206 { MSG_NOSIGNAL } else { 0 };
        if !matches!(op, 206 | 207)
            || !(1..=super::IO_BYTES).contains(&len)
            || flags & !allowed != 0
        {
            return None;
        }
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        let Object::Socket(socket) = file.object else {
            return None;
        };
        if file.flags & O_PATH != 0 {
            return None;
        }
        // SAFETY: the caller owns the active user mappings. All views
        // below are local to this one synchronous transfer.
        let view = |p, n, w| unsafe { Window::new(p, n, w, &lookup) };
        if socket.kind == Kind::Stream {
            if addr != 0 {
                return None;
            }
            // Empty queues and backpressure return to the normal dispatcher.
            // Validate the entire user range before the first byte, reusing
            // the same window across a wrap. No view outlives this call.
            let payload = core::cell::LazyCell::new(|| view(ptr, len, op == 207));
            return tcp::resident_stream(
                socket.id,
                op == 206,
                len,
                |off, dst| payload.as_ref().ok_or(EFAULT)?.load(off, dst),
                |off, src| payload.as_ref().ok_or(EFAULT)?.store(off, src),
            );
        }
        let payload = view(ptr, len, op == 207)?;
        if op == 206 {
            let to = if addr == 0 {
                None
            } else {
                Some(checked_endpoint(addr, size, view)?)
            };
            return udp::push_resident(socket.id, to, len, |dst| payload.load(0, dst));
        }
        let out = if addr == 0 {
            None
        } else {
            Some(PeerOutput::checked(addr, size, view)?)
        };
        udp::pop_resident(socket.id, |src, peer| {
            payload.store(0, &src[..len.min(src.len())])?;
            if let Some(output) = out {
                output.store(peer)?;
            }
            Ok(())
        })
        .map(|n| len.min(n))
    }

    // 等待后的调用需要重新核对 SocketId，因为同一个 fd 可能已经被关闭并
    // 重新分配。地址结构和载荷缓冲区也要按本次传输方向分别检查。
    /// A small scalar send or receive on the ordinary syscall path. Return
    /// None only before attempting any network operation. A retry after a
    /// wait must repeat both the socket identity check and all translations.
    ///
    /// # Safety
    /// Same lookup and single-hart mapping lifetime as resident_socket_io.
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) unsafe fn checked_socket_io(
        &self,
        op: usize,
        [fd, ptr, len, flags, addr, size]: [usize; 6],
        expected: Option<SocketId>,
        lookup: impl Fn(usize, usize, bool) -> Option<*mut u8>,
    ) -> Option<Result<Option<Attempt>>> {
        let allowed = MSG_DONTWAIT | if op == 206 { MSG_NOSIGNAL } else { 0 };
        if !matches!(op, 206 | 207)
            || !(1..=super::IO_BYTES).contains(&len)
            || flags & !allowed != 0
        {
            return None;
        }
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        let Object::Socket(socket) = file.object else {
            return None;
        };
        // Connected UDP already has its own scalar path. TCP address
        // outputs and ancillary data use the full syscall dispatcher.
        if matches!(
            (socket.kind, addr),
            (Kind::Datagram, 0) | (Kind::Stream, 1..)
        ) || file.flags & O_PATH != 0
            || expected.is_some_and(|id| id != socket.id)
        {
            return None;
        }
        // SAFETY: no page fault or context switch can occur before the
        // synchronous copies return. The wait queue receives no pointers.
        let view = |p, n, w| unsafe { Window::new(p, n, w, &lookup) };
        let payload = view(ptr, len, op == 207)?;
        let nonblocking = file.flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0;
        if socket.kind == Kind::Stream {
            let send = op == 206;
            // The full dispatcher handles extended transfers and their
            // prefix-on-fault rules. Never expand a configured window.
            if len > tcp::buffer_capacity(socket.id, send).ok()? {
                return None;
            }
            let result = if send {
                let before = crate::ipv4::pressure_epoch();
                match tcp::send(socket.id, len, |off, dst| payload.load(off, dst)) {
                    Ok(n) if n != 0 && before != crate::ipv4::pressure_epoch() => {
                        return Some(Ok(Some(Attempt::Yield(n))));
                    }
                    other => other,
                }
            } else {
                tcp::recv(socket.id, len, false, |off, src| payload.store(off, src))
            };
            #[cfg(target_arch = "riscv64")]
            if result == Err(-32) && flags & MSG_NOSIGNAL == 0 {
                crate::task::disk_suite::signals::broken_pipe();
            }
            return Some(socket.can_wait(nonblocking, send, result));
        }
        if op == 206 {
            let to = checked_endpoint(addr, size, view)?;
            return Some(
                match udp::send(socket.id, Some(to), len, |dst| payload.load(0, dst)) {
                    Ok(sent) => Ok(Some(Attempt::Datagram(sent))),
                    Err(e) => socket.can_wait(nonblocking, true, Err(e)),
                },
            );
        }
        let output = PeerOutput::checked(addr, size, view)?;
        let packet = udp::recv(socket.id, false, |src| {
            payload.store(0, &src[..len.min(src.len())])
        });
        let result = packet.and_then(|(n, peer)| {
            output.store(peer)?;
            Ok(n.min(len))
        });
        Some(socket.can_wait(nonblocking, false, result))
    }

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
            oob_inline: false,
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

    #[cfg(target_arch = "loongarch64")]
    pub(crate) fn reply_reader(&self, fd: usize, written: usize) -> Option<SocketId> {
        let file = self.files[self.fd(fd).ok()?.slot()].as_ref()?;
        let Object::Socket(socket) = file.object else {
            return None;
        };
        tcp::reply_reader(socket.id, written)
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
            if matches!(call, 204 | 205 | 211 | 212 | 269)
                || matches!(call, 208 | 209) && b == SOL_SOCKET && matches!(c, 16 | 17)
            {
                return Ok(None);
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
        if call == 269 {
            return socket.send_batch::<U>([b, c, d], file.flags);
        }
        if matches!(call, 63..=66 | 206 | 207 | 211 | 212) {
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
                    tcp::connect(socket.id, address::<U>(b, c)?, file.flags & O_NONBLOCK != 0)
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
            self.write_stream(stream, &bytes, nonblock, Default::default())
        } else {
            bytes.truncate(self.stream_limit(stream, bytes.len()));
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
                    self.consume_stream(stream, count);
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

impl Buffers {
    fn send<U: User>(&self, socket: SocketFile, to: Option<Endpoint>) -> Result<Attempt> {
        match socket.kind {
            Kind::Stream => tcp::send(socket.id, self.capacity, |offset, b| {
                self.gather_at::<U>(offset, b)
            })
            .map(Attempt::Done),
            Kind::Datagram => udp::send(socket.id, to, self.capacity, |b| self.gather::<U>(b))
                .map(Attempt::Datagram),
        }
    }

    fn receive<U: User>(
        &self,
        socket: SocketFile,
        flags: usize,
        from: Option<Output>,
        header: Option<&Message>,
    ) -> Result<usize> {
        let peek = flags & MSG_PEEK != 0;
        let (full, sender) = match socket.kind {
            Kind::Stream => {
                let n = tcp::recv(socket.id, self.capacity, peek, |offset, bytes| {
                    if flags & MSG_TRUNC == 0 {
                        self.scatter_at::<U>(offset, bytes)?;
                    }
                    Ok(())
                })?;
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
        if let Some(h) = header {
            if h.name == 0 {
                U::store(h.ptr + 8, &0u32.to_ne_bytes())?;
            }
            // Output MSG_TRUNC reports a short datagram independently of
            // the caller's request to return the original datagram length.
            h.finish::<U>(0, if copied < full { MSG_TRUNC } else { 0 })?;
        }
        Ok(if flags & MSG_TRUNC != 0 { full } else { copied })
    }
}

// A partially filled recvmmsg belongs to the waiting task, never to the
// shared socket or descriptor table. A retry must not replay a delivery.
#[derive(Default, Clone, Copy)]
pub(crate) struct ReceiveBatch {
    pub(crate) done: usize,
    pub(crate) end: Option<u64>,
}

impl FileState {
    pub(crate) fn receive_many<U: User>(
        &mut self,
        args: [usize; 6],
        expected: Option<SocketId>,
        pending: &mut ReceiveBatch,
        hz: u64,
        now: impl Fn() -> u64,
    ) -> Result<Option<Attempt>> {
        let [fd, base, count, flags, ts, _] = args;
        let (_, file) = self.open_file(fd)?;
        if !matches!(
            file.object,
            Object::Socket(_) | Object::UnixSocket(_) | Object::UnixStream(_)
        ) {
            return Err(-88);
        }
        if pending.end.is_none()
            && let Some(d) = Self::poll_timeout::<U>(ts)?
        {
            let ticks = (d.as_nanos() * u128::from(hz)).div_ceil(1_000_000_000);
            pending.end = Some(now().saturating_add(ticks.min(u128::from(u64::MAX)) as u64));
        }
        let limit = (count as u32 as usize).min(1024);
        while pending.done < limit {
            if pending.done != 0 && pending.end.is_some_and(|end| now() >= end) {
                break;
            }
            let flags = if pending.done != 0 && flags & 0x10000 != 0 {
                flags | MSG_DONTWAIT
            } else {
                flags
            } & !0x10000;
            let mut step = || -> Result<Attempt> {
                if base == 0 {
                    return Err(EFAULT);
                }
                let ptr = base.checked_add(pending.done * 64).ok_or(EFAULT)?;
                if ptr.checked_add(60).is_none() || !U::check(ptr + 56, 4, true) {
                    return Err(EFAULT);
                }
                let result =
                    match self.socket_call::<U>(212, [fd, ptr, flags, 0, 0, 0], expected)? {
                        Some(a) => a,
                        None => match self.receive_local_message::<U>(fd, ptr, flags) {
                            Ok(n) => Attempt::Done(n),
                            Err(IoError::Errno(e)) => return Err(e),
                            Err(IoError::WouldBlock) => Attempt::WaitLocal(self.pipe_generation()),
                        },
                    };
                if let Attempt::Done(n) = result {
                    U::store(ptr + 56, &(n as u32).to_ne_bytes())?;
                }
                Ok(result)
            };
            match step() {
                Ok(Attempt::Done(_)) => pending.done += 1,
                Ok(wait) if pending.end.is_none_or(|end| now() < end) => return Ok(Some(wait)),
                Err(e) if pending.done == 0 => return Err(e),
                Ok(_) if pending.done == 0 => return Err(EAGAIN),
                _ => break,
            }
        }
        if let Some(end) = pending.end {
            let ns = u128::from(end.saturating_sub(now())) * 1_000_000_000 / u128::from(hz);
            let mut timeout = [0u8; 16];
            timeout[..8].copy_from_slice(&((ns / 1_000_000_000) as u64).to_ne_bytes());
            timeout[8..].copy_from_slice(&((ns % 1_000_000_000) as u64).to_ne_bytes());
            U::store(ts, &timeout)?;
        }
        Ok(Some(Attempt::Done(pending.done)))
    }
}
