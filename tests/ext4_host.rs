//! Synthetic layouts test parser failure boundaries independently of QEMU.
#[macro_export]
macro_rules! println {
    ($($args:tt)*) => { std::println!($($args)*) };
}
#[path = "../os/src/disk/ext4.rs"]
mod ext4;
use ext4::{Error, Ext4, ReadAt};

struct Image(Vec<u8>);
impl ReadAt for Image {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let end = start.checked_add(out.len()).ok_or(Error::Io)?;
        out.copy_from_slice(self.0.get(start..end).ok_or(Error::Io)?);
        Ok(())
    }
}
fn put16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn sample() -> Image {
    let mut data = vec![0; 16 * 4096];
    let sb = &mut data[1024..2048];
    for (offset, value) in [
        (0, 8),
        (4, 16),
        (0x18, 2),
        (0x20, 16),
        (0x28, 8),
        (0x4c, 1),
        (0x60, 0x42),
    ] {
        put32(sb, offset, value);
    }
    for (offset, value) in [(0x38, 0xef53), (0x3a, 1), (0x58, 256)] {
        put16(sb, offset, value);
    }
    put32(&mut data, 4096 + 8, 2); // Group 0 inode table.
    for (number, mode, size, block, length) in [(2, 0x4000, 4096, 3, 1), (3, 0x8000, 5000, 4, 2)] {
        let inode = &mut data[8192 + (number - 1) * 256..8192 + number * 256];
        put16(inode, 0, mode);
        put32(inode, 4, size);
        put32(inode, 0x20, 0x80000);
        put16(inode, 0x28, 0xf30a);
        put16(inode, 0x2a, 1);
        put16(inode, 0x2c, 4);
        put16(inode, 0x38, length);
        put32(inode, 0x3c, block);
    }
    put32(&mut data, 3 * 4096, 3);
    put16(&mut data, 3 * 4096 + 4, 4096);
    data[3 * 4096 + 6] = 4;
    data[3 * 4096 + 7] = 1;
    data[3 * 4096 + 8..3 * 4096 + 12].copy_from_slice(b"file");
    for i in 0..5000 {
        data[4 * 4096 + i] = (i % 251) as u8;
    }
    Image(data)
}

#[test]
fn reads_multiple_blocks_and_stops_at_eof() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut bytes = [0xa5; 6000];
    assert_eq!(fs.read_file("/file", &mut bytes), Ok((3, 5000)));
    for (i, byte) in bytes[..5000].iter().enumerate() {
        assert_eq!(*byte, (i % 251) as u8);
    }
    assert!(bytes[5000..].iter().all(|byte| *byte == 0xa5));
}

#[test]
fn path_and_buffer_errors_are_distinct() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut bytes = [0; 6000];
    assert_eq!(fs.read_file("/missing", &mut bytes), Err(Error::NotFound));
    assert_eq!(
        fs.read_file("/file/child", &mut bytes),
        Err(Error::NotDirectory)
    );
    assert_eq!(
        fs.read_file("/file", &mut bytes[..100]),
        Err(Error::BufferTooSmall)
    );
    for path in ["relative", "/../file", "/./file", "//file", "/file/"] {
        assert_eq!(fs.read_file(path, &mut bytes), Err(Error::InvalidPath));
    }
}

#[test]
fn rejects_recovery_unsupported_features_and_bad_checksum() {
    for (offset, value, expected) in [
        (0x60, 0x46, Error::DirtyFilesystem),
        (0x60, 0x1042, Error::UnsupportedFeatures),
        (0x64, 0x400, Error::Checksum),
    ] {
        let mut image = sample();
        put32(&mut image.0, 1024 + offset, value);
        assert!(matches!(Ext4::open(&mut image), Err(error) if error == expected));
    }
}

