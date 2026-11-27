// SPDX-License-Identifier: GPL-3.0-only
//! Filesystem and Linux fd operations shared by the single-process suite runners.
use super::ext4::{self, Ext4, Metadata, ReadAt};

type Result<T> = core::result::Result<T, isize>;

const ENOENT: isize = -2;
const EIO: isize = -5;
const EBADF: isize = -9;
const EFAULT: isize = -14;
const EEXIST: isize = -17;
const ENOTDIR: isize = -20;
const EISDIR: isize = -21;
const EINVAL: isize = -22;
const EMFILE: isize = -24;
const ESPIPE: isize = -29;
const EROFS: isize = -30;
const ERANGE: isize = -34;
const ENAMETOOLONG: isize = -36;
const ELOOP: isize = -40;
const ENOSYS: isize = -38;

const AT_FDCWD: isize = -100;
const O_CREAT: usize = 0o100;
const O_EXCL: usize = 0o200;
const O_TRUNC: usize = 0o1000;
const O_APPEND: usize = 0o2000;
const O_NONBLOCK: usize = 0o4000;
const O_DIRECTORY: usize = 0o200000;
const O_NOFOLLOW: usize = 0o400000;
const O_CLOEXEC: usize = 0o2000000;
const O_LARGEFILE: usize = 0o100000;
const MAX_FDS: usize = 128;
const MAX_PATH: usize = 4096;
const IO_BYTES: usize = 4096;

pub(crate) trait User {
    fn check(address: usize, len: usize, write: bool) -> bool;
    fn load(address: usize, output: &mut [u8]) -> Result<()>;
    fn store(address: usize, input: &[u8]) -> Result<()>;
    fn path(address: usize, output: &mut [u8]) -> Result<&str>;
    fn console_write(bytes: &[u8]);
}

#[derive(Clone, Copy)]
enum Object {
    Stdin,
    Console,
    Disk(Metadata),
}

#[derive(Clone, Copy)]
struct OpenFile {
    object: Object,
    flags: usize,
    offset: u64,
    references: usize,
}

#[derive(Clone, Copy)]
struct Fd {
    slot: usize,
    cloexec: bool,
}

pub(crate) struct FileState {
    cwd: u32,
    descriptors: [Option<Fd>; MAX_FDS],
    files: [Option<OpenFile>; MAX_FDS],
}

impl FileState {
    pub(crate) const fn new() -> Self {
        Self {
            cwd: ext4::ROOT,
            descriptors: [None; MAX_FDS],
            files: [None; MAX_FDS],
        }
    }

    pub(crate) fn reset(&mut self, cwd: u32) {
        self.cwd = cwd;
        self.descriptors.fill(None);
        self.files.fill(None);
        for (fd, object) in [Object::Stdin, Object::Console, Object::Console]
            .into_iter()
            .enumerate()
        {
            self.install(fd, object, usize::from(fd != 0));
        }
    }

    pub(crate) fn handles(id: usize) -> bool {
        matches!(id, 17 | 23..=25 | 34 | 35 | 49 | 56 | 57 | 61..=68 | 79 | 80 | 291)
    }

