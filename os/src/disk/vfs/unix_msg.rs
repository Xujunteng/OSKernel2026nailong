// SPDX-License-Identifier: GPL-3.0-only
//! Native UNIX messages. Sending borrows slots until enqueue commits.
//! A queued control record owns one reference per slot, including duplicates.
use super::super::{Fd, PIPE_BUF, socket_io::Message};
use super::*;

const RIGHTS: i32 = 1;
const CREDENTIALS: i32 = 2;
const MAX_RIGHTS: usize = 253;
const MSG_CTRUNC: usize = 8;
const MSG_CMSG_CLOEXEC: usize = 0x4000_0000;
const HEADER: usize = 16;

#[derive(Default)]
pub(in super::super) struct Control {
    files: Vec<usize>,
    cred: Option<[i32; 3]>,
}

impl Control {
    pub(super) fn cost(&self) -> usize {
        self.files.capacity() * size_of::<usize>()
    }

    // A receive attempt uses a borrowed snapshot. File table entries are
    // installed only after all copyout succeeds, including on MSG_PEEK.
    fn snapshot(&self, passcred: bool) -> Result<Self> {
        let mut files = Vec::new();
        files
            .try_reserve_exact(self.files.len())
            .map_err(|_| ENOBUFS)?;
        files.extend_from_slice(&self.files);
        Ok(Self {
            files,
            cred: self.cred.filter(|_| passcred),
        })
    }

    pub(super) fn retain(&self, fs: &mut FileState) {
        for &slot in &self.files {
            fs.files[slot].as_mut().expect("validated right").references += 1;
        }
    }

    pub(super) fn release(self, fs: &mut FileState) {
        for slot in self.files {
            fs.release_reference(slot);
        }
    }
}

pub(super) struct Mark {
    start: usize,
    end: usize,
    pub(super) control: Control,
}

impl FileState {
    fn sender(&self) -> [i32; 3] {
        [
            self.processes[self.active].pid as i32,
            self.credentials.uid.real as i32,
            self.credentials.gid.real as i32,
        ]
    }

    fn parse_control<U: User>(&self, h: Message) -> Result<Control> {
        let mut control = Control::default();
        if h.space == 0 {
            return Ok(control);
        }
        if h.space > MAX_RECORD {
            return Err(ENOBUFS);
        }
        if h.control == 0 || h.control.checked_add(h.space).is_none() {
            return Err(EFAULT);
        }
        let mut raw = Vec::new();
        raw.try_reserve_exact(h.space).map_err(|_| ENOBUFS)?;
        raw.resize(h.space, 0);
        U::load(h.control, &mut raw)?;
        let mut buf = &raw[..];
        while buf.len() >= HEADER {
            let len = usize::from_ne_bytes(buf[..8].try_into().unwrap());
            let level = i32::from_ne_bytes(buf[8..12].try_into().unwrap());
            let kind = i32::from_ne_bytes(buf[12..16].try_into().unwrap());
            if len < HEADER || len > buf.len() {
                return Err(EINVAL);
            }
            if level == 1 {
                let payload = &buf[HEADER..len];
                match kind {
                    RIGHTS => {
                        let ints = payload.as_chunks::<4>().0;
                        if ints.len() + control.files.len() > MAX_RIGHTS {
                            return Err(EINVAL);
                        }
                        control
                            .files
                            .try_reserve_exact(ints.len())
                            .map_err(|_| ENOBUFS)?;
                        for &fd in ints {
                            let slot = self.fd(i32::from_ne_bytes(fd) as usize)?.slot();
                            control.files.push(slot);
                        }
                    }
                    CREDENTIALS if payload.len() == 12 => {
                        let mut cred = [0; 3];
                        for (id, bytes) in cred.iter_mut().zip(payload.as_chunks::<4>().0) {
                            *id = i32::from_ne_bytes(*bytes);
                        }
                        if cred != self.sender() {
                            return Err(-1);
                        }
                        control.cred = Some(cred);
                    }
                    _ => return Err(EINVAL),
                }
            }
            buf = &buf[len.next_multiple_of(8).min(buf.len())..];
        }
        Ok(control)
    }

    fn endpoint_slot(&self, slot: usize) -> Option<BoundUnix> {
        match self.files[slot]?.object {
            Object::UnixStream(s) => Some(s.local),
            Object::UnixSocket(id) => Some(id),
            _ => None,
        }
    }