#[test]
fn rejects_bad_directory_and_extent_bounds() {
    for bad_directory in [true, false] {
        let mut image = sample();
        if bad_directory {
            put16(&mut image.0, 3 * 4096 + 4, 0);
        } else {
            put32(&mut image.0, 8192 + 2 * 256 + 0x3c, 16);
        }
        let mut fs = Ext4::open(&mut image).unwrap();
        assert_eq!(
            fs.read_file("/file", &mut [0; 6000]),
            Err(Error::CorruptMetadata)
        );
    }
}

#[test]
fn range_reads_across_a_block_and_reports_eof() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let file = fs.resolve(ext4::ROOT, "file", true).unwrap();
    assert!(file.is_file());
    assert_eq!(file.size, 5000);
    let mut out = [0; 32];
    assert_eq!(fs.read_file_at(file.inode, 4090, &mut out), Ok(32));
    for (i, byte) in out.iter().enumerate() {
        assert_eq!(*byte, ((4090 + i) % 251) as u8);
    }
    assert_eq!(fs.read_file_at(file.inode, 4999, &mut out), Ok(1));
    assert_eq!(fs.read_file_at(file.inode, u64::MAX, &mut out), Ok(0));
}

#[test]
fn external_extent_node_and_sparse_file() {
    let mut image = sample();
    let root = &mut image.0[8192 + 2 * 256 + 0x28..][..60];
    put16(root, 6, 1);
    put32(root, 16, 6);
    put32(root, 20, 0);
    let leaf = &mut image.0[6 * 4096..][..4096];
    put16(leaf, 0, 0xf30a);
    put16(leaf, 2, 1);
    put16(leaf, 4, 340);
    put32(leaf, 12, 1);
    put16(leaf, 16, 1);
    put32(leaf, 20, 5);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut out = [0xff; 32];
    assert_eq!(fs.read_file_at(3, 4090, &mut out), Ok(32));
    assert_eq!(&out[..6], &[0; 6]);
    assert_eq!(out[6], (4096 % 251) as u8);
}

#[test]
fn directory_cursor_and_fast_symlink() {
    let mut image = sample();
    let dir = &mut image.0[3 * 4096..][..4096];
    put16(dir, 4, 12);
    put32(dir, 12, 4);
    put16(dir, 16, 4084);
    dir[18..24].copy_from_slice(b"\x04\x07link");
    let link = &mut image.0[8192 + 3 * 256..][..256];
    put16(link, 0, 0xa1ff);
    put32(link, 4, 4);
    link[0x28..0x2c].copy_from_slice(b"file");
    let mut fs = Ext4::open(&mut image).unwrap();
    assert!(fs.resolve(2, "link", false).unwrap().is_symlink());
    assert_eq!(fs.resolve(2, "link", true).unwrap().inode, 3);
    assert_eq!(fs.resolve(2, "link/", true), Err(Error::NotDirectory));
    let mut names = vec![];
    let cursor = fs
        .read_directory(2, 0, |entry| {
            if entry.name == b"link" {
                return false;
            }
            names.push((entry.name.to_vec(), entry.next, entry.kind, entry.inode));
            true
        })
        .unwrap();
    assert_eq!(names, vec![(b"file".to_vec(), 12, 1, 3)]);
    assert_eq!(
        fs.read_directory(2, cursor, |entry| {
            assert_eq!(entry.name, b"link");
            true
        }),
        Ok(4096)
    );
}

#[path = "../os/src/disk/vfs.rs"]
mod vfs;

thread_local! {
    static USER: std::cell::RefCell<[u8; 1024]> = const { std::cell::RefCell::new([0; 1024]) };
}

struct HostUser;

static mut FILE_PAGES: vfs::FilePages = vfs::FilePages::new();
// SAFETY: this pool is transferred only to FILES. All tests serialize file
// operations and direct accesses to pinned pages through this mutex.
static FILES: std::sync::Mutex<vfs::FileState> =
    std::sync::Mutex::new(vfs::FileState::new(unsafe {
        &mut *core::ptr::addr_of_mut!(FILE_PAGES)
    }));

impl vfs::User for HostUser {
    fn check(address: usize, len: usize, _write: bool) -> bool {
        address.checked_add(len).is_some_and(|end| end <= 1024)
    }