    pub(crate) fn syscall<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        id: usize,
        args: [usize; 6],
    ) -> isize {
        let [a, b, c, d, e, _] = args;
        let result = match id {
            17 => self.getcwd::<U, R>(fs, a, b),
            23 => self.dup(a, None, 0, false),
            24 if c & !O_CLOEXEC == 0 && a != b => self.dup(a, Some(b), 0, c != 0),
            24 => Err(EINVAL),
            25 => self.fcntl(a, b, c),
            34 | 35 => Err(EROFS),
            49 => self.chdir::<U, R>(fs, a),
            56 => self.open::<U, R>(fs, a, b, c),
            57 => self.close(a).map(|()| 0),
            61 => self.getdents::<U, R>(fs, a, b, c),
            62 => self.seek(a, b as i64, c),
            63 | 64 | 67 | 68 => self.io::<U, R>(
                fs,
                a,
                b,
                c,
                id == 64 || id == 68,
                (id >= 67).then_some(d as i64),
            ),
            65 | 66 => self.vector::<U, R>(fs, a, b, c, id == 66),
            79 => self.stat_at::<U, R>(fs, a, b, c, d),
            80 => self.stat_fd::<U>(a, b),
            291 if d & 0x8000_0000 == 0 => self
                .metadata_at::<U, R>(fs, a, b, c)
                .and_then(|meta| write_statx::<U>(e, meta)),
            291 => Err(EINVAL),
            _ => Err(ENOSYS),
        };
        match result {
            Ok(value) => value as isize,
            Err(errno) => errno,
        }
    }

    fn fd(&self, fd: usize) -> Result<Fd> {
        self.descriptors.get(fd).copied().flatten().ok_or(EBADF)
    }

    fn open_file(&self, fd: usize) -> Result<(usize, OpenFile)> {
        let slot = self.fd(fd)?.slot;
        Ok((slot, self.files[slot].expect("open description")))
    }

    fn next_fd(&self, minimum: usize) -> Result<usize> {
        (minimum..MAX_FDS)
            .find(|&fd| self.descriptors[fd].is_none())
            .ok_or(EMFILE)
    }

    fn install(&mut self, fd: usize, object: Object, flags: usize) {
        let slot = self
            .files
            .iter()
            .position(Option::is_none)
            .expect("free description");
        self.files[slot] = Some(OpenFile {
            object,
            flags: flags & !O_CLOEXEC,
            offset: 0,
            references: 1,
        });
        self.descriptors[fd] = Some(Fd {
            slot,
            cloexec: flags & O_CLOEXEC != 0,
        });
    }

    fn close(&mut self, fd: usize) -> Result<()> {
        let slot = self.fd(fd)?.slot;
        self.descriptors[fd] = None;
        let file = self.files[slot].as_mut().expect("open description");
        file.references -= 1;
        if file.references == 0 {
            self.files[slot] = None;
        }
        Ok(())
    }

    fn dup(
        &mut self,
        fd: usize,
        exact: Option<usize>,
        minimum: usize,
        cloexec: bool,
    ) -> Result<usize> {
        let slot = self.fd(fd)?.slot;
        let target = if let Some(target) = exact {
            if target >= MAX_FDS {
                return Err(EBADF);
            }
            if self.descriptors[target].is_some() {
                self.close(target)?;
            }
            target
        } else {
            self.next_fd(minimum)?
        };
        self.files[slot]
            .as_mut()
            .expect("open description")
            .references += 1;
        self.descriptors[target] = Some(Fd { slot, cloexec });
        Ok(target)
    }

    fn fcntl(&mut self, fd: usize, command: usize, arg: usize) -> Result<usize> {
        let descriptor = self.fd(fd)?;
        let file = self.files[descriptor.slot]
            .as_mut()
            .expect("open description");
        match command {
            0 | 1030 if arg < MAX_FDS => self.dup(fd, None, arg, command == 1030),
            1 => Ok(usize::from(descriptor.cloexec)),
            2 => {
                self.descriptors[fd] = Some(Fd {
                    cloexec: arg & 1 != 0,
                    ..descriptor
                });
                Ok(0)
            }
            3 => Ok(file.flags),
            4 => {
                let mask = O_APPEND | O_NONBLOCK;
                file.flags = (file.flags & !mask) | (arg & mask);
                Ok(0)
            }
            _ => Err(EINVAL),
        }
    }

    fn base(&self, fd: usize, path: &str) -> Result<u32> {
        if path.starts_with('/') {
            return Ok(ext4::ROOT);
        }
        if fd as isize == AT_FDCWD {
            return Ok(self.cwd);
        }
        match self.open_file(fd)?.1.object {
            Object::Disk(meta) if meta.is_directory() => Ok(meta.inode),
            _ => Err(ENOTDIR),
        }
    }

    fn open<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        dirfd: usize,
        pointer: usize,
        flags: usize,
    ) -> Result<usize> {
        let known = 3
            | O_CREAT
            | O_EXCL
            | O_TRUNC
            | O_APPEND
            | O_NONBLOCK
            | O_DIRECTORY
            | O_NOFOLLOW
            | O_CLOEXEC
            | O_LARGEFILE;
        if flags & !known != 0 || flags & 3 == 3 {
            return Err(EINVAL);
        }
        let mut path = [0; MAX_PATH];
        let path = U::path(pointer, &mut path)?;
        let base = self.base(dirfd, path)?;
        let exclusive = flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
        let follow = flags & O_NOFOLLOW == 0 && !exclusive;
        let result = fs.resolve(base, path, follow);
        let file = match result {
            Ok(_) if exclusive => return Err(EEXIST),
            Ok(file) => file,
            Err(ext4::Error::NotFound) if flags & O_CREAT != 0 => return Err(EROFS),
            Err(error) => return Err(errno(error)),
        };
        if file.is_symlink() {
            return Err(ELOOP);
        }
        if flags & O_DIRECTORY != 0 && !file.is_directory() {
            return Err(ENOTDIR);
        }
        if file.is_directory() && flags & (3 | O_TRUNC) != 0 {
            return Err(EISDIR);
        }
        if flags & (3 | O_TRUNC) != 0 {
            return Err(EROFS);
        }
        if !file.is_file() && !file.is_directory() {
            return Err(EINVAL);
        }
        let fd = self.next_fd(0)?;
        self.install(
            fd,
            Object::Disk(file),
            flags & !(O_CREAT | O_EXCL | O_TRUNC),
        );
        Ok(fd)
    }

    fn chdir<U: User, R: ReadAt>(&mut self, fs: &mut Ext4<'_, R>, ptr: usize) -> Result<usize> {
        let mut path = [0; MAX_PATH];
        let path = U::path(ptr, &mut path)?;
        let meta = fs.resolve(self.cwd, path, true).map_err(errno)?;
        if !meta.is_directory() {
            return Err(ENOTDIR);
        }
        self.cwd = meta.inode;
        Ok(0)
    }

    fn getcwd<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        ptr: usize,
        capacity: usize,
    ) -> Result<usize> {
        let mut result = [0; MAX_PATH];
        let mut cursor = result.len() - 1;
        let mut directory = self.cwd;
        while directory != ext4::ROOT {
            let parent = fs.resolve(directory, "..", true).map_err(errno)?.inode;
            let mut found = false;
            let mut overflow = false;
            fs.read_directory(parent, 0, |entry| {
                if entry.inode != directory || matches!(entry.name, b"." | b"..") {
                    return true;
                }
                if entry.name.len() >= cursor {
                    overflow = true;
                    return false;
                }
                cursor -= entry.name.len();
                result[cursor..cursor + entry.name.len()].copy_from_slice(entry.name);
                cursor -= 1;
                result[cursor] = b'/';
                found = true;
                false
            })
            .map_err(errno)?;
            if overflow {
                return Err(ENAMETOOLONG);
            }
            if !found || parent == directory {
                return Err(ENOENT);
            }
            directory = parent;
        }
        if cursor == result.len() - 1 {
            cursor -= 1;
            result[cursor] = b'/';
        }
        let bytes = &result[cursor..];
        if bytes.len() > capacity {
            return Err(ERANGE);
        }
        U::store(ptr, bytes)?;
        Ok(bytes.len())
    }

    fn seek(&mut self, fd: usize, delta: i64, whence: usize) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        let Object::Disk(meta) = file.object else {
            return Err(ESPIPE);
        };
        if meta.is_directory() && !(whence == 0 && delta == 0) && !(whence == 1 && delta == 0) {
            return Err(EINVAL);
        }
        let base = match whence {
            0 => 0,
            1 => file.offset,
            2 => meta.size,
            _ => return Err(EINVAL),
        };
        let offset = base
            .checked_add_signed(delta)
            .filter(|&value| value <= i64::MAX as u64)
            .ok_or(EINVAL)?;
        self.files[slot].as_mut().expect("open description").offset = offset;
        Ok(offset as usize)
    }

    #[allow(clippy::too_many_arguments)]
    fn io<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        len: usize,
        write: bool,
        offset: Option<i64>,
    ) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        if (write && file.flags & 3 == 0) || (!write && file.flags & 3 == 1) {
            return Err(EBADF);
        }
        let position = match offset {
            Some(value) if value < 0 => return Err(EINVAL),
            Some(value) => value as u64,
            None => file.offset,
        };
        let mut buffer = [0; IO_BYTES];
        let len = len.min(buffer.len());
        let bytes = &mut buffer[..len];
        let count = match file.object {
            Object::Stdin if offset.is_none() => 0, // Suite stdin is attached to /dev/null.
            Object::Console if offset.is_none() => {
                U::load(ptr, bytes)?;
                U::console_write(bytes);
                len
            }
            Object::Stdin | Object::Console => return Err(ESPIPE),
            Object::Disk(meta) if meta.is_directory() => return Err(EISDIR),
            Object::Disk(_) if write => return Err(EROFS),
            Object::Disk(meta) => {
                let count = fs
                    .read_file_at(meta.inode, position, bytes)
                    .map_err(errno)?;
                U::store(ptr, &bytes[..count])?;
                count
            }
        };
        if offset.is_none() {
            self.files[slot].as_mut().expect("open description").offset = position + count as u64;
        }
        Ok(count)
    }

    fn vector<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        vectors: usize,
        write: bool,
    ) -> Result<usize> {
        self.fd(fd)?;
        if vectors > 1024 {
            return Err(EINVAL);
        }
        if !U::check(ptr, vectors * 16, false) {
            return Err(EFAULT);
        }
        let mut total = 0;
        for index in 0..vectors {
            let mut entry = [0; 16];
            U::load(ptr + index * 16, &mut entry)?;
            let base = usize::from_le_bytes(entry[..8].try_into().unwrap());
            let len = usize::from_le_bytes(entry[8..].try_into().unwrap());
            if len == 0 {
                continue;
            }
            match self.io::<U, R>(fs, fd, base, len, write, None) {
                Ok(count) => {
                    total += count;
                    if count < len {
                        break;
                    }
                }
                Err(_) if total != 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(total)
    }

    fn getdents<U: User, R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        ptr: usize,
        capacity: usize,
    ) -> Result<usize> {
        let (slot, file) = self.open_file(fd)?;
        let Object::Disk(meta) = file.object else {
            return Err(ENOTDIR);
        };
        if !meta.is_directory() {
            return Err(ENOTDIR);
        }
        let mut buffer = [0; IO_BYTES];
        let capacity = capacity.min(buffer.len());
        let mut used = 0;
        let mut full = false;
        let next = fs
            .read_directory(meta.inode, file.offset, |entry| {
                let length = (19 + entry.name.len() + 1).next_multiple_of(8);
                if length > capacity - used {
                    full = true;
                    return false;
                }
                let record = &mut buffer[used..used + length];
                record[..8].copy_from_slice(&u64::from(entry.inode).to_le_bytes());
                record[8..16].copy_from_slice(&entry.next.to_le_bytes());
                record[16..18].copy_from_slice(&(length as u16).to_le_bytes());
                record[18] = [0, 8, 4, 2, 6, 1, 12, 10][usize::from(entry.kind)];
                record[19..19 + entry.name.len()].copy_from_slice(entry.name);
                used += length;
                true
            })
            .map_err(errno)?;
        if full && used == 0 {
            return Err(EINVAL);
        }
        U::store(ptr, &buffer[..used])?;
        self.files[slot].as_mut().expect("open description").offset = next;
        Ok(used)
    }

    fn fd_metadata(&self, fd: usize) -> Result<Metadata> {
        let (_, file) = self.open_file(fd)?;
        let Object::Disk(meta) = file.object else {
            return Err(EBADF);
        };
        Ok(meta)
    }

    fn stat_fd<U: User>(&self, fd: usize, ptr: usize) -> Result<usize> {
        write_stat::<U>(ptr, self.fd_metadata(fd)?)
    }

    fn stat_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        ptr: usize,
        flags: usize,
    ) -> Result<usize> {
        write_stat::<U>(ptr, self.metadata_at::<U, R>(fs, fd, path, flags)?)
    }

    fn metadata_at<U: User, R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        fd: usize,
        path: usize,
        flags: usize,
    ) -> Result<Metadata> {
        const NOFOLLOW: usize = 0x100;
        const EMPTY_PATH: usize = 0x1000;
        const NO_AUTOMOUNT: usize = 0x800;
        const SYNC_TYPE: usize = 0x6000;
        if flags & !(NOFOLLOW | EMPTY_PATH | NO_AUTOMOUNT | SYNC_TYPE) != 0
            || flags & SYNC_TYPE == SYNC_TYPE
        {
            return Err(EINVAL);
        }
        let mut buffer = [0; MAX_PATH];
        let path = U::path(path, &mut buffer)?;
        if path.is_empty() {
            if flags & EMPTY_PATH == 0 {
                return Err(ENOENT);
            }
            if fd as isize == AT_FDCWD {
                return fs.metadata(self.cwd).map_err(errno);
            }
            return self.fd_metadata(fd);
        }
        let base = self.base(fd, path)?;
        fs.resolve(base, path, flags & NOFOLLOW == 0).map_err(errno)
    }
}

