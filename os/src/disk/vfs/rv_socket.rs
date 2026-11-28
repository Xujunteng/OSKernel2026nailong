// SPDX-License-Identifier: GPL-3.0-only
//! RV64 Linux IPv4 datagram ABI. Descriptors use the normal VFS open-file table.
use super::{
    EBADF, EFAULT, EINVAL, EMFILE, FileState, O_CLOEXEC, O_NONBLOCK, Object, Result, User,
    read_iovec,
};
use crate::udp::{self, Endpoint, SocketId};
use alloc::vec::Vec;

const AF_INET: u16 = 2;
const SOCK_DGRAM: usize = 2;
const SOL_SOCKET: usize = 1;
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

#[derive(Clone, Copy)]
pub(in crate::disk) struct SocketFile {
    pub(in crate::disk) id: SocketId,
    receive_timeout_us: Option<u64>,
    send_timeout_us: Option<u64>,
}

pub(in crate::disk) enum Attempt {
    Done(usize),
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
    pub(in crate::disk) fn udp_call<U: User>(
        &mut self,
        call: usize,
        [fd, b, c, d, e, f]: [usize; 6],
        expected: Option<SocketId>,
    ) -> Result<Option<Attempt>> {
        if call == 198 {
            if fd != usize::from(AF_INET) {
                return Err(-97);
            } // EAFNOSUPPORT
            if b & !(0xf | O_NONBLOCK | O_CLOEXEC) != 0 {
                return Err(EINVAL);
            }
            if b & 0xf != SOCK_DGRAM || !matches!(c, 0 | 17) {
                return Err(-93);
            }
            let number = self.next_fd(0)?;
            if self.files.iter().all(Option::is_some) {
                return Err(EMFILE);
            }
            let socket = SocketFile {
                id: udp::open()?,
                receive_timeout_us: None,
                send_timeout_us: None,
            };
            self.install(
                number,
                Object::Udp(socket),
                2 | (b & (O_NONBLOCK | O_CLOEXEC)),
            );
            return Ok(Some(Attempt::Done(number)));
        }
        let (slot, file) = self.open_file(fd)?;
        let Object::Udp(socket) = file.object else {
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
            let send = matches!(call, 64 | 66 | 206);
            let flags = if matches!(call, 206 | 207) { d } else { 0 };
            let allowed = MSG_DONTWAIT
                | if send {
                    MSG_NOSIGNAL
                } else {
                    MSG_PEEK | MSG_TRUNC
                };
            if flags & !allowed != 0 {
                return Err(EOPNOTSUPP);
            }
            let msg = Buffers::from_user::<U>(b, c, matches!(call, 65 | 66), send)?;
            let transfer = if send {
                let to = if call == 206 && e != 0 {
                    address::<U>(e, f)?
                } else {
                    udp::peer(socket.id).map_err(|err| if err == -107 { -89 } else { err })?
                };
                msg.send::<U>(socket.id, to)
            } else {
                let from = if call == 207 && e != 0 {
                    Some(Output::check::<U>(e, f, 16)?)
                } else {
                    None
                };
                msg.receive::<U>(socket.id, flags, from)
            };
            return match transfer {
                Err(EAGAIN) if file.flags & O_NONBLOCK == 0 && flags & MSG_DONTWAIT == 0 => {
                    Ok(Some(Attempt::Wait {
                        socket: socket.id,
                        timeout_us: if send {
                            socket.send_timeout_us
                        } else {
                            socket.receive_timeout_us
                        },
                    }))
                }
                other => other.map(|count| Some(Attempt::Done(count))),
            };
        }
        match call {
            200 => udp::bind(socket.id, address::<U>(b, c)?)?,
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
                let endpoint = if call == 204 {
                    udp::local(socket.id)?
                } else {
                    udp::peer(socket.id)?
                };
                Output::check::<U>(b, c, 16)?.address::<U>(endpoint)?;
            }
            208 => {
                if b != SOL_SOCKET || !matches!(c, SO_RCVTIMEO | SO_SNDTIMEO) {
                    return Err(-92);
                }
                if (e as i32) < 16 {
                    return Err(EINVAL);
                }
                let mut raw = [0; 16];
                U::load(d, &mut raw)?;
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
                let Object::Udp(ref mut stored) = self.files[slot].as_mut().unwrap().object else {
                    unreachable!()
                };
                if c == SO_RCVTIMEO {
                    stored.receive_timeout_us = timeout;
                } else {
                    stored.send_timeout_us = timeout;
                }
            }
            209 => {
                if b != SOL_SOCKET {
                    return Err(-92);
                }
                let mut raw = [0; 16];
                let len = match c {
                    3 | 4 | 38 | 39 => {
                        // SO_TYPE, SO_ERROR, SO_PROTOCOL, SO_DOMAIN
                        let value: i32 = match c {
                            3 => 2,
                            4 => 0,
                            38 => 17,
                            _ => 2,
                        };
                        raw[..4].copy_from_slice(&value.to_ne_bytes());
                        4
                    }
                    SO_RCVTIMEO | SO_SNDTIMEO => {
                        let us = if c == SO_RCVTIMEO {
                            socket.receive_timeout_us
                        } else {
                            socket.send_timeout_us
                        }
                        .unwrap_or(0);
                        raw[..8].copy_from_slice(&((us / 1_000_000) as i64).to_ne_bytes());
                        raw[8..].copy_from_slice(&((us % 1_000_000) as i64).to_ne_bytes());
                        16
                    }
                    _ => return Err(-92),
                };
                let out = Output::check::<U>(d, e, len)?;
                out.store::<U>(&raw, out.size)?;
            }
            _ => return Err(EOPNOTSUPP),
        }
        Ok(Some(Attempt::Done(0)))
    }
}