    fn load(address: usize, out: &mut [u8]) -> Result<(), isize> {
        if !Self::check(address, out.len(), false) {
            return Err(-14);
        }
        USER.with_borrow(|user| out.copy_from_slice(&user[address..address + out.len()]));
        Ok(())
    }

    fn store(address: usize, data: &[u8]) -> Result<(), isize> {
        if !Self::check(address, data.len(), true) {
            return Err(-14);
        }
        USER.with_borrow_mut(|user| user[address..address + data.len()].copy_from_slice(data));
        Ok(())
    }

    fn path(address: usize, out: &mut [u8]) -> Result<&str, isize> {
        let len = USER.with_borrow(|user| {
            let rest = user.get(address..).ok_or(-14isize)?;
            let len = rest.iter().position(|byte| *byte == 0).ok_or(-36isize)?;
            out.get_mut(..len)
                .ok_or(-36isize)?
                .copy_from_slice(&rest[..len]);
            Ok::<_, isize>(len)
        })?;
        core::str::from_utf8(&out[..len]).map_err(|_| -22)
    }

    fn console_write(_: &[u8]) {}
}

#[test]
fn shared_file_pages_alias_syscalls_and_outlive_unlink_and_close() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(2);
    let cwd = -100isize as usize;
    HostUser::store(0, b"mapped\0").unwrap();
    HostUser::store(16, b"abc").unwrap();
    let open = [cwd, 0, 0o102, 0o600, 0, 0];
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open), 3);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 3, 0, 0, 0]),
        3
    );
    let first = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    let alias = files.map_file_page(&mut fs, 3, 0, false).unwrap();
    assert_eq!(first.address() % 4096, 0);
    assert_eq!(first.address(), alias.address());
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]),
        3
    );
    let page = first.address() as *mut u8;
    // SAFETY: these independent pins keep this page live under the test mutex.
    unsafe {
        assert_eq!(page.add(1).read(), b'b');
        assert_eq!(page.add(3).read(), 0);
        page.add(1).write(b'Z');
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [3, 24, 3, 0, 0, 0]),
        3
    );
    USER.with_borrow(|user| assert_eq!(&user[24..27], b"aZc"));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 68, [3, 16, 1, 2, 0, 0]),
        1
    );
    assert_eq!(unsafe { page.add(2).read() }, b'a');
    // A write to mapping padding cannot silently extend the file or populate
    // a gap subsequently created through ftruncate/pwrite.
    unsafe { page.add(3).write(77) };
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 46, [3, 4, 0, 0, 0, 0]),
        0
    );
    assert_eq!(unsafe { page.add(3).read() }, 0);
    unsafe { page.add(4).write(77) };
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 68, [3, 16, 1, 5, 0, 0]),
        1
    );
    assert_eq!(unsafe { page.add(4).read() }, 0);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 46, [3, 0, 0, 0, 0, 0]),
        -16
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 35, [cwd, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open), 3);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 3, 0, 0, 0]),
        3
    );
    let new_file = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    assert_ne!(new_file.address(), first.address());
    files.retain_file_page(first);
    files.release_file_page(first);
    files.release_file_page(alias);
    assert_eq!(unsafe { page.add(1).read() }, b'Z');
    files.release_file_page(first);
    files.release_file_page(new_file);
}

#[test]
fn mapped_disk_pages_check_access_keep_offsets_and_zero_pad_eof() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(2);
    HostUser::store(0, b"file\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [-100isize as usize, 0, 0, 0, 0, 0]),
        3
    );
    assert_eq!(files.map_file_page(&mut fs, 3, 0, true).unwrap_err(), -13);
    assert_eq!(files.map_file_page(&mut fs, 42, 0, false).unwrap_err(), -9);
    assert_eq!(files.map_file_page(&mut fs, 1, 0, false).unwrap_err(), -19);
    assert_eq!(files.map_file_page(&mut fs, 3, 8, false).unwrap_err(), -22);
    assert_eq!(
        files.map_file_page(&mut fs, 3, 8192, false).unwrap_err(),
        -6
    );
    let tail = files.map_file_page(&mut fs, 3, 4096, false).unwrap();
    let second = files.map_file_page(&mut fs, 3, 4096, false).unwrap();
    assert_eq!(tail.address(), second.address());
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]),
        0
    );
    files.release_file_page(second);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    // SAFETY: this read-only pointer remains pinned even though fd 3 is closed.
    unsafe {
        let p = tail.address() as *const u8;
        assert_eq!(p.read(), (4096 % 251) as u8);
        assert_eq!(p.add(903).read(), (4999 % 251) as u8);
        assert_eq!(p.add(904).read(), 0);
        assert_eq!(p.add(4095).read(), 0);
    }
    files.release_file_page(tail);
}