fn write_stat<U: User>(ptr: usize, meta: Metadata) -> Result<usize> {
    let mut bytes = [0; 128];
    // Linux asm-generic 64-bit struct stat. Pads and unsupported device fields are zero.
    for (offset, value) in [
        (8, meta.inode as u64),
        (48, meta.size),
        (64, meta.blocks),
        (72, meta.atime.0 as u64),
        (80, meta.atime.1 as u64),
        (88, meta.mtime.0 as u64),
        (96, meta.mtime.1 as u64),
        (104, meta.ctime.0 as u64),
        (112, meta.ctime.1 as u64),
    ] {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, value) in [
        (16, u32::from(meta.mode)),
        (20, u32::from(meta.links)),
        (24, meta.uid),
        (28, meta.gid),
        (56, 4096u32),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    U::store(ptr, &bytes)?;
    Ok(0)
}

fn write_statx<U: User>(ptr: usize, meta: Metadata) -> Result<usize> {
    let mut bytes = [0; 256];
    // Linux statx reports which fields are available, including basic timestamps.
    for (offset, value) in [
        (0, 0x07ffu32),
        (4, 4096),
        (16, u32::from(meta.links)),
        (20, meta.uid),
        (24, meta.gid),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[28..30].copy_from_slice(&meta.mode.to_le_bytes());
    for (offset, value) in [
        (32, u64::from(meta.inode)),
        (40, meta.size),
        (48, meta.blocks),
    ] {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, (seconds, nanos)) in [(64, meta.atime), (96, meta.ctime), (112, meta.mtime)] {
        bytes[offset..offset + 8].copy_from_slice(&seconds.to_le_bytes());
        bytes[offset + 8..offset + 12].copy_from_slice(&nanos.to_le_bytes());
    }
    U::store(ptr, &bytes)?;
    Ok(0)
}

fn errno(error: ext4::Error) -> isize {
    match error {
        ext4::Error::NotFound => ENOENT,
        ext4::Error::NotDirectory => ENOTDIR,
        ext4::Error::NotRegularFile => EISDIR,
        ext4::Error::InvalidPath => EINVAL,
        ext4::Error::SymlinkLoop => ELOOP,
        _ => EIO,
    }
}
