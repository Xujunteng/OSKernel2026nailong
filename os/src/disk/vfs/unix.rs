// SPDX-License-Identifier: GPL-3.0-only
//! Connected, unnamed Unix streams backed by two bounded VFS channels.
use super::{
    EFAULT, EINVAL, ENFILE, FileState, MAX_OPEN_FILES, Metadata, O_CLOEXEC, O_NONBLOCK, Object,
    Pipes, Result, User, runtime,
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
