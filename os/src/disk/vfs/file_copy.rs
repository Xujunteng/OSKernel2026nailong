// SPDX-License-Identifier: GPL-3.0-only
//! File transfers with independent descriptor positions.
use super::pipe::{IoError, IoResult};
use super::{
    EAGAIN, EBADF, EINVAL, EISDIR, EROFS, ESPIPE, Ext4, FIRST_INODE, FileState, MAX_RW_COUNT,
    O_APPEND, O_NONBLOCK, Object, ReadAt, Result, User, fat, overlay, ram, rtc,
};

use core::ops::Range;

const EXDEV: isize = -18;
const EOVERFLOW: isize = -75;

impl FileState {
    #[inline(never)]
    pub(super) fn copy_file_range<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        [input_fd, input_offset, output_fd, output_offset, len, flags]: [usize; 6],
    ) -> Result<usize> {
        let (input_slot, input) = self.open_file(input_fd as u32 as usize)?;
        let (output_slot, output) = self.open_file(output_fd as u32 as usize)?;
        let read = copy_offset::<U>(input_offset, input.offset)?;
        let write = copy_offset::<U>(output_offset, output.offset)?;
        if flags as u32 != 0 || read > i64::MAX as u64 || write > i64::MAX as u64 {
            return Err(EINVAL);
        }
        let (Object::Node(source), Object::Node(target)) = (input.object, output.object) else {
            return Err(EINVAL);
        };
        let source_meta = self.metadata(fs, source)?;
        let target_meta = self.metadata(fs, target)?;
        if source_meta.is_directory() || target_meta.is_directory() {
            return Err(EISDIR);
        }
        if !source_meta.is_file() || !target_meta.is_file() {
            return Err(EINVAL);
        }
        if input.flags & 3 == 1
            || input.flags & super::O_PATH != 0
            || output.flags & 3 == 0
            || output.flags & O_APPEND != 0
        {
            return Err(EBADF);
        }
        let on_fat = fat::contains(source);
        let on_ext2 = super::ext2::contains(source);
        if self.filesystem_id(source) != self.filesystem_id(target) {
            return Err(EXDEV);
        }
        self.check_mount_write(output.mount)?;
        if target < FIRST_INODE && !on_fat && !on_ext2 && !overlay::contains(target) {
            return Err(EROFS);
        }

        let len = (len.min(MAX_RW_COUNT) as u64).min(source_meta.size.saturating_sub(read));
        if write + len > i64::MAX as u64 {
            return Err(EOVERFLOW);
        }
        if source == target && len != 0 && read < write + len && write < read + len {
            return Err(EINVAL);
        }

        if len == 0 {
            return Ok(0);
        }
        for ptr in [input_offset, output_offset] {
            if ptr != 0 && !U::check(ptr, 8, true) {
                return Err(super::EFAULT);
            }
        }
        let done = self.copy_node_bytes::<U, R>(
            fs,
            source,
            read..read + len,
            Object::Node(target),
            write,
        )?;
        if done == 0 {
            return Ok(0);
        }
        self.file_accessed::<U>(input, source, false);
        self.notify_inode_by_slot(input_slot, source, super::inotify::IN_ACCESS, false);
        self.notify_inode_by_slot(output_slot, target, super::inotify::IN_MODIFY, false);
        let mut result = Ok(done as usize);
        for (pointer, slot, position) in [
            (input_offset, input_slot, read + done),
            (output_offset, output_slot, write + done),
        ] {
            if pointer == 0 {
                self.files[slot].as_mut().expect("open description").offset = position;
            } else if let Err(error) = U::store(pointer, &position.to_le_bytes()) {
                result = Err(error);
            }
        }
        result
    }

    #[inline(never)]
    pub(super) fn sendfile<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        output_fd: usize,
        input_fd: usize,
        offset: usize,
        len: usize,
    ) -> Result<usize> {
        // Linux copies in the optional off_t before looking up descriptors.
        let mut position = copy_offset::<U>(offset, 0)?;
        let (input_slot, input) = self.open_file(input_fd as u32 as usize)?;
        if input.flags & 3 == 1 || input.flags & super::O_PATH != 0 {
            return Err(EBADF);
        }
        if offset == 0 {
            position = input.offset;
        }
        if position > i64::MAX as u64 || len > isize::MAX as usize {
            return Err(EINVAL);
        }
        let (output_slot, output) = self.open_file(output_fd as u32 as usize)?;
        if output.flags & 3 == 0 {
            return Err(EBADF);
        }
        if output.flags & O_APPEND != 0 {
            return Err(EINVAL);
        }
        let Object::Node(source) = input.object else {
            return Err(EINVAL);
        };
        let target = match output.object {
            // Discard bytes via the registered driver even when opened by an alias.
            Object::Node(inode) => Object::Node(
                output
                    .device
                    .filter(|&device| rtc::is_memory_device(device))
                    .unwrap_or(inode),
            ),
            Object::UnixSocket(_) => output.object,
            _ => return Err(EINVAL),
        };
        let file_target = match target {
            Object::Node(inode) if !rtc::is_memory_device(inode) => Some(inode),
            _ => None,
        };
        let metadata = self.metadata(fs, source)?;
        if !metadata.is_file() {
            return Err(EINVAL);
        }
        if let Some(target) = file_target {
            if !self.metadata(fs, target)?.is_file() {
                return Err(EINVAL);
            }
            self.check_mount_write(output.mount)?;
            if target < FIRST_INODE
                && !fat::contains(target)
                && !super::ext2::contains(target)
                && !overlay::contains(target)
            {
                return Err(EROFS);
            }
        }
        let len = (len.min(MAX_RW_COUNT) as u64).min(metadata.size.saturating_sub(position));
        let write = output.offset;
        if matches!(target, Object::UnixSocket(_)) {
            if offset != 0 && !U::check(offset, 8, true) {
                return Err(super::EFAULT);
            }
        } else if write
            .checked_add(len)
            .is_none_or(|end| end > i64::MAX as u64)
        {
            return Err(EOVERFLOW);
        }
        let done =
            self.copy_node_bytes::<U, R>(fs, source, position..position + len, target, write)?;
        if done != 0 {
            self.file_accessed::<U>(input, source, false);
            self.notify_inode_by_slot(input_slot, source, super::inotify::IN_ACCESS, false);
            if let Some(target) = file_target {
                self.notify_inode_by_slot(output_slot, target, super::inotify::IN_MODIFY, false);
            }
        }
        if offset == 0 {
            self.files[input_slot]
                .as_mut()
                .expect("open description")
                .offset = position + done;
        }
        if file_target.is_some() {
            self.files[output_slot]
                .as_mut()
                .expect("open description")
                .offset = write + done;
        }
        if offset != 0 {
            // Linux copies out even at EOF. A writeback fault does not undo
            // bytes already committed to the output or its open position.
            U::store(offset, &(position + done).to_le_bytes())?;
        }
        Ok(done as usize)
    }

    #[inline(never)]
    pub(super) fn splice<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        [in_fd, off_in, out_fd, off_out, len, flags]: [usize; 6],
    ) -> IoResult {
        const SPLICE_F_NONBLOCK: usize = 2;
        const EPIPE: isize = -32;
        let (in_slot, in_file) = self.open_file(in_fd as u32 as usize)?;
        let (out_slot, out_file) = self.open_file(out_fd as u32 as usize)?;
        if in_file.flags & 3 == 1 || in_file.flags & super::O_PATH != 0 || out_file.flags & 3 == 0 {
            return Err(EBADF.into());
        }
        let in_pipe = match in_file.object {
            Object::PipeRead(q) => Some(q),
            Object::Fifo(end) if end.access != 1 => Some(end.queue),
            _ => None,
        };
        let out_pipe = match out_file.object {
            Object::PipeWrite(q) => Some(q),
            Object::Fifo(end) if end.access != 0 => Some(end.queue),
            _ => None,
        };
        if in_pipe.is_none() && out_pipe.is_none() {
            return Err(EINVAL.into());
        }
        if in_pipe.is_some() && in_pipe == out_pipe {
            return Err(EINVAL.into());
        }
        let in_is_stream = in_pipe.is_some()
            || matches!(
                in_file.object,
                Object::UnixStream(_) | Object::UnixSocket(_) | Object::Stdin
            )
            || in_file.device.is_some();
        let out_is_stream = out_pipe.is_some()
            || matches!(
                out_file.object,
                Object::UnixStream(_) | Object::UnixSocket(_) | Object::Console
            )
            || out_file.device.is_some();
        #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
        let (in_is_stream, out_is_stream) = (
            in_is_stream || matches!(in_file.object, Object::Socket(_)),
            out_is_stream || matches!(out_file.object, Object::Socket(_)),
        );
        if (in_is_stream && off_in != 0) || (out_is_stream && off_out != 0) {
            return Err(ESPIPE.into());
        }
        if out_file.flags & O_APPEND != 0 && matches!(out_file.object, Object::Node(_)) {
            return Err(EINVAL.into());
        }
        let in_pos = if off_in != 0 {
            let pos = copy_offset::<U>(off_in, 0)?;
            if pos > i64::MAX as u64 {
                return Err(EINVAL.into());
            }
            pos
        } else {
            in_file.offset
        };
        let out_pos = if off_out != 0 {
            let pos = copy_offset::<U>(off_out, 0)?;
            if pos > i64::MAX as u64 {
                return Err(EINVAL.into());
            }
            pos
        } else {
            out_file.offset
        };

        // Resolve non-pipe endpoints to either a queue (UnixStream) or regular node.
        let in_queue = match (in_pipe, in_file.object) {
            (Some(q), _) => Some(q),
            (None, Object::UnixStream(stream)) => Some(stream.receive),
            _ => None,
        };
        let out_queue = match (out_pipe, out_file.object) {
            (Some(q), _) => Some(q),
            (None, Object::UnixStream(stream)) => Some(stream.send),
            _ => None,
        };

        let nonblock_flag = flags & SPLICE_F_NONBLOCK != 0;
        let in_nb = nonblock_flag || in_file.flags & O_NONBLOCK != 0;
        let out_nb = nonblock_flag || out_file.flags & O_NONBLOCK != 0;

        // Validate regular file endpoints before returning early for len == 0.
        if in_queue.is_none() {
            let Object::Node(src) = in_file.object else {
                return Err(EINVAL.into());
            };
            if in_file.device.is_none() && !self.metadata(fs, src)?.is_file() {
                return Err(EINVAL.into());
            }
        }
        if out_queue.is_none() {
            let Object::Node(dst) = out_file.object else {
                return Err(EINVAL.into());
            };
            let is_mem = out_file.device.is_some_and(rtc::is_memory_device);
            if !is_mem {
                if !self.metadata(fs, dst)?.is_file() {
                    return Err(EINVAL.into());
                }
                self.check_mount_write(out_file.mount)?;
                if overlay::contains(dst) {
                    self.overlay_check_writable(dst)?;
                }
                if self.is_cgroup(dst) {
                    return Err(EINVAL.into());
                }
                self.check_tmpfs_writable(dst)?;
                if dst < FIRST_INODE
                    && !fat::contains(dst)
                    && !super::ext2::contains(dst)
                    && !overlay::contains(dst)
                {
                    return Err(EROFS.into());
                }
            }
        }

        let want = len.min(MAX_RW_COUNT);
        if want == 0 {
            return Ok(0);
        }

        let mut buffer = [0u8; ram::BLOCK];
        match (in_queue, out_queue) {
            (Some(iq), Some(oq)) => {
                if !self.pipes.has_reader(oq) || !self.pipes.has_writer(oq) {
                    return Err(EPIPE.into());
                }
                let queued = self.pipes.queued(iq);
                if queued == 0 {
                    if !self.pipes.has_writer(iq) {
                        return Ok(0);
                    }
                    return Err(if in_nb {
                        EAGAIN.into()
                    } else {
                        IoError::WouldBlock
                    });
                }
                let free = self.pipes.free_space(oq);
                if free == 0 {
                    return Err(if out_nb {
                        EAGAIN.into()
                    } else {
                        IoError::WouldBlock
                    });
                }
                let mut total = 0;
                let target = want.min(queued).min(free);
                while total < target {
                    let step = (target - total).min(buffer.len());
                    let read =
                        self.pipes
                            .peek(&self.ram.borrow(), iq, &mut buffer[..step], true)?;
                    if read == 0 {
                        break;
                    }
                    let pushed = if let Object::UnixStream(stream) = out_file.object {
                        self.write_stream(stream, &buffer[..read], true, Default::default())?
                    } else {
                        self.pipes.push(
                            &mut self.ram.borrow_mut(),
                            oq,
                            &buffer[..read],
                            true,
                            true,
                        )?
                    };
                    if let Object::UnixStream(stream) = in_file.object {
                        self.consume_stream(stream, pushed);
                    } else {
                        self.pipes.consume(&mut self.ram.borrow_mut(), iq, pushed);
                    }
                    total += pushed;
                    if pushed < read || self.pipes.is_packet_mode(iq) {
                        break;
                    }
                }
                if total > 0 && out_pipe.is_some() {
                    self.notify_async_pipe_read(oq);
                }
                Ok(total)
            }
            (None, Some(oq)) => {
                if !self.pipes.has_reader(oq) || !self.pipes.has_writer(oq) {
                    return Err(EPIPE.into());
                }
                let Object::Node(src) = in_file.object else {
                    unreachable!();
                };
                if in_file.device == Some(rtc::NULL) {
                    return Ok(0);
                }
                let avail_file = if in_file.device == Some(rtc::ZERO) {
                    want
                } else {
                    let meta = self.metadata(fs, src)?;
                    meta.size.saturating_sub(in_pos).min(want as u64) as usize
                };
                if avail_file == 0 {
                    return Ok(0);
                }
                let free = self.pipes.free_space(oq);
                if free == 0 {
                    return Err(if out_nb {
                        EAGAIN.into()
                    } else {
                        IoError::WouldBlock
                    });
                }
                let target = avail_file.min(free);
                let mut total = 0;
                while total < target {
                    let step = (target - total).min(buffer.len());
                    let read = if in_file.device == Some(rtc::ZERO) {
                        buffer[..step].fill(0);
                        step
                    } else {
                        match self.read_node(fs, src, in_pos + total as u64, &mut buffer[..step]) {
                            Ok(n) => n,
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error.into()),
                        }
                    };
                    if read == 0 {
                        break;
                    }
                    let pushed = match self.pipes.push(
                        &mut self.ram.borrow_mut(),
                        oq,
                        &buffer[..read],
                        true,
                        true,
                    ) {
                        Ok(n) => n,
                        Err(_) if total != 0 => break,
                        Err(error) => return Err(error),
                    };
                    total += pushed;
                    if pushed < read {
                        break;
                    }
                }
                if total != 0 {
                    self.file_accessed::<U>(in_file, src, false);
                    self.notify_inode_by_slot(in_slot, src, super::inotify::IN_ACCESS, false);
                }
                let new_pos = in_pos + total as u64;
                if off_in == 0 {
                    self.files[in_slot]
                        .as_mut()
                        .expect("open description")
                        .offset = new_pos;
                } else {
                    U::store(off_in, &new_pos.to_le_bytes())?;
                }
                if total > 0 && out_pipe.is_some() {
                    self.notify_async_pipe_read(oq);
                }
                Ok(total)
            }
            (Some(iq), None) => {
                let Object::Node(dst) = out_file.object else {
                    unreachable!();
                };
                let queued = self.pipes.queued(iq);
                if queued == 0 {
                    if !self.pipes.has_writer(iq) {
                        return Ok(0);
                    }
                    return Err(if in_nb {
                        EAGAIN.into()
                    } else {
                        IoError::WouldBlock
                    });
                }
                let target = want.min(queued);
                let is_mem = out_file.device.is_some_and(rtc::is_memory_device);
                let target = if is_mem {
                    target
                } else {
                    self.bounded_write::<U>(out_pos, target)?
                };
                let logical = dst;
                let now = U::realtime();
                let dst = if is_mem {
                    dst
                } else {
                    self.transfer_target(fs, dst, now)?
                };
                let on_fat = fat::contains(dst);
                let on_ext2 = super::ext2::contains(dst);
                let mut total = 0;
                while total < target {
                    let step = (target - total).min(buffer.len());
                    let read =
                        self.pipes
                            .peek(&self.ram.borrow(), iq, &mut buffer[..step], true)?;
                    if read == 0 {
                        break;
                    }
                    let written = if is_mem {
                        read
                    } else if on_fat {
                        match self.mount.borrow_mut().write(
                            &mut self.fat_media()?,
                            dst,
                            out_pos + total as u64,
                            &buffer[..read],
                            now.map(|t| t.0),
                        ) {
                            Ok(n) => n,
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error.into()),
                        }
                    } else if on_ext2 {
                        match self.ext2_mount.borrow_mut().write_file(
                            &mut self.ext2_media()?,
                            dst,
                            out_pos + total as u64,
                            &buffer[..read],
                            now.map_or(0, |t| t.0),
                        ) {
                            Ok(n) => n,
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error.into()),
                        }
                    } else {
                        match self.ram.borrow_mut().write(
                            dst,
                            out_pos + total as u64,
                            &buffer[..read],
                        ) {
                            Ok(n) => n,
                            Err(_) if total != 0 => break,
                            Err(error) => return Err(error.into()),
                        }
                    };
                    self.pipes.consume(&mut self.ram.borrow_mut(), iq, written);
                    total += written;
                    if written < read || self.pipes.is_packet_mode(iq) {
                        break;
                    }
                }
                if !is_mem
                    && !on_fat
                    && !on_ext2
                    && total > 0
                    && let Some(now) = now
                {
                    let _ = self.ram.borrow_mut().set_times(dst, [None, Some(now)], now);
                }
                if !is_mem {
                    if total != 0 {
                        self.notify_inode_by_slot(
                            out_slot,
                            logical,
                            super::inotify::IN_MODIFY,
                            false,
                        );
                    }
                    let new_pos = out_pos + total as u64;
                    if off_out == 0 {
                        self.files[out_slot]
                            .as_mut()
                            .expect("open description")
                            .offset = new_pos;
                    } else {
                        U::store(off_out, &new_pos.to_le_bytes())?;
                    }
                }
                Ok(total)
            }
            (None, None) => unreachable!(),
        }
    }

    // Offsets, locks and events stay on the logical open file. Only the
    // actual byte transfer uses the writable upper inode.
    fn transfer_target<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        inode: u32,
        now: Option<(i64, u32)>,
    ) -> Result<u32> {
        let real = if overlay::contains(inode) {
            self.overlay_copy_up_file(fs, inode, false, now)?
        } else {
            inode
        };
        if self.is_cgroup(real) {
            return Err(EINVAL);
        }
        self.check_tmpfs_writable(real)?;
        if real >= FIRST_INODE && self.ram.borrow().is_append(real) {
            return Err(-1);
        }
        if super::ext2::contains(real)
            && self
                .ext2_media()
                .and_then(|mut disk| self.ext2_mount.borrow().fs_flags(&mut disk, real))
                .unwrap_or(0)
                & ram::FS_APPEND_FL
                != 0
        {
            return Err(-1);
        }
        Ok(real)
    }

    fn copy_node_bytes<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: u32,
        range: Range<u64>,
        target: Object,
        write: u64,
    ) -> Result<u64> {
        let read = range.start;
        let target = match target {
            Object::Node(inode) => inode,
            Object::UnixSocket(id) => {
                // One bounded send per call. A short sendfile must not split a
                // datagram, and EOF must not enqueue a zero-length record.
                let mut buffer = [0; ram::BLOCK];
                let len = buffer.len().min((range.end - read) as usize);
                if len == 0 {
                    return Ok(0);
                }
                let count = self.read_node(fs, source, read, &mut buffer[..len])?;
                if count == 0 {
                    return Ok(0);
                }
                return self.unix_send_bytes(id, &buffer[..count]).map(|n| n as u64);
            }
            _ => return Err(EINVAL),
        };
        let now = U::realtime();
        let len = self.bounded_write::<U>(write, (range.end - read) as usize)?;
        let target = self.transfer_target(fs, target, now)?;
        let direct = if source >= FIRST_INODE && target >= FIRST_INODE && !self.is_cgroup(source) {
            self.ram
                .borrow_mut()
                .try_copy_range(source, read, target, write, len)?
        } else {
            None
        };
        let done = match direct {
            Some(count) => count as u64,
            None => self.copy_buffered(fs, source, read..read + len as u64, target, write, now)?,
        };
        if done == 0 {
            return Ok(0);
        }
        if target >= FIRST_INODE
            && let Some(now) = now
        {
            self.ram
                .borrow_mut()
                .set_times(target, [None, Some(now)], now)?;
        }
        Ok(done)
    }

    fn copy_buffered<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        source: u32,
        range: Range<u64>,
        target: u32,
        write: u64,
        now: Option<(i64, u32)>,
    ) -> Result<u64> {
        let read = range.start;
        let len = range.end - read;
        // Reuse the file I/O page. Only the prefix filled by read_node
        // is ever forwarded, even for an unaligned or short read.
        let mut buffer = self.io_scratch.borrow_mut();
        let on_fat = fat::contains(target);
        let on_ext2 = super::ext2::contains(target);
        let mut done = 0;
        while done < len {
            let offset = write + done;
            let room = ram::BLOCK - offset as usize % ram::BLOCK;
            let bytes = &mut buffer[..room.min((len - done) as usize)];
            let result = self
                .read_node(fs, source, read + done, bytes)
                .and_then(|count| {
                    if rtc::is_memory_device(target) {
                        Ok(count)
                    } else if on_fat {
                        self.mount.borrow_mut().write(
                            &mut self.fat_media()?,
                            target,
                            offset,
                            &bytes[..count],
                            now.map(|time| time.0),
                        )
                    } else if on_ext2 {
                        self.ext2_mount.borrow_mut().write_file(
                            &mut self.ext2_media()?,
                            target,
                            offset,
                            &bytes[..count],
                            now.map_or(0, |time| time.0),
                        )
                    } else {
                        self.ram.borrow_mut().write(target, offset, &bytes[..count])
                    }
                });
            match result {
                Ok(0) => break,
                Ok(count) => done += count as u64,
                Err(_) if done != 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }

    #[inline(never)]
    pub(super) fn tee(&mut self, [fd_in, fd_out, len, flags, _, _]: [usize; 6]) -> IoResult {
        const SPLICE_F_NONBLOCK: usize = 2;
        const EPIPE: isize = -32;
        let (_, in_file) = self.open_file(fd_in as u32 as usize)?;
        let (out_slot, out_file) = self.open_file(fd_out as u32 as usize)?;
        if in_file.flags & super::O_PATH != 0
            || out_file.flags & super::O_PATH != 0
            || in_file.flags & 3 == 1
            || out_file.flags & 3 == 0
        {
            return Err(EBADF.into());
        }
        let in_pipe = match in_file.object {
            Object::PipeRead(q) => Some(q),
            Object::Fifo(end) if end.access != 1 => Some(end.queue),
            _ => None,
        };
        let out_pipe = match out_file.object {
            Object::PipeWrite(q) => Some(q),
            Object::Fifo(end) if end.access != 0 => Some(end.queue),
            _ => None,
        };
        let (Some(iq), Some(oq)) = (in_pipe, out_pipe) else {
            return Err(EINVAL.into());
        };
        if iq == oq {
            return Err(EINVAL.into());
        }
        let want = len.min(MAX_RW_COUNT);
        if want == 0 {
            return Ok(0);
        }
        if !self.pipes.has_reader(oq) {
            return Err(EPIPE.into());
        }
        let nonblock = flags & SPLICE_F_NONBLOCK != 0;
        let in_nb = nonblock || in_file.flags & O_NONBLOCK != 0;
        let out_nb = nonblock || out_file.flags & O_NONBLOCK != 0;
        let queued = self.pipes.queued(iq);
        if queued == 0 {
            if !self.pipes.has_writer(iq) {
                return Ok(0);
            }
            return Err(if in_nb {
                EAGAIN.into()
            } else {
                IoError::WouldBlock
            });
        }
        let free = self.pipes.free_space(oq);
        if free == 0 {
            return Err(if out_nb {
                EAGAIN.into()
            } else {
                IoError::WouldBlock
            });
        }
        let todo = want.min(queued).min(free);
        let mut buf = [0u8; ram::BLOCK];
        let mut done = 0usize;
        while done < todo {
            let chunk = (todo - done).min(buf.len());
            let got = self
                .pipes
                .peek_at(&self.ram.borrow(), iq, done, &mut buf[..chunk]);
            if got == 0 {
                break;
            }
            let pushed =
                self.pipes
                    .push(&mut self.ram.borrow_mut(), oq, &buf[..got], out_nb, true)?;
            done += pushed;
            if pushed < got {
                break;
            }
        }
        if done != 0 {
            let _ = out_slot;
        }
        Ok(done)
    }

    #[inline(never)]
    pub(super) fn vmsplice<U: User>(
        &mut self,
        [fd, iov_ptr, nr_segs, flags, _, _]: [usize; 6],
    ) -> IoResult {
        const SPLICE_F_NONBLOCK: usize = 2;
        const EPIPE: isize = -32;
        const UIO_MAXIOV: usize = 1024;
        let (_, file) = self.open_file(fd as u32 as usize)?;
        if file.flags & super::O_PATH != 0 {
            return Err(EBADF.into());
        }
        let (queue, writing) = match file.object {
            Object::PipeWrite(q) => (q, true),
            Object::PipeRead(q) => (q, false),
            Object::Fifo(end) => (end.queue, end.access != 0),
            _ => return Err(EBADF.into()),
        };
        if nr_segs > UIO_MAXIOV {
            return Err(EINVAL.into());
        }
        if nr_segs == 0 {
            return Ok(0);
        }
        if writing && !self.pipes.has_reader(queue) {
            return Err(EPIPE.into());
        }
        let nonblock = (flags & SPLICE_F_NONBLOCK != 0) || (file.flags & O_NONBLOCK != 0);
        let mut total = 0usize;
        let mut buf = [0u8; ram::BLOCK];
        for i in 0..nr_segs {
            let mut raw = [0u8; 16];
            if let Err(err) = U::load(iov_ptr.wrapping_add(i * 16), &mut raw) {
                return if total != 0 {
                    Ok(total)
                } else {
                    Err(err.into())
                };
            }
            let base = usize::from_le_bytes(raw[..8].try_into().unwrap());
            let seg_len = usize::from_le_bytes(raw[8..16].try_into().unwrap());
            if seg_len == 0 {
                continue;
            }
            let remaining_cap = MAX_RW_COUNT.saturating_sub(total);
            if remaining_cap == 0 {
                break;
            }
            let mut seg_done = 0usize;
            let seg_target = seg_len.min(remaining_cap);
            while seg_done < seg_target {
                let step = (seg_target - seg_done).min(buf.len());
                if writing {
                    let free = self.pipes.free_space(queue);
                    if free == 0 {
                        if total != 0 {
                            return Ok(total);
                        }
                        if !self.pipes.has_reader(queue) {
                            return Err(EPIPE.into());
                        }
                        return Err(if nonblock {
                            EAGAIN.into()
                        } else {
                            IoError::WouldBlock
                        });
                    }
                    let want = step.min(free);
                    if let Err(err) = U::load(base.wrapping_add(seg_done), &mut buf[..want]) {
                        return if total != 0 {
                            Ok(total)
                        } else {
                            Err(err.into())
                        };
                    }
                    match self.pipes.push(
                        &mut self.ram.borrow_mut(),
                        queue,
                        &buf[..want],
                        nonblock,
                        true,
                    ) {
                        Ok(n) => {
                            total += n;
                            seg_done += n;
                            if n < want {
                                return Ok(total);
                            }
                        }
                        Err(err) => {
                            return if total != 0 { Ok(total) } else { Err(err) };
                        }
                    }
                } else {
                    let got =
                        match self
                            .pipes
                            .peek(&self.ram.borrow(), queue, &mut buf[..step], nonblock)
                        {
                            Ok(0) => return Ok(total),
                            Ok(n) => n,
                            Err(err) => return if total != 0 { Ok(total) } else { Err(err) },
                        };
                    if let Err(err) = U::store(base.wrapping_add(seg_done), &buf[..got]) {
                        return if total != 0 {
                            Ok(total)
                        } else {
                            Err(err.into())
                        };
                    }
                    self.pipes.consume(&mut self.ram.borrow_mut(), queue, got);
                    total += got;
                    seg_done += got;
                    if got < step {
                        return Ok(total);
                    }
                }
            }
        }
        Ok(total)
    }
}

// 空指针表示沿用打开描述中的当前位置。非空指针即使保存的数值为零，
// 也表示显式从文件开头复制，调用方要区分两种偏移的回写位置。
fn copy_offset<U: User>(pointer: usize, cursor: u64) -> Result<u64> {
    if pointer == 0 {
        return Ok(cursor);
    }
    let mut value = [0; 8];
    U::load(pointer, &mut value)?;
    Ok(u64::from_le_bytes(value))
}