    /// Keep the owning graph shallow. A listener also owns its pending
    /// children. Allow an ordinary UNIX endpoint to travel, but refuse
    /// cycles and nested UNIX rights until there is a socket collector.
    pub(super) fn prepare_control(&self, peer: BoundUnix, c: &mut Control) -> Result<()> {
        let dest = self.unix.get(peer)?;
        if dest.passcred {
            c.cred.get_or_insert_with(|| self.sender());
        } else {
            c.cred = None;
        }
        if !c
            .files
            .iter()
            .any(|&slot| self.endpoint_slot(slot).is_some())
        {
            return Ok(());
        }
        let owner = self
            .unix
            .all
            .iter()
            .find(|s| s.pending.contains(&peer))
            .map_or(peer, |s| s.id);
        let contains = |ep: &Endpoint, wanted: Option<BoundUnix>| {
            ep.records
                .iter()
                .map(|r| &r.control)
                .chain(ep.marks.iter().map(|m| &m.control))
                .flat_map(|ctrl| &ctrl.files)
                .filter_map(|&k| self.endpoint_slot(k))
                .any(|id| wanted.is_none_or(|w| id == w))
        };
        for id in c.files.iter().filter_map(|&k| self.endpoint_slot(k)) {
            let ep = self.unix.get(id)?;
            if id == peer || id == owner || !ep.pending.is_empty() || contains(ep, None) {
                return Err(-40);
            }
        }
        if self.unix.all.iter().any(|s| contains(s, Some(owner))) {
            return Err(-40);
        }
        Ok(())
    }

    // 接收端得到的是在本进程表中安装的新描述符。控制缓冲容量限制可交付的
    // 数量，截断标志和 CLOEXEC 分别描述消息是否完整与新表项的继承行为。
    fn install_control<U: User>(
        &mut self,
        h: Message,
        c: Control,
        flags: usize,
        truncated: bool,
    ) -> Result<()> {
        let mut out = flags & MSG_CMSG_CLOEXEC;
        if truncated {
            out |= MSG_TRUNC;
        }
        let mut used = 0;
        let mut fds = Vec::new();
        let space = h.space.min(32 + HEADER + MAX_RIGHTS * 4 + 4);
        if let Some(cred) = c.cred {
            let mut bytes = [0; 28];
            let len = space.min(bytes.len());
            if len < bytes.len() {
                out |= MSG_CTRUNC;
            }
            if len >= HEADER {
                write_header(&mut bytes, len, CREDENTIALS);
                for (dst, id) in bytes[HEADER..].as_chunks_mut::<4>().0.iter_mut().zip(cred) {
                    *dst = id.to_ne_bytes();
                }
                copy_control::<U>(h.control, 0, &bytes[..len])?;
                used = space.min(32);
            }
        }
        if !c.files.is_empty() {
            let cap = (space - used).saturating_sub(HEADER) / 4;
            let max = cap.min(c.files.len());
            fds.try_reserve_exact(max).map_err(|_| ENOBUFS)?;
            let mut next = 0;
            for _ in 0..max {
                let Ok(fd) = self.next_fd::<U>(next) else {
                    break;
                };
                if self.table_mut().entries.ensure_slot(fd).is_err() {
                    break;
                }
                fds.push(fd);
                next = fd + 1;
            }
            if fds.len() < c.files.len() {
                out |= MSG_CTRUNC;
            }
            if !fds.is_empty() {
                let len = HEADER + fds.len() * 4;
                let mut raw = Vec::new();
                raw.try_reserve_exact(len).map_err(|_| ENOBUFS)?;
                raw.resize(HEADER, 0);
                write_header(&mut raw, len, RIGHTS);
                for &fd in &fds {
                    raw.extend_from_slice(&(fd as i32).to_ne_bytes());
                }
                copy_control::<U>(h.control, used, &raw)?;
                used = (used + len.next_multiple_of(8)).min(space);
            }
        }
        h.finish::<U>(used, out)?;
        for (fd, slot) in fds.into_iter().zip(c.files) {
            self.table_mut()
                .entries
                .set_reserved(fd, Fd::new(slot, out & MSG_CMSG_CLOEXEC != 0));
            self.files[slot].as_mut().expect("queued file").references += 1;
        }
        Ok(())
    }