/// A vectored write or read is still exactly one datagram. Keep packet data
/// off the kernel stack and validate all output before dequeuing a packet.
struct Buffers {
    ranges: Vec<(usize, usize)>,
    capacity: usize,
}

impl Buffers {
    fn from_user<U: User>(ptr: usize, len: usize, vectored: bool, send: bool) -> Result<Self> {
        let count = if vectored { len } else { 1 };
        if count > 1024 {
            return Err(EINVAL);
        }
        let mut ranges = Vec::new();
        ranges.try_reserve_exact(count).map_err(|_| -12isize)?;
        let mut capacity: usize = 0;
        for index in 0..count {
            let (addr, size) = if vectored {
                read_iovec::<U>(ptr.checked_add(index * 16).ok_or(EFAULT)?)?
            } else {
                (ptr, len)
            };
            if send && size > MAX_DATAGRAM - capacity {
                return Err(EMSGSIZE);
            }
            let part = size.min(MAX_DATAGRAM - capacity);
            if part != 0 && !U::check(addr, part, !send) {
                return Err(EFAULT);
            }
            ranges.push((addr, part));
            capacity += part;
        }
        Ok(Self { ranges, capacity })
    }

    fn buffer(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.capacity)
            .map_err(|_| -12isize)?;
        bytes.resize(self.capacity, 0);
        Ok(bytes)
    }

    fn send<U: User>(&self, id: SocketId, to: Endpoint) -> Result<usize> {
        let mut bytes = self.buffer()?;
        let mut cursor = 0;
        for &(ptr, len) in &self.ranges {
            if len != 0 {
                U::load(ptr, &mut bytes[cursor..cursor + len])?;
            }
            cursor += len;
        }
        udp::send(id, to, &bytes)
    }

    fn receive<U: User>(&self, id: SocketId, flags: usize, from: Option<Output>) -> Result<usize> {
        let mut bytes = self.buffer()?;
        let (full, sender) = udp::recv(id, &mut bytes, flags & MSG_PEEK != 0)?;
        let copied = full.min(bytes.len());
        let mut cursor = 0;
        for &(ptr, len) in &self.ranges {
            let count = len.min(copied - cursor);
            if count == 0 {
                if cursor == copied {
                    break;
                }
                continue;
            }
            U::store(ptr, &bytes[cursor..cursor + count])?;
            cursor += count;
        }
        if let Some(out) = from {
            out.address::<U>(sender)?;
        }
        Ok(if flags & MSG_TRUNC != 0 { full } else { copied })
    }
}
