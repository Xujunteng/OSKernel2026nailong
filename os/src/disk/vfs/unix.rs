// SPDX-License-Identifier: GPL-3.0-only
//! Local socket addresses, open descriptions and connection lifecycle.
use super::{
    AT_FDCWD, EFAULT, EINVAL, ENFILE, ENOENT, Ext4, FileState, MAX_OPEN_FILES, Metadata, O_CLOEXEC,
    O_NONBLOCK, Object, Pipes, ReadAt, Result, User, runtime,
};

pub(super) const AF_UNIX: u16 = 1;

pub(super) const FIRST_INODE: u32 = runtime::FIRST_INODE - MAX_OPEN_FILES as u32;

pub(super) fn metadata(slot: usize) -> Metadata {
    // dup and fork share the open-file slot for the lifetime of the endpoint.
    Metadata {
        inode: FIRST_INODE + slot as u32,
        mode: 0o140777, // S_IFSOCK and the permissions of an unnamed Linux socket.
        size: 0,
        uid: 0,
        gid: 0,
        rdev: 0,
        links: 1,
        blocks: 0,
        atime: (0, 0),
        mtime: (0, 0),
        ctime: (0, 0),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Stream {
    pub(super) receive: usize,
    pub(super) send: usize,
    pub(super) local: BoundUnix,
}

impl Stream {
    pub(super) fn close(self, ram: &mut super::ram::Ram, pipes: &mut Pipes) {
        pipes.close_stream(ram, self.receive, self.send);
    }

    pub(super) fn events(self, pipes: &Pipes) -> (u16, u16) {
        pipes.stream_events(self.receive, self.send)
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(super) fn shutdown(self, pipes: &mut Pipes, how: u32) -> Result<()> {
        if how > 2 {
            return Err(EINVAL);
        }
        if how != 1 {
            pipes.shutdown(self.receive, true);
        }
        if how != 0 {
            pipes.shutdown(self.send, false);
        }
        Ok(())
    }
}

use super::{
    Access, EAGAIN, EBADF, IoError, IoResult, O_PATH,
    socket_io::{Buffers, Output},
};
use alloc::{collections::VecDeque, vec::Vec};

#[path = "unix_msg.rs"]
mod message;
use super::socket_io::Message;
use message::{Control, Mark};

const STREAM: u8 = 1;
const DGRAM: u8 = 2;
const SEQPACKET: u8 = 5;
const EADDRINUSE: isize = -98;
const ECONNREFUSED: isize = -111;
const ENOTCONN: isize = -107;
const EOPNOTSUPP: isize = -95;
const ENOBUFS: isize = -105;
const MSG_PEEK: usize = 2;
const MSG_TRUNC: usize = 32;
const MSG_DONTWAIT: usize = 64;
const MSG_NOSIGNAL: usize = 0x4000;
const MAX_RECORD: usize = 64 * 1024;
const PACKET_LIMIT: usize = 128;
const TOTAL_RECORD_BYTES: usize = 4 << 20;
const RECORD_OVERHEAD: usize = 192;

// Keys, rather than fd numbers or open slots, survive dup/fork and cannot be
// redirected to a different peer when either side closes and reuses an fd.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BoundUnix(u64);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Address {
    raw: [u8; 110],
    len: u8,
}

impl Address {
    fn unnamed() -> Self {
        let mut raw = [0; 110];
        raw[..2].copy_from_slice(&AF_UNIX.to_ne_bytes());
        Self { raw, len: 2 }
    }
    fn read<U: User>(ptr: usize, len: usize) -> Result<Self> {
        if !(2..=110).contains(&len) {
            return Err(EINVAL);
        }
        if ptr == 0 {
            return Err(EFAULT);
        }
        let mut a = Self::unnamed();
        U::load(ptr, &mut a.raw[..len])?;
        if a.raw[..2] != AF_UNIX.to_ne_bytes() {
            return Err(EINVAL);
        }
        // Every byte, including embedded NULs, belongs to an abstract name.
        let n = if a.raw[2] != 0 {
            let end = a.raw[2..]
                .iter()
                .position(|&x| x == 0)
                .map_or(110, |p| p + 3);
            a.raw[end..].fill(0);
            end
        } else {
            len
        };
        a.len = n as u8;
        Ok(a)
    }
    fn path(&self) -> Result<&str> {
        let body = &self.raw[2..self.len as usize];
        core::str::from_utf8(body.strip_suffix(&[0]).unwrap_or(body)).map_err(|_| EINVAL)
    }
    fn store<U: User>(&self, addr: usize, size: usize, source: bool) -> Result<()> {
        if size == 0 {
            return Err(EFAULT);
        }
        let len = if source && self.len == 2 {
            0
        } else {
            self.len as usize
        };
        Output::check::<U>(addr, size, len)?.store::<U>(&self.raw, len)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Abstract(usize),
    Node(u32, u32),
}

struct Record {
    control: Control,
    from: Address,
    bytes: Vec<u8>,
}
impl Record {
    fn charge(&self) -> usize {
        RECORD_OVERHEAD + self.bytes.capacity() + self.control.cost()
    }
}
struct Endpoint {
    id: BoundUnix,
    kind: u8,
    address: Address,
    binding: Option<Binding>,
    peer: Option<BoundUnix>,
    remote: Address,
    credentials: [i32; 3],
    listener: Option<usize>,
    pending: VecDeque<BoundUnix>,
    // A pending stream has no fd yet, but owns its side of the two channels.
    pending_stream: Option<Stream>,
    records: VecDeque<Record>,
    marks: VecDeque<Mark>,
    passcred: bool,
    bytes: usize,
    epoch: u64,
    space_epoch: u64,
    shut_read: bool,
    shut_write: bool,
}
impl Endpoint {
    fn room(&self) -> bool {
        self.records.len() < PACKET_LIMIT && self.bytes < MAX_RECORD
    }
}
pub(super) struct Sockets {
    all: Vec<Endpoint>,
    last: u64,
    charged: usize,
    pub(super) sending_rights: bool,
}
impl Sockets {
    pub(super) const fn new() -> Self {
        Self {
            all: Vec::new(),
            last: 0,
            charged: 0,
            sending_rights: false,
        }
    }
    fn reserve(&mut self, n: usize) -> Result<()> {
        if self.all.len() + n > MAX_OPEN_FILES || self.last.checked_add(n as u64).is_none() {
            return Err(ENFILE);
        }
        self.all.try_reserve(n).map_err(|_| ENOBUFS)
    }
    fn create(&mut self, kind: u8) -> BoundUnix {
        self.last += 1;
        let id = BoundUnix(self.last);
        self.all.push(Endpoint {
            id,
            kind,
            address: Address::unnamed(),
            binding: None,
            peer: None,
            remote: Address::unnamed(),
            credentials: [0, -1, -1],
            listener: None,
            pending: VecDeque::new(),
            pending_stream: None,
            records: VecDeque::new(),
            marks: VecDeque::new(),
            passcred: false,
            bytes: 0,
            epoch: 0,
            space_epoch: 0,
            shut_read: false,
            shut_write: false,
        });
        id
    }
    fn get(&self, id: BoundUnix) -> Result<&Endpoint> {
        self.all.iter().find(|s| s.id == id).ok_or(ECONNREFUSED)
    }
    fn get_mut(&mut self, id: BoundUnix) -> Result<&mut Endpoint> {
        self.all.iter_mut().find(|s| s.id == id).ok_or(ECONNREFUSED)
    }
    // 移除端点时末项可能移入被删位置。队列位置不是稳定标识，
    // 等待者恢复时应按绑定身份重新查找，不能保留上轮搜索的数组下标。
    fn remove(&mut self, id: BoundUnix) -> Option<Endpoint> {
        let pos = self.all.iter().position(|s| s.id == id)?;
        let s = self.all.swap_remove(pos);
        for msg in &s.records {
            self.charged -= msg.charge();
        }
        self.charged -= s.marks.capacity() * size_of::<Mark>();
        for mark in &s.marks {
            self.charged -= mark.control.cost();
        }
        Some(s)
    }
    pub(super) fn events(&self, id: BoundUnix) -> (u16, u16) {
        let Ok(s) = self.get(id) else {
            return (0, super::POLLHUP);
        };
        let read = super::POLLIN | super::POLLRDNORM;
        let write = super::POLLOUT | super::POLLWRNORM;
        if s.listener.is_some() {
            return (if s.pending.is_empty() { 0 } else { read }, 0);
        }
        let peer = s.peer.and_then(|id| self.get(id).ok());
        let end = s.shut_read || (s.kind != DGRAM && peer.is_none_or(|p| p.shut_write));
        let read_end = if end { super::POLLRDHUP } else { 0 };
        let readable = if !s.records.is_empty() || end {
            read
        } else {
            0
        };
        let writable = if s.shut_write || peer.is_none_or(|p| p.shut_read || p.room()) {
            write
        } else {
            0
        };
        let hup = if s.kind != DGRAM && (peer.is_none() || (end && s.shut_write)) {
            super::POLLHUP
        } else {
            0
        };
        (readable | writable | read_end, hup)
    }
    pub(super) fn epochs(&self, id: BoundUnix) -> (u64, u64) {
        let Ok(s) = self.get(id) else { return (0, 0) };
        // A connected sender watches its peer's receive queue for space.
        let write = s
            .peer
            .map_or(0, |peer| self.get(peer).map_or(u64::MAX, |p| p.space_epoch));
        (s.epoch, write)
    }
    pub(super) fn head(&self, id: BoundUnix) -> Option<usize> {
        self.get(id)
            .ok()
            .map(|s| s.records.front().map_or(0, |r| r.bytes.len()))
    }
}

impl FileState {
    fn local_change(&mut self) {
        self.pipes.generation = self.pipes.generation.wrapping_add(1);
        self.pipes.poll_generation = self.pipes.poll_generation.wrapping_add(1);
    }
    pub(super) fn close_local(&mut self, id: BoundUnix) {
        if let Some(s) = self.unix.remove(id) {
            for pending in s.pending {
                self.close_local(pending);
            }
            if let Some(stream) = s.pending_stream {
                stream.close(&mut self.ram.borrow_mut(), &mut self.pipes);
            }
            for msg in s.records {
                msg.control.release(self);
            }
            for mark in s.marks {
                mark.control.release(self);
            }
            self.local_change();
        }
    }
    fn local_cred(&self) -> [i32; 3] {
        [
            self.processes[self.active].pid as i32,
            self.credentials.uid.effective as i32,
            self.credentials.gid.effective as i32,
        ]
    }
    fn node_binding(&self, inode: u32) -> Binding {
        let generation = self.ram.borrow().node_generation(inode).unwrap_or(0);
        Binding::Node(inode, generation)
    }
    fn local_address<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        addr: Address,
        kind: u8,
    ) -> Result<BoundUnix> {
        if addr.len == 2 {
            return Err(EINVAL);
        }
        let key = if addr.raw[2] == 0 {
            Binding::Abstract(self.processes[self.active].net)
        } else {
            let node = self.resolve(fs, self.paths[self.fs_index].cwd, addr.path()?, true)?;
            self.require(node.meta, Access::Filesystem, 2)?;
            if node.mode & 0o170000 != 0o140000 {
                return Err(ECONNREFUSED);
            }
            self.node_binding(node.inode)
        };
        let target = self
            .unix
            .all
            .iter()
            .find(|s| {
                s.binding == Some(key) && (addr.raw[2] != 0 || s.address == addr && s.kind == kind)
            })
            .ok_or(ECONNREFUSED)?;
        if target.kind != kind {
            return Err(-91);
        }
        Ok(target.id)
    }
    fn bind_local<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: BoundUnix,
        mut address: Address,
    ) -> Result<usize> {
        let s = self.unix.get(id)?;
        if s.binding.is_some() {
            return Err(EINVAL);
        }
        let key = if address.raw[2] == 0 {
            let key = Binding::Abstract(self.processes[self.active].net);
            let occupied = |addr: Address| {
                self.unix
                    .all
                    .iter()
                    .any(|ep| ep.kind == s.kind && ep.binding == Some(key) && ep.address == addr)
            };
            if address.len == 2 {
                // Linux autobind uses five hexadecimal characters after the NUL.
                address.len = 8;
                let mut n = id.0;
                for _ in 0..=self.unix.all.len() {
                    for j in 0..5 {
                        address.raw[7 - j] = b"0123456789abcdef"[((n >> (4 * j)) & 15) as usize];
                    }
                    if !occupied(address) {
                        break;
                    }
                    n = n.wrapping_add(1);
                }
            }
            if occupied(address) {
                return Err(EADDRINUSE);
            }
            key
        } else {
            let path = address.path()?;
            let (parent, name) = self.parent_and_name(fs, AT_FDCWD as usize, path, false, true)?;
            let parent = parent.inode;
            if super::fat::contains(parent) {
                return Err(-1); // EPERM: VFAT does not support socket nodes.
            }
            match self.lookup(fs, parent, name) {
                Ok(_) => return Err(EADDRINUSE),
                Err(ENOENT) => (),
                Err(error) => return Err(error),
            }
            let (mode, gid) = self.creation(self.metadata(fs, parent)?, 0o140777);
            let inode = if super::ext2::contains(parent) {
                self.ext2_mount.borrow_mut().mknod(
                    &mut self.ext2_media()?,
                    parent,
                    name,
                    mode,
                    0,
                    self.credentials.uid.fs,
                    gid,
                    U::realtime().map_or(0, |t| t.0),
                )?
            } else if super::overlay::contains(parent) {
                let inode = self.overlay_mknod(fs, parent, name, mode, 0, U::realtime())?;
                self.assign_owner(inode, gid);
                inode
            } else {
                let inode =
                    self.ram
                        .borrow_mut()
                        .add_device(parent, name, mode, 0, U::realtime())?;
                self.assign_owner(inode, gid);
                inode
            };
            self.notify_node_event(
                inode,
                parent,
                Some(name),
                super::inotify::IN_CREATE,
                0,
                false,
                false,
            );
            self.node_binding(inode)
        };
        let s = self.unix.get_mut(id)?;
        s.address = address;
        s.binding = Some(key);
        Ok(0)
    }
    fn stream_pair(&mut self, keys: [BoundUnix; 2]) -> Result<[Stream; 2]> {
        let [rx, tx] = {
            let mut slots = self.pipes.free_slots();
            [slots.next().ok_or(ENFILE)?, slots.next().ok_or(ENFILE)?]
        };
        self.pipes
            .activate(rx, false, super::pipe::DEFAULT_CAPACITY);
        self.pipes
            .activate(tx, false, super::pipe::DEFAULT_CAPACITY);
        Ok([
            Stream {
                receive: rx,
                send: tx,
                local: keys[0],
            },
            Stream {
                receive: tx,
                send: rx,
                local: keys[1],
            },
        ])
    }
    pub(super) fn new_unix_socket<U: User>(
        &mut self,
        family: u32,
        flags: usize,
        protocol: u32,
    ) -> Result<usize> {
        if family != u32::from(AF_UNIX) {
            return Err(-97);
        }
        let kind = validate(family, flags, protocol)?;
        let fd = self.next_open_fd::<U>()?;
        self.unix.reserve(1)?;
        let key = self.unix.create(kind);
        self.install(
            fd,
            Object::UnixSocket(key),
            2 | (flags & (O_CLOEXEC | O_NONBLOCK)),
        );
        Ok(fd)
    }
    pub(super) fn socket_pair<U: User>(
        &mut self,
        family: u32,
        flags: usize,
        protocol: u32,
        ptr: usize,
    ) -> Result<usize> {
        let kind = validate(family, flags, protocol)?;
        let fds = self.next_fd_pair::<U>()?;
        if ptr == 0 {
            return Err(EFAULT);
        }
        let flags = 2 | (flags & (O_NONBLOCK | O_CLOEXEC));
        // Reserve the resources before exposing either file descriptor.
        if kind == STREAM && self.pipes.free_slots().take(2).count() != 2 {
            return Err(ENFILE);
        }
        self.unix.reserve(2)?;
        Self::store_fd_pair::<U>(ptr, fds)?;
        let a = self.unix.create(kind);
        let b = self.unix.create(kind);
        let cred = self.local_cred();
        for (id, other) in [(a, b), (b, a)] {
            let ep = self.unix.get_mut(id)?;
            ep.peer = Some(other);
            ep.credentials = cred;
        }
        let pair = if kind == STREAM {
            self.stream_pair([a, b])?.map(Object::UnixStream)
        } else {
            [Object::UnixSocket(a), Object::UnixSocket(b)]
        };
        for (fd, endpoint) in fds.into_iter().zip(pair) {
            self.install(fd, endpoint, flags);
        }
        Ok(0)
    }
    fn local_connect(
        &mut self,
        slot: usize,
        client: BoundUnix,
        server: BoundUnix,
        nonblock: bool,
    ) -> IoResult {
        let local = self.unix.get(client)?;
        let kind = local.kind;
        let from = local.address;
        if kind != DGRAM && (local.peer.is_some() || local.listener.is_some()) {
            return Err((-106).into());
        }
        let other = self.unix.get(server)?;
        let addr = other.address;
        if kind == DGRAM {
            if other.peer.is_some_and(|peer| peer != client) {
                return Err((-1).into());
            }
            let s = self.unix.get_mut(client)?;
            s.peer = Some(server);
            s.remote = addr;
            self.local_change();
            return Ok(0);
        }
        let backlog = other.listener.ok_or(ECONNREFUSED)?;
        if other.pending.len() >= backlog {
            return blocked(nonblock);
        }
        let server_cred = other.credentials;
        let passcred = other.passcred;
        let client_cred = self.local_cred();
        self.unix.reserve(1)?;
        self.unix
            .get_mut(server)?
            .pending
            .try_reserve(1)
            .map_err(|_| ENOBUFS)?;
        if kind == STREAM && self.pipes.free_slots().take(2).count() != 2 {
            return Err(ENFILE.into());
        }
        let accepted = self.unix.create(kind);
        let mut pending = None;
        if kind == STREAM {
            let [a, b] = self.stream_pair([client, accepted])?;
            self.files[slot]
                .as_mut()
                .expect("connected open file")
                .object = Object::UnixStream(a);
            pending = Some(b);
        }
        let s = self.unix.get_mut(accepted)?;
        s.address = addr;
        s.remote = from;
        s.peer = Some(client);
        s.credentials = client_cred;
        s.passcred = passcred;
        s.pending_stream = pending;
        let s = self.unix.get_mut(client)?;
        s.remote = addr;
        s.peer = Some(accepted);
        s.credentials = server_cred;
        let listener = self.unix.get_mut(server)?;
        listener.pending.push_back(accepted);
        listener.epoch = listener.epoch.wrapping_add(1);
        self.local_change();
        Ok(0)
    }

    fn local_accept<U: User>(
        &mut self,
        id: BoundUnix,
        addr: usize,
        size: usize,
        flags: usize,
        nonblock: bool,
    ) -> IoResult {
        if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL.into());
        }
        let s = self.unix.get(id)?;
        if s.kind == DGRAM {
            return Err(EOPNOTSUPP.into());
        }
        if s.listener.is_none() {
            return Err(EINVAL.into());
        }
        let Some(&child) = s.pending.front() else {
            return blocked(nonblock);
        };
        let fd = self.next_open_fd::<U>()?;
        if addr != 0 {
            self.unix.get(child)?.remote.store::<U>(addr, size, false)?;
        }
        self.unix.get_mut(id)?.pending.pop_front();
        let object = match self.unix.get_mut(child)?.pending_stream.take() {
            Some(stream) => Object::UnixStream(stream),
            None => Object::UnixSocket(child),
        };
        self.install(fd, object, 2 | flags);
        self.local_change();
        Ok(fd)
    }

    pub(super) fn is_local_call(&self, call: usize, fd: usize) -> bool {
        if self.unix.all.is_empty() {
            return false;
        }
        self.open_file(fd).is_ok_and(|(_, file)| match file.object {
            Object::UnixSocket(_) => true,
            Object::UnixStream(_) => matches!(call, 204 | 205 | 208 | 209 | 211 | 212 | 269),
            _ => false,
        })
    }

    fn local_opt<U: User>(
        &self,
        id: BoundUnix,
        option: usize,
        value: usize,
        len: usize,
    ) -> Result<usize> {
        let s = self.unix.get(id)?;
        let n: i32 = match option {
            3 => s.kind as i32,
            4 | 38 => 0,
            7 | 8 => MAX_RECORD as i32,
            16 => i32::from(s.passcred),
            17 => {
                let mut result = [0; 12];
                for (dst, n) in result.as_chunks_mut::<4>().0.iter_mut().zip(s.credentials) {
                    dst.copy_from_slice(&n.to_ne_bytes());
                }
                let out = Output::check::<U>(value, len, result.len())?;
                out.store::<U>(&result, out.size)?;
                return Ok(0);
            }
            30 => i32::from(s.listener.is_some()),
            39 => i32::from(AF_UNIX),
            _ => return Err(-92),
        };
        let out = Output::check::<U>(value, len, 4)?;
        out.store::<U>(&n.to_ne_bytes(), out.size)?;
        Ok(0)
    }

    pub(super) fn local_call<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        call: usize,
        [fd, b, c, d, e, f]: [usize; 6],
    ) -> IoResult {
        let (slot, open) = self.open_file(fd)?;
        if open.flags & O_PATH != 0 {
            return Err(EBADF.into());
        }
        let id = match open.object {
            Object::UnixSocket(s) => s,
            Object::UnixStream(s) => s.local,
            _ => return Err((-88).into()),
        };
        let nonblock = open.flags & O_NONBLOCK != 0;
        let s = self.unix.get(id)?;
        let kind = s.kind;
        match call {
            200 => self
                .bind_local::<U, R>(fs, id, Address::read::<U>(b, c)?)
                .map_err(Into::into),
            201 => {
                if kind == DGRAM {
                    return Err(EOPNOTSUPP.into());
                }
                if s.binding.is_none() || s.peer.is_some() {
                    return Err(EINVAL.into());
                }
                let cred = self.local_cred();
                let ep = self.unix.get_mut(id)?;
                ep.listener = Some(b.clamp(1, MAX_OPEN_FILES));
                ep.credentials = cred;
                self.local_change();
                Ok(0)
            }
            202 | 242 => {
                self.local_accept::<U>(id, b, c, if call == 242 { d } else { 0 }, nonblock)
            }
            203 => {
                if kind == DGRAM && c >= 2 {
                    let mut family = [0; 2];
                    U::load(b, &mut family)?;
                    if family == [0, 0] {
                        self.unix.get_mut(id)?.peer = None;
                        self.local_change();
                        return Ok(0);
                    }
                }
                let peer = self.local_address(fs, Address::read::<U>(b, c)?, kind)?;
                self.local_connect(slot, id, peer, nonblock)
            }
            204 | 205 => {
                if call == 205 && s.peer.is_none() {
                    return Err(ENOTCONN.into());
                }
                let name = if call == 204 { s.address } else { s.remote };
                name.store::<U>(b, c, false)?;
                Ok(0)
            }
            269 => super::socket_io::send_batch::<U>([b, c, d], |ptr, flags| {
                let requested = Message::stream_send_len::<U>(ptr, kind == STREAM)?;
                let n = self.send_local_message::<U, R>(fs, slot, id, ptr, flags)?;
                Ok((n, n < requested))
            }),
            211 => self.send_local_message::<U, R>(fs, slot, id, b, c),
            212 => self.receive_local_message::<U>(fd, b, c),
            208 if b == 1 && c == 16 => {
                if (e as i32) < 4 {
                    return Err(EINVAL.into());
                }
                let mut buf = [0; 4];
                U::load(d, &mut buf)?;
                self.unix.get_mut(id)?.passcred = i32::from_ne_bytes(buf) != 0;
                Ok(0)
            }
            209 if b == 1 => self.local_opt::<U>(id, c, d, e).map_err(Into::into),
            208 | 209 => Err((-92).into()),
            210 => {
                if b > 2 {
                    return Err(EINVAL.into());
                }
                if kind != DGRAM && s.peer.is_none() {
                    return Err(ENOTCONN.into());
                }
                let peer = s.peer;
                let s = self.unix.get_mut(id)?;
                s.shut_read |= b != 1;
                s.shut_write |= b != 0;
                if kind == SEQPACKET
                    && let Some(other) = peer.and_then(|k| self.unix.get_mut(k).ok())
                {
                    other.shut_read |= b != 0;
                    other.shut_write |= b != 1;
                }
                self.local_change();
                Ok(0)
            }
            63..=66 | 206 | 207 => {
                if kind == STREAM || s.listener.is_some() {
                    return Err(ENOTCONN.into());
                }
                let flags = if matches!(call, 206 | 207) { d } else { 0 };
                let write = matches!(call, 64 | 66 | 206);
                let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
                let allowed = MSG_DONTWAIT
                    | if write {
                        MSG_NOSIGNAL | 0x8000
                    } else {
                        MSG_TRUNC | MSG_PEEK
                    };
                if flags & !allowed != 0 {
                    return Err(EOPNOTSUPP.into());
                }
                let bufs = Buffers::from_user::<U>(
                    b,
                    c,
                    matches!(call, 65 | 66),
                    write,
                    MAX_RECORD,
                    write,
                )?;
                // A zero-byte read must not consume a packet. recvfrom
                // with a zero-size destination can still discard one.
                if matches!(call, 63 | 65) && bufs.capacity == 0 {
                    return Ok(0);
                }
                if write {
                    let dest = if call == 206 && e != 0 && f != 0 {
                        if kind != DGRAM {
                            return Err((-106).into());
                        }
                        Some(self.local_address(fs, Address::read::<U>(e, f)?, kind)?)
                    } else {
                        None
                    };
                    let mut data = bufs.buffer()?;
                    bufs.gather::<U>(&mut data)?;
                    match self.send_record(id, dest, data, Control::default()) {
                        Err(EAGAIN) => blocked(nonblock),
                        result => result.map_err(Into::into),
                    }
                } else {
                    let source = if call == 207 && e != 0 {
                        Some((e, f))
                    } else {
                        None
                    };
                    self.receive_record::<U>(id, bufs, flags, source, nonblock, None)
                }
            }
            _ => Err(EOPNOTSUPP.into()),
        }
    }
    pub(super) fn unix_send_bytes(&mut self, id: BoundUnix, bytes: &[u8]) -> Result<usize> {
        let mut data = Vec::new();
        data.try_reserve_exact(bytes.len()).map_err(|_| ENOBUFS)?;
        data.extend_from_slice(bytes);
        self.send_record(id, None, data, Control::default())
    }

    fn send_record(
        &mut self,
        id: BoundUnix,
        destination: Option<BoundUnix>,
        bytes: Vec<u8>,
        mut control: Control,
    ) -> Result<usize> {
        let s = self.unix.get(id)?;
        if s.shut_write {
            return Err(-32);
        }
        let peer = destination.or(s.peer).ok_or(ENOTCONN)?;
        let from = s.address;
        let kind = s.kind;
        let len = bytes.len();
        if len > MAX_RECORD {
            return Err(-90);
        }
        let Ok(dest) = self.unix.get(peer) else {
            if kind == DGRAM {
                if destination.is_none() {
                    self.unix.get_mut(id)?.peer = None;
                }
                return Err(ECONNREFUSED);
            }
            return Err(-32);
        };
        if dest.shut_read {
            return Err(-32);
        }
        if dest.peer.is_some_and(|peer| peer != id) {
            return Err(-1);
        }
        if !dest.room() || len > MAX_RECORD - dest.bytes {
            return Err(EAGAIN);
        }
        self.prepare_control(peer, &mut control)?;
        let msg = Record {
            from,
            bytes,
            control,
        };
        let charge = msg.charge();
        if self.unix.charged + charge > TOTAL_RECORD_BYTES {
            return Err(ENOBUFS);
        }
        self.unix
            .get_mut(peer)?
            .records
            .try_reserve(1)
            .map_err(|_| ENOBUFS)?;
        msg.control.retain(self);
        let dest = self.unix.get_mut(peer).expect("reserved receiver");
        dest.records.push_back(msg);
        dest.bytes += len;
        dest.epoch = dest.epoch.wrapping_add(1);
        self.unix.charged += charge;
        self.local_change();
        Ok(len)
    }

    fn receive_record<U: User>(
        &mut self,
        id: BoundUnix,
        bufs: Buffers,
        flags: usize,
        source: Option<(usize, usize)>,
        nonblock: bool,
        header: Option<Message>,
    ) -> IoResult {
        let s = self.unix.get(id)?;
        let Some(msg) = s.records.front() else {
            if s.shut_read
                || (s.kind == SEQPACKET && s.peer.is_some_and(|peer| self.unix.get(peer).is_err()))
            {
                if let Some(h) = header {
                    self.record_output::<U>(id, h, flags, false)?;
                }
                return Ok(0);
            }
            if s.kind == SEQPACKET && s.peer.is_none() {
                return Err(ENOTCONN.into());
            }
            return blocked(nonblock);
        };
        let full = msg.bytes.len();
        let copied = full.min(bufs.capacity);
        bufs.scatter::<U>(&msg.bytes[..copied])?;
        if let Some((addr, size)) = source {
            msg.from.store::<U>(addr, size, true)?
        }
        if let Some(h) = header {
            self.record_output::<U>(id, h, flags, copied < full)?;
        }
        // Even a zero-length datagram is a record. Do not use the byte
        // count as the queue's readiness flag or split a short receive.
        if flags & MSG_PEEK == 0 {
            let s = self.unix.get_mut(id)?;
            let was_full = !s.room();
            let msg = s.records.pop_front().expect("peeked datagram");
            s.bytes -= full;
            if was_full && s.room() {
                s.space_epoch = s.space_epoch.wrapping_add(1);
            }
            self.unix.charged -= msg.charge();
            msg.control.release(self);
            self.local_change();
        }
        Ok(if flags & MSG_TRUNC == 0 { copied } else { full })
    }
}

fn blocked(nonblock: bool) -> IoResult {
    if nonblock {
        Err(EAGAIN.into())
    } else {
        Err(IoError::WouldBlock)
    }
}

fn validate(family: u32, flags: usize, protocol: u32) -> Result<u8> {
    if flags & !(0xf | O_NONBLOCK | O_CLOEXEC) != 0 {
        return Err(EINVAL);
    }
    let kind = (flags & 0xf) as u8;
    match family {
        1 => {
            if !matches!(kind, STREAM | DGRAM | SEQPACKET) {
                return Err(-94);
            }
            if !matches!(protocol, 0 | 1) {
                return Err(-93);
            }
            Ok(kind)
        }
        // IPv4 has no socketpair operation, but Linux constructs the
        // requested protocol endpoint before checking that operation.
        2 => match (kind, protocol) {
            (STREAM, 0 | 6) | (DGRAM, 0 | 17) => Err(EOPNOTSUPP),
            _ => Err(-93),
        },
        _ => Err(-97),
    }
}