    pub(in super::super) fn write_stream(
        &mut self,
        s: Stream,
        data: &[u8],
        nb: bool,
        mut c: Control,
    ) -> IoResult {
        if data.is_empty() {
            return Ok(0);
        }
        let peer = self.unix.get(s.local)?.peer.ok_or(ENOTCONN)?;
        if self.unix.get(peer).is_err() {
            return Err((-32).into());
        }
        self.prepare_control(peer, &mut c)?;
        let start = self.pipes.queued(s.send);
        let mut push = || {
            self.pipes
                .push(&mut self.ram.borrow_mut(), s.send, data, nb, true)
        };
        if c.cred.is_none() && c.files.is_empty() {
            return push();
        }
        let budget = TOTAL_RECORD_BYTES.saturating_sub(self.unix.charged);
        let marks = &mut self.unix.get_mut(peer)?.marks;
        if c.files.is_empty()
            && let Some(last) = marks.back_mut()
            && last.end == start
            && last.control.files.is_empty()
            && last.control.cred == c.cred
        {
            let count = push()?;
            last.end += count;
            return Ok(count);
        }
        // Stage growth until the pipe accepts data. A blocked write owns no storage.
        let mut grown = VecDeque::new();
        let mut charge = c.cost();
        if marks.len() >= PACKET_LIMIT {
            return Err(ENOBUFS.into());
        }
        if marks.len() == marks.capacity() {
            let next = (marks.len() * 2).clamp(1, PACKET_LIMIT);
            grown.try_reserve_exact(next).map_err(|_| ENOBUFS)?;
            charge += (grown.capacity() - marks.capacity()) * size_of::<Mark>();
        }
        if charge > budget {
            return Err(ENOBUFS.into());
        }
        let count = push()?;
        if grown.capacity() != 0 {
            grown.append(marks);
            *marks = grown;
        }
        c.retain(self);
        self.unix.charged += charge;
        self.unix.get_mut(peer)?.marks.push_back(Mark {
            start,
            end: start + count,
            control: c,
        });
        Ok(count)
    }

    /// A stream control message is associated with the first consumed
    /// byte of the send. Plain read and splice discard attached rights.
    pub(in super::super) fn consume_stream(&mut self, s: Stream, n: usize) {
        self.pipes.consume(&mut self.ram.borrow_mut(), s.receive, n);
        if n == 0 || self.unix.get(s.local).is_ok_and(|ep| ep.marks.is_empty()) {
            return;
        }
        while let Some(m) = self.unix.get_mut(s.local).unwrap().marks.front_mut() {
            if n <= m.start {
                break;
            }
            if n < m.end && m.control.cred.is_some() {
                let files = core::mem::take(&mut m.control.files);
                self.unix.charged -= files.capacity() * size_of::<usize>();
                for slot in files {
                    self.release_reference(slot);
                }
                break;
            }
            let mark = self
                .unix
                .get_mut(s.local)
                .unwrap()
                .marks
                .pop_front()
                .unwrap();
            self.unix.charged -= mark.control.cost();
            mark.control.release(self);
        }
        let marks = &mut self.unix.get_mut(s.local).unwrap().marks;
        if marks.is_empty() {
            let capacity = core::mem::take(marks).capacity();
            self.unix.charged -= capacity * size_of::<Mark>();
            return;
        }
        for mark in marks {
            mark.start = mark.start.saturating_sub(n);
            mark.end = mark.end.saturating_sub(n);
        }
    }

    pub(in super::super) fn stream_limit(&self, s: Stream, cap: usize) -> usize {
        self.unix
            .get(s.local)
            .ok()
            .and_then(|ep| ep.marks.front())
            .map_or(cap, |m| {
                // Different credentials must never be reported for leading bytes.
                cap.min(if m.control.cred.is_some() && m.start != 0 {
                    m.start
                } else {
                    m.end
                })
            })
    }

    fn read_message_stream<U: User>(
        &mut self,
        s: Stream,
        h: Message,
        bufs: Buffers,
        flags: usize,
        nb: bool,
    ) -> IoResult {
        let mut data = bufs.buffer()?;
        data.truncate(self.stream_limit(s, data.len()));
        let n = self
            .pipes
            .peek_stream(&self.ram.borrow(), s.receive, &mut data, nb)?;
        let ep = self.unix.get(s.local)?;
        let control = match ep.marks.front() {
            Some(m) if m.start < n => m.control.snapshot(ep.passcred)?,
            _ => Control::default(),
        };
        bufs.scatter::<U>(&data[..n])?;
        write_name::<U>(h, ep.remote)?;
        self.install_control::<U>(h, control, flags, false)?;
        if flags & MSG_PEEK == 0 {
            self.consume_stream(s, n);
        }
        Ok(n)
    }