#[test]
fn fork_inherits_offsets_but_keeps_separate_fd_tables() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(2);
    files.select_process(2).unwrap();
    HostUser::store(0, b"file\0").unwrap();
    let cwd = -100isize as usize;
    let fd = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert_eq!(fd, 3);
    files.fork_process(2, 3).unwrap();
    files.select_process(3).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [3, 64, 1, 0, 0, 0]),
        1
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    files.exit_process(3);
    files.select_process(2).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]),
        1
    );
    assert!(files.select_process(3).is_err());
    files.exit_process(2);
}

#[test]
fn exec_reads_complete_images_from_cwd_and_preserves_state_on_failure() {
    use vfs::User;
    let mut image = sample();
    // Mark inode 3 executable on this otherwise read-only test disk.
    put16(&mut image.0, 8192 + 2 * 256, 0o100755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(2);
    let cwd = -100isize as usize;
    HostUser::store(0, b"dir\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]),
        0
    );
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 49, [0; 6]), 0);
    HostUser::store(0, b"program\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o2000102, 0o755, 0, 0]),
        3
    );
    HostUser::store(16, b"test payload").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 12, 0, 0, 0]),
        12
    );
    let mut out = [0xa5; 12];
    assert_eq!(
        files.read_exec(&mut fs, "program", &mut out[..11]),
        Err(-27)
    );
    assert_eq!(files.read_exec(&mut fs, "missing", &mut out), Err(-2));
    assert_eq!(files.read_exec(&mut fs, ".", &mut out), Err(-13));
    assert_eq!(
        files.read_exec(&mut fs, &"a".repeat(4097), &mut out),
        Err(-36)
    );
    assert_eq!(out, [0xa5; 12]);
    assert_eq!(files.read_exec(&mut fs, "program", &mut out), Ok(12));
    assert_eq!(&out, b"test payload");
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]),
        12
    );
    HostUser::store(0, b"data\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]),
        4
    );
    assert_eq!(files.read_exec(&mut fs, "data", &mut out), Err(-13));
    let mut disk_image = [0xa5; 5001];
    assert_eq!(files.read_exec(&mut fs, "/file", &mut disk_image), Ok(5000));
    assert!(
        disk_image[..5000]
            .iter()
            .enumerate()
            .all(|(i, &b)| b == (i % 251) as u8)
    );
    assert_eq!(disk_image[5000], 0xa5);
    // Losing an executable or rejecting its image must leave CLOEXEC intact.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [3, 1, 0, 0, 0, 0]),
        1
    );
}

#[test]
fn successful_exec_closes_only_the_callers_flagged_descriptors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(2);
    files.select_process(2).unwrap();
    HostUser::store(0, b"file\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [-100isize as usize, 0, 0, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 9, 0o2000000, 0, 0, 0]),
        9
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 7, 0, 0, 0, 0]),
        7
    );
    files.fork_process(2, 3).unwrap();
    files.select_process(3).unwrap();
    files.close_on_exec();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [9, 1, 0, 0, 0, 0]),
        -9
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]),
        7
    );
    files.select_process(2).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [9, 1, 0, 0, 0, 0]),
        1
    );
}

