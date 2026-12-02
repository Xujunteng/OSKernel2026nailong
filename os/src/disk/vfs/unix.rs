// SPDX-License-Identifier: GPL-3.0-only
//! Connected, unnamed Unix streams backed by two bounded VFS channels.
use super::{
    EFAULT, EINVAL, ENFILE, FileState, O_CLOEXEC, O_NONBLOCK, Object, Pipes, Result, User,
};

pub(super) const AF_UNIX: u16 = 1;

#[derive(Clone, Copy)]
pub(super) struct Stream {
    pub(super) receive: usize,
    pub(super) send: usize,
}

impl Stream {
    pub(super) fn close(self, pipes: &mut Pipes) {
        pipes.close(self.receive, true);
        pipes.close(self.send, false);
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
        self.pipes.activate(receive);
        self.pipes.activate(send);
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