    pub(super) fn send_local_message<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        slot: usize,
        id: BoundUnix,
        ptr: usize,
        flags: usize,
    ) -> IoResult {
        let file = self.files[slot].ok_or(EBADF)?;
        let ep = self.unix.get(id)?;
        let record = ep.kind != STREAM;
        let stream = match file.object {
            Object::UnixStream(s) => Some(s),
            _ => None,
        };
        let nonblock = file.flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0;
        let allowed = MSG_DONTWAIT | MSG_NOSIGNAL | 0x8000 | 0x80;
        if flags & !allowed != 0 {
            return Err(EOPNOTSUPP.into());
        }
        let h = Message::load::<U>(ptr, true)?;
        let bufs = Buffers::from_user::<U>(
            h.iov,
            h.count,
            true,
            true,
            if record { MAX_RECORD } else { PIPE_BUF },
            record,
        )?;
        if !record && stream.is_none() {
            return Err(ENOTCONN.into());
        }

        let dest = if h.namelen != 0 {
            if ep.kind != DGRAM {
                return Err((-106).into());
            }
            Some(self.local_address(fs, Address::read::<U>(h.name, h.namelen)?, DGRAM)?)
        } else {
            None
        };
        let control = self.parse_control::<U>(h)?;
        self.unix.sending_rights = !control.files.is_empty();
        let mut bytes = bufs.buffer()?;
        bufs.gather::<U>(&mut bytes)?;
        if let Some(s) = stream {
            return self.write_stream(s, &bytes, nonblock, control);
        }
        match self.send_record(id, dest, bytes, control) {
            Err(EAGAIN) => blocked(nonblock),
            r => r.map_err(Into::into),
        }
    }

    pub(in super::super) fn receive_local_message<U: User>(
        &mut self,
        fd: usize,
        ptr: usize,
        flags: usize,
    ) -> IoResult {
        let (slot, file) = self.open_file(fd)?;
        let id = self.endpoint_slot(slot).ok_or(-88isize)?;

        let ep = self.unix.get(id)?;
        let record = ep.kind != STREAM;
        let stream = match file.object {
            Object::UnixStream(s) => Some(s),
            _ => None,
        };
        let nonblock = file.flags & O_NONBLOCK != 0 || flags & MSG_DONTWAIT != 0;
        let allowed = MSG_DONTWAIT | MSG_CMSG_CLOEXEC | MSG_PEEK | MSG_TRUNC;
        if flags & !allowed != 0 {
            return Err(EOPNOTSUPP.into());
        }
        let h = Message::load::<U>(ptr, false)?;
        let bufs = Buffers::from_user::<U>(
            h.iov,
            h.count,
            true,
            false,
            if record { MAX_RECORD } else { PIPE_BUF },
            false,
        )?;
        if !record && stream.is_none() {
            return Err(ENOTCONN.into());
        }
        if let Some(s) = stream {
            self.read_message_stream::<U>(s, h, bufs, flags, nonblock)
        } else {
            self.receive_record::<U>(id, bufs, flags, None, nonblock, Some(h))
        }
    }

    pub(super) fn record_output<U: User>(
        &mut self,
        id: BoundUnix,
        h: Message,
        flags: usize,
        short: bool,
    ) -> Result<()> {
        let ep = self.unix.get(id)?;
        let c = match ep.records.front() {
            Some(r) => {
                write_name::<U>(h, r.from)?;
                r.control.snapshot(ep.passcred)?
            }
            None => {
                write_name::<U>(h, Address::unnamed())?;
                Control::default()
            }
        };
        self.install_control::<U>(h, c, flags, short)
    }
}

fn write_name<U: User>(h: Message, name: Address) -> Result<()> {
    let full = if h.name == 0 || name.len == 2 {
        0
    } else {
        name.len as usize
    };
    if full != 0 && h.namelen != 0 {
        U::store(h.name, &name.raw[..h.namelen.min(full)])?;
    }
    U::store(h.ptr + 8, &(full as u32).to_ne_bytes())
}

fn write_header(bytes: &mut [u8], len: usize, kind: i32) {
    bytes[..8].copy_from_slice(&len.to_ne_bytes());
    bytes[8..12].copy_from_slice(&1i32.to_ne_bytes());
    bytes[12..16].copy_from_slice(&kind.to_ne_bytes());
}
fn copy_control<U: User>(base: usize, off: usize, bytes: &[u8]) -> Result<()> {
    if base == 0 {
        return Err(EFAULT);
    }
    U::store(base.checked_add(off).ok_or(EFAULT)?, bytes)
}
