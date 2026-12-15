// SPDX-License-Identifier: GPL-3.0-only
//! Connected, unnamed Unix streams backed by two bounded VFS channels.
use super::{
    AT_FDCWD, EFAULT, EINVAL, ENFILE, ENOENT, Ext4, FileState, MAX_OPEN_FILES, Metadata, O_CLOEXEC,
    O_NONBLOCK, Object, PIPE_BUF, Pipes, ReadAt, Result, User, runtime,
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
pub(super) struct BoundUnix {
    pub(super) kind: u8,
    pub(super) bound: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Stream {
    pub(super) receive: usize,
    pub(super) send: usize,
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

impl FileState {
    pub(super) fn new_unix_socket<U: User>(
        &mut self,
        family: u32,
        flags: usize,
        protocol: u32,
    ) -> Result<usize> {
        if family != u32::from(AF_UNIX) {
            return Err(-97); // EAFNOSUPPORT
        }
        if flags & !(0xf | O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let kind = flags & 0xf;
        if !matches!(kind, 1 | 2 | 5) {
            return Err(-94); // ESOCKTNOSUPPORT
        }
        if protocol != 0 {
            return Err(-93); // EPROTONOSUPPORT
        }
        let fd = self.next_open_fd::<U>()?;
        let status = 2 | (flags & (O_NONBLOCK | O_CLOEXEC));
        self.install(
            fd,
            Object::UnixSocket(BoundUnix {
                kind: kind as u8,
                bound: false,
            }),
            status,
        );
        Ok(fd)
    }

    pub(super) fn unix_socket_syscall<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        [fd, b, c, d, e, _]: [usize; 6],
    ) -> Result<usize> {
        const SOL_SOCKET: usize = 1;
        const SO_TYPE: usize = 3;
        const SO_ERROR: usize = 4;
        const SO_SNDBUF: usize = 7;
        const SO_RCVBUF: usize = 8;
        const SO_ACCEPTCONN: usize = 30;
        const SO_PROTOCOL: usize = 38;
        const SO_DOMAIN: usize = 39;
        const EADDRINUSE: isize = -98;
        const ENOPROTOOPT: isize = -92;
        const EOPNOTSUPP: isize = -95;
        const ENOTCONN: isize = -107;
        const ENOTSOCK: isize = -88;

        let (slot, file) = self.open_file(fd)?;
        if file.flags & super::O_PATH != 0 {
            return Err(super::EBADF);
        }
        let Object::UnixSocket(sock) = file.object else {
            return Err(ENOTSOCK);
        };
        match id {
            200 => {
                // bind(fd, addr, addrlen)
                if sock.bound {
                    return Err(EINVAL);
                }
                if !(2..=110).contains(&c) {
                    return Err(EINVAL);
                }
                if b == 0 {
                    return Err(EFAULT);
                }
                let mut raw = [0u8; 110];
                U::load(b, &mut raw[..c])?;
                let family = u16::from_ne_bytes([raw[0], raw[1]]);
                if family != AF_UNIX {
                    return Err(EINVAL);
                }
                if c == 2 || raw[2] == 0 {
                    // Unnamed or abstract Unix domain socket.
                    if let Some(open) = self.files[slot].as_mut() {
                        open.object = Object::UnixSocket(BoundUnix {
                            kind: sock.kind,
                            bound: true,
                        });
                    }
                    return Ok(0);
                }
                let path_bytes = &raw[2..c];
                let len = path_bytes
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(path_bytes.len());
                let path = core::str::from_utf8(&path_bytes[..len]).map_err(|_| EINVAL)?;
                let (parent, name) =
                    self.parent_and_name(fs, AT_FDCWD as usize, path, false, true)?;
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
                if let Some(open) = self.files[slot].as_mut() {
                    open.object = Object::UnixSocket(BoundUnix {
                        kind: sock.kind,
                        bound: true,
                    });
                }
                self.notify_node_event(
                    inode,
                    parent,
                    Some(name),
                    super::inotify::IN_CREATE,
                    0,
                    false,
                    false,
                );
                Ok(0)
            }
            204 => {
                // getsockname
                if c == 0 {
                    return Err(EFAULT);
                }
                let mut len_raw = [0u8; 4];
                U::load(c, &mut len_raw)?;
                let cap = i32::from_ne_bytes(len_raw);
                if cap < 0 {
                    return Err(EINVAL);
                }
                let name = AF_UNIX.to_ne_bytes();
                let copy = (cap as usize).min(name.len());
                if copy != 0 {
                    U::store(b, &name[..copy])?;
                }
                U::store(c, &(name.len() as u32).to_ne_bytes())?;
                Ok(0)
            }
            209 if b == SOL_SOCKET => {
                // getsockopt
                let value: i32 = match c {
                    SO_TYPE => i32::from(sock.kind),
                    SO_DOMAIN => i32::from(AF_UNIX),
                    SO_ERROR | SO_ACCEPTCONN | SO_PROTOCOL => 0,
                    SO_SNDBUF | SO_RCVBUF => PIPE_BUF as i32,
                    _ => return Err(ENOPROTOOPT),
                };
                if e == 0 {
                    return Err(EFAULT);
                }
                let mut len_raw = [0u8; 4];
                U::load(e, &mut len_raw)?;
                let cap = i32::from_ne_bytes(len_raw);
                if cap < 0 {
                    return Err(EINVAL);
                }
                let bytes = value.to_ne_bytes();
                let copy = (cap as usize).min(bytes.len());
                if copy != 0 {
                    U::store(d, &bytes[..copy])?;
                }
                U::store(e, &(copy as u32).to_ne_bytes())?;
                Ok(0)
            }
            208 | 209 => Err(ENOPROTOOPT),
            205 | 210 => Err(ENOTCONN),
            _ => Err(EOPNOTSUPP),
        }
    }

    pub(super) fn socket_pair<U: User>(
        &mut self,
        family: u32,
        kind: usize,
        protocol: u32,
        ptr: usize,
    ) -> Result<usize> {
        match family {
            1 => {}
            2 => return Err(-95), // EOPNOTSUPP: IPv4 has no socketpair.
            _ => return Err(-97), // EAFNOSUPPORT
        }
        if kind & !(0xf | O_NONBLOCK | O_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        if kind & 0xf != 1 {
            return Err(-94); // ESOCKTNOSUPPORT
        }
        if !matches!(protocol, 0 | 1) {
            return Err(-93); // EPROTONOSUPPORT
        }
        let fds = self.next_fd_pair::<U>()?;
        let [receive, send] = {
            let mut free = self.pipes.free_slots();
            [free.next().ok_or(ENFILE)?, free.next().ok_or(ENFILE)?]
        };
        // No endpoint exists until both numbers have been copied to userspace.
        if ptr == 0 {
            return Err(EFAULT);
        }
        Self::store_fd_pair::<U>(ptr, fds)?;
        self.pipes
            .activate(receive, false, super::pipe::DEFAULT_CAPACITY);
        self.pipes
            .activate(send, false, super::pipe::DEFAULT_CAPACITY);
        let flags = 2 | (kind & (O_NONBLOCK | O_CLOEXEC));
        self.install(fds[0], Object::UnixStream(Stream { receive, send }), flags);
        self.install(
            fds[1],
            Object::UnixStream(Stream {
                receive: send,
                send: receive,
            }),
            flags,
        );
        Ok(0)
    }
}
