// SPDX-License-Identifier: GPL-3.0-only
//! File transfers through kernel buffers with independent descriptor positions.
use super::{
    EBADF, EINVAL, EISDIR, EROFS, Ext4, FIRST_INODE, FileState, MAX_RW_COUNT, O_APPEND, Object,
    ReadAt, Result, User, fat, ram, rtc,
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
        if input.flags & 3 == 1 || output.flags & 3 == 0 || output.flags & O_APPEND != 0 {
            return Err(EBADF);
        }
        let on_fat = fat::contains(source);
        if self.filesystem_id(source) != self.filesystem_id(target) {
            return Err(EXDEV);
        }
        if target < FIRST_INODE && !on_fat {
            return Err(EROFS);
        }

        let len = (len.min(MAX_RW_COUNT) as u64).min(source_meta.size.saturating_sub(read));
        if write + len > i64::MAX as u64 {
            return Err(EOVERFLOW);
        }
        if source == target && len != 0 && read < write + len && write < read + len {
            return Err(EINVAL);
        }

        let done = self.copy_node_bytes::<U, R>(fs, source, read..read + len, target, write)?;
        if done == 0 {
            return Ok(0);
        }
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
        if input.flags & 3 == 1 {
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
        let (Object::Node(source), Object::Node(target)) = (input.object, output.object) else {
            return Err(EINVAL);
        };
        // Discard bytes via the registered driver even when opened by an alias.
        let target = output
            .device
            .filter(|&device| rtc::is_memory_device(device))
            .unwrap_or(target);
        let metadata = self.metadata(fs, source)?;
        if !metadata.is_file() {
            return Err(EINVAL);
        }
        if !rtc::is_memory_device(target) {
            if !self.metadata(fs, target)?.is_file() {
                return Err(EINVAL);
            }
            if target < FIRST_INODE && !fat::contains(target) {
                return Err(EROFS);
            }
        }
        let len = (len.min(MAX_RW_COUNT) as u64).min(metadata.size.saturating_sub(position));
        let write = output.offset;
        let done =
            self.copy_node_bytes::<U, R>(fs, source, position..position + len, target, write)?;
        if offset == 0 {
            self.files[input_slot]
                .as_mut()
                .expect("open description")
                .offset = position + done;
        }
        if !rtc::is_memory_device(target) {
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

    fn copy_node_bytes<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        source: u32,
        range: Range<u64>,
        target: u32,
        write: u64,
    ) -> Result<u64> {
        self.check_tmpfs_writable(target)?;
        let read = range.start;
        let len = range.end - read;
        let on_fat = fat::contains(target);
        let now = U::realtime();
        let mut buffer = [0; ram::BLOCK];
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
                        self.mount.get_mut().write(
                            fs.storage(),
                            target,
                            offset,
                            &bytes[..count],
                            now.map(|time| time.0),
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
}

fn copy_offset<U: User>(pointer: usize, cursor: u64) -> Result<u64> {
    if pointer == 0 {
        return Ok(cursor);
    }
    let mut value = [0; 8];
    U::load(pointer, &mut value)?;
    Ok(u64::from_le_bytes(value))
}