#[test]
fn dup_retains_shared_offset_and_uses_per_descriptor_cloexec() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    assert!(vfs::FileState::supports(&fs));
    files.reset(2);
    HostUser::store(0, b"file\0").unwrap();
    let mut call = |id, a, b, c| {
        assert!(vfs::FileState::handles(id));
        files.syscall::<HostUser, _>(&mut fs, id, [a, b, c, 0, 0, 0])
    };
    assert_eq!(call(56, -100isize as usize, 0, 0), 3);
    assert_eq!(call(24, 3, 100, 0o2000000), 100);
    assert_eq!(call(25, 3, 1, 0), 0);
    assert_eq!(call(25, 100, 1, 0), 1);
    assert_eq!(call(62, 3, 250, 0), 250);
    assert_eq!(call(63, 100, 1023, 2), -14);
    assert_eq!(call(63, 100, 24, 2), 2);
    assert_eq!(call(57, 100, 0, 0), 0);
    assert_eq!(call(63, 3, 26, 1), 1);
    USER.with_borrow(|user| assert_eq!(&user[24..27], &[250, 0, 1]));
}

#[test]
fn temporary_file_writes_append_sparse_truncate_and_survive_unlink() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(2);
    HostUser::store(0, b"temp\0").unwrap();
    HostUser::store(16, b"abcde").unwrap();
    HostUser::store(32, b"file\0").unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 32, 2, 0, 0, 0]), -30); // Historical inode stays read-only.
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(64, [3, 16, 3, 0, 0, 0]), 3);
    assert_eq!(call(56, [cwd, 0, 0o2001, 0, 0, 0]), 4);
    assert_eq!(call(64, [4, 19, 2, 0, 0, 0]), 2);
    assert_eq!(call(68, [3, 16, 3, 4094, 0, 0]), 3);
    assert_eq!(call(67, [3, 64, 6, 4091, 0, 0]), 6);
    USER.with_borrow(|user| assert_eq!(&user[64..70], b"\0\0\0abc"));
    assert_eq!(call(46, [3, 3, 0, 0, 0, 0]), 0);
    assert_eq!(call(46, [3, 5, 0, 0, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 0, 0, 0, 0]), -2);
    assert_eq!(call(67, [3, 64, 5, 0, 0, 0]), 5);
    USER.with_borrow(|user| assert_eq!(&user[64..69], b"abc\0\0"));
    assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(57, [4, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn nonblocking_pipe_poll_and_duplicate_writer_lifetime() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(2);
    HostUser::store(8, b"abcde").unwrap();
    HostUser::store(32, &[3, 0, 0, 0, 1, 0, 0, 0]).unwrap();
    HostUser::store(48, &[0; 16]).unwrap();
    let mut call = |id, args| {
        assert!(vfs::FileState::handles(id));
        files.syscall::<HostUser, _>(&mut fs, id, args)
    };
    assert_eq!(call(59, [1020, 0o4000, 0, 0, 0, 0]), -14);
    assert_eq!(call(59, [0, 0o4000, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| assert_eq!(&user[..8], &[3, 0, 0, 0, 4, 0, 0, 0]));
    assert_eq!(call(63, [3, 64, 5, 0, 0, 0]), -11);
    assert_eq!(call(73, [32, 1, 48, 0, 0, 0]), 0);
    assert_eq!(call(23, [4, 0, 0, 0, 0, 0]), 5);
    assert_eq!(call(57, [4, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(64, [5, 8, 5, 0, 0, 0]), 5);
    assert_eq!(call(73, [32, 1, 48, 0, 0, 0]), 1);
    USER.with_borrow(|user| assert_eq!(user[38], 1));
    assert_eq!(call(63, [3, 1023, 5, 0, 0, 0]), -14);
    assert_eq!(call(63, [3, 64, 5, 0, 0, 0]), 5);
    USER.with_borrow(|user| assert_eq!(&user[64..69], b"abcde"));
    assert_eq!(call(57, [5, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(73, [32, 1, 48, 0, 0, 0]), 1);
    USER.with_borrow(|user| assert_eq!(user[38], 0x10));
    assert_eq!(call(63, [3, 64, 5, 0, 0, 0]), 0);
}
