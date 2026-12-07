// SPDX-License-Identifier: GPL-3.0-only
//! File-to-file copies within a mounted filesystem.
use super::{
    EBADF, EINVAL, EISDIR, EROFS, Ext4, FIRST_INODE, FileState, MAX_RW_COUNT, O_APPEND, Object,
    ReadAt, Result, User, fat, ram,
};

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
        if on_fat != fat::contains(target) {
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

        if len == 0 {
            return Ok(0);
        }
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
                    if on_fat {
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
        if !on_fat && let Some(now) = now {
            self.ram
                .borrow_mut()
                .set_times(target, [None, Some(now)], now)?;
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
}

fn copy_offset<U: User>(pointer: usize, cursor: u64) -> Result<u64> {
    if pointer == 0 {
        return Ok(cursor);
    }
    let mut value = [0; 8];
    U::load(pointer, &mut value)?;
    Ok(u64::from_le_bytes(value))
}
