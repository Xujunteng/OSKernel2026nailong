//! Synthetic layouts test parser failure boundaries independently of QEMU.
//!
//! 本文件同时覆盖盘上格式和 VFS 语义。读盘测试直接改 `sample` 的字节，
//! 系统调用测试用 `HostUser` 模拟用户缓冲区，`FILES` 串行保护共享状态。
//! 定位回归时先查具体操作名，再核对断言观察的是路径、打开文件还是映射。
//! 涉及重挂载的用例还要区分内存里立即可见的数据和重新打开镜像后读到的数据。
extern crate alloc;

#[macro_export]
macro_rules! println {
    ($($args:tt)*) => { std::println!($($args)*) };
}
#[path = "../os/src/disk/block.rs"]
mod block;
#[path = "../os/src/disk/ext4.rs"]
mod ext4;
#[path = "../kernel/src/la_disk/window.rs"]
mod la_window;
#[path = "../os/src/disk/suite/ltp_device.rs"]
mod ltp_device;
#[path = "../os/src/disk/sector_cache.rs"]
mod sector_cache;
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
fn mounted_volume_revalidates_after_raw_access() {
    struct CountedImage {
        image: Image,
        superblock_reads: usize,
    }

    impl ReadAt for CountedImage {
        fn size_bytes(&self) -> u64 {
            self.image.size_bytes()
        }

        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
            if offset == 1024 && out.len() == 1024 {
                self.superblock_reads += 1;
            }
            self.image.read_at(offset, out)
        }
    }

    let mut volume = ext4::MountedVolume::new(CountedImage {
        image: sample(),
        superblock_reads: 0,
    });
    let mut first = [0; 5000];
    let mut second = [0; 5000];
    assert_eq!(
        volume.remount().unwrap().read_file("/file", &mut first),
        Ok((3, 5000))
    );
    assert_eq!(
        volume.filesystem().unwrap().read_file("/file", &mut second),
        Ok((3, 5000))
    );
    assert_eq!(first, second);

    let reader = volume.reader_mut();
    assert_eq!(reader.superblock_reads, 1);
    put32(&mut reader.image.0, 1024 + 0x64, 0x400);
    assert!(matches!(volume.filesystem(), Err(Error::Checksum)));
    assert!(matches!(volume.filesystem(), Err(Error::Checksum)));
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

// 把 extent 从 inode 内移到独立叶块，让测试必须走索引。逻辑空洞应读出零，
// 只有到文件末尾才应返回短读。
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

fn sample_with_disk_link() -> Image {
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
    image
}

#[test]
fn directory_cursor_and_fast_symlink() {
    let mut image = sample_with_disk_link();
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

mod cgroup_host;
mod cpu_sysfs_host;
#[path = "../common/linux_credentials.rs"]
mod linux_credentials;
#[path = "../common/linux_process_abi.rs"]
mod linux_process_abi;
mod unix_socket_host;
#[path = "../os/src/disk/vfs.rs"]
mod vfs;

thread_local! {
    static USER: std::cell::RefCell<[u8; 1024]> = const { std::cell::RefCell::new([0; 1024]) };
    static REALTIME: std::cell::Cell<Option<(i64, u32)>> = const { std::cell::Cell::new(None) };
}

// Inject one allocation failure on the calling test thread. The other tests and
// the test harness continue to use the system allocator normally.
thread_local! {
    static FAIL_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct TestAllocator;

#[global_allocator]
static ALLOCATOR: TestAllocator = TestAllocator;

// SAFETY: successful allocations and all deallocations use the system allocator.
unsafe impl std::alloc::GlobalAlloc for TestAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        if FAIL_ALLOCATION.try_with(|fail| fail.replace(false)) == Ok(true) {
            return std::ptr::null_mut();
        }
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        if FAIL_ALLOCATION.try_with(|fail| fail.replace(false)) == Ok(true) {
            return std::ptr::null_mut();
        }
        unsafe { std::alloc::System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(ptr, layout) };
    }
}

fn fail_next_allocation(action: impl FnOnce() -> isize) -> isize {
    FAIL_ALLOCATION.set(true);
    let result = action();
    let unused = FAIL_ALLOCATION.replace(false);
    assert!(!unused, "operation did not attempt to allocate");
    result
}

struct HostUser;

static mut FILE_PAGES: vfs::FilePages = vfs::FilePages::new();
// SAFETY: this pool is transferred only to FILES. All tests serialize file
// operations and direct accesses to pinned pages through this mutex.
static RAM: vfs::RamStorage =
    unsafe { vfs::RamStorage::new(&mut *core::ptr::addr_of_mut!(FILE_PAGES)) };
static FILES: std::sync::Mutex<vfs::FileState> = std::sync::Mutex::new(vfs::FileState::new(&RAM));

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

    fn realtime() -> Option<(i64, u32)> {
        REALTIME.get()
    }
}

#[test]
fn creation_mask_is_inherited_at_fork_and_preserved_at_exec() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(166, [0o100027, 0, 0, 0, 0, 0]), 0o022);
    HostUser::store(0, b"masked\0").unwrap();
    assert_eq!(call(56, [cwd, 0, 0o102, 0o6766, 0, 0]), 3);
    assert_eq!(call(80, [3, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u32::from_le_bytes(user[144..148].try_into().unwrap()),
            0o106740
        );
    });

    files.fork_process(2, 3).unwrap();
    files.select_process(3).unwrap();
    files.close_on_exec();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(166, [0o007, 0, 0, 0, 0, 0]), 0o027);
    HostUser::store(16, b"subdir\0").unwrap();
    assert_eq!(call(34, [cwd, 16, 0o1777, 0, 0, 0]), 0);
    assert_eq!(call(79, [cwd, 16, 128, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u32::from_le_bytes(user[144..148].try_into().unwrap()),
            0o41770
        );
    });
    assert_eq!(call(53, [cwd, 16, 0o777, 0, 0, 0]), 0);
    assert_eq!(call(79, [cwd, 16, 128, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u32::from_le_bytes(user[144..148].try_into().unwrap()),
            0o40777
        );
    });

    files.select_process(2).unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 166, [0; 6]), 0o027);
}

#[test]
fn faccessat2_supports_flags_and_dirfd_paths() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = (-100i32) as u32 as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(16, b"/missing\0").unwrap();
    HostUser::store(32, b"link\0").unwrap();
    HostUser::store(48, b"/file\0").unwrap();
    HostUser::store(64, b"\0").unwrap();
    assert_eq!(call(36, [16, -100isize as usize, 32, 0, 0, 0]), 0);
    assert_eq!(call(439, [cwd, 32, 0, 0, 0, 0]), -2);
    assert_eq!(call(439, [cwd, 32, 4, 0x300, 0, 0]), 0);
    assert_eq!(call(439, [99, 48, 4, 0, 0, 0]), 0);
    assert_eq!(call(439, [99, 32, 0, 0, 0, 0]), -9);
    assert_eq!(call(439, [cwd, 32, 0, 0x800, 0, 0]), -22);
    assert_eq!(call(439, [cwd, 32, 8, 0, 0, 0]), -22);
    assert_eq!(call(439, [cwd, 1025, 0, 0, 0, 0]), -14);
    assert_eq!(call(56, [99, 48, 0, 0, 0, 0]), 3);
    assert_eq!(call(439, [3, 64, 4, 0x1000, 0, 0]), 0);
    assert_eq!(call(439, [3, 64, 2, 0x1000, 0, 0]), -30);
    assert_eq!(call(439, [3, 64, 4, 0, 0, 0]), -2);
    assert_eq!(call(439, [3, 32, 0, 0, 0, 0]), -20);
}

#[test]
fn detached_cwd_survives_file_churn_in_another_process() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let mut call = |f: &mut vfs::FileState, id, a, b, c| {
        f.syscall::<HostUser, _>(&mut fs, id, [a, b, c, 0, 0, 0])
    };
    HostUser::store(32, b"kept\0").unwrap();
    HostUser::store(48, b".\0").unwrap();
    assert_eq!(call(&mut f, 34, cwd, 32, 0o755), 0);
    f.clone_files(10, 10, 11, false, false, false).unwrap();
    f.select_process(11).unwrap();
    assert_eq!(call(&mut f, 49, 32, 0, 0), 0);
    assert_eq!(call(&mut f, 79, cwd, 48, 128), 0);
    f.select_process(10).unwrap();
    assert_eq!(call(&mut f, 35, cwd, 32, 0x200), 0);
    for _ in 0..8 {
        assert_eq!(call(&mut f, 56, cwd, 32, 0o100), 3);
        assert_eq!(call(&mut f, 57, 3, 0, 0), 0);
        assert_eq!(call(&mut f, 35, cwd, 32, 0), 0);
    }
    assert_eq!(call(&mut f, 34, cwd, 32, 0o755), 0);
    assert_eq!(call(&mut f, 79, cwd, 32, 256), 0);
    f.select_process(11).unwrap();
    assert_eq!(call(&mut f, 79, cwd, 48, 384), 0);
    USER.with_borrow(|data| {
        assert_eq!(data[136..144], data[392..400]);
        assert_ne!(data[264..272], data[392..400]);
    });
    f.exit_process(11);
    f.select_process(10).unwrap();
    assert_eq!(call(&mut f, 35, cwd, 32, 0x200), 0);
    f.exit_process(10);
}

#[test]
fn readdir_on_removed_directory_fails_but_fstat_still_works() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(0, b"directory\0").unwrap();
    HostUser::store(96, b"\0").unwrap();
    assert_eq!(call(35, [cwd, 96, 0, 0, 0, 0]), -2);
    assert_eq!(call(35, [99, 96, 0x200, 0, 0, 0]), -2);
    assert_eq!(call(34, [cwd, 96, 0o755, 0, 0, 0]), -2);
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 0o200000, 0, 0, 0]), 3);
    assert_eq!(call(61, [3, 128, 1, 0, 0, 0]), -22);
    assert_eq!(call(61, [3, 128, 512, 0, 0, 0]), 48);
    assert_eq!(call(61, [3, 128, 512, 0, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 0, 0x200, 0, 0, 0]), 0);
    assert_eq!(call(61, [3, 128, 512, 0, 0, 0]), -2);
    assert_eq!(call(80, [3, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(u32::from_le_bytes(user[148..152].try_into().unwrap()), 0);
    });
}

#[test]
fn copy_file_range_advances_each_offset_and_updates_target_times() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(0, b"source\0").unwrap();
    HostUser::store(16, b"target\0").unwrap();
    HostUser::store(32, b"abcdef").unwrap();
    HostUser::store(48, &2u64.to_le_bytes()).unwrap();
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    REALTIME.set(Some((10, 0)));
    let target = call(56, [cwd, 16, 0o102, 0o600, 0, 0]);
    REALTIME.set(None);
    assert_eq!(target, 4);
    assert_eq!(call(80, [4, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(u64::from_le_bytes(user[216..224].try_into().unwrap()), 10);
    });
    assert_eq!(call(64, [3, 32, 6, 0, 0, 0]), 6);
    assert_eq!(call(285, [3, 48, 4, 0, 99, 1]), -22);
    assert_eq!(call(285, [3, 1024, 4, 0, 99, 0]), -14);
    assert_eq!(call(285, [3, 48, 3, 48, 1, 0]), -22);
    assert_eq!(call(56, [cwd, 16, 0o2001, 0, 0, 0]), 5);
    assert_eq!(call(285, [3, 48, 5, 0, 1, 0]), -9);

    REALTIME.set(Some((12, 345)));
    let copied = call(285, [3, 48, 4, 0, 99, 0]);
    REALTIME.set(None);
    assert_eq!(copied, 4);
    USER.with_borrow(|user| {
        assert_eq!(u64::from_le_bytes(user[48..56].try_into().unwrap()), 6);
    });
    assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), 6);
    assert_eq!(call(62, [4, 0, 1, 0, 0, 0]), 4);
    assert_eq!(call(67, [4, 64, 5, 0, 0, 0]), 4);
    assert_eq!(call(80, [4, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(&user[64..68], b"cdef");
        for offset in [216, 232] {
            assert_eq!(
                u64::from_le_bytes(user[offset..offset + 8].try_into().unwrap()),
                12
            );
        }
    });
}

// 先固定源页和目标页再复制。重新打开文件只能检验最终字节，保留旧映射
// 才能检查复制是否绕过了仍在使用的目标页。
#[test]
fn copy_file_range_crosses_sparse_pages_and_updates_live_mappings() {
    use vfs::User;
    const PAGE: usize = 4096;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(0, b"src\0dst\0").unwrap();
    HostUser::store(16, b"abcd").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(56, [cwd, 4, 0o102, 0o600, 0, 0]), 4);
    assert_eq!(call(68, [3, 16, 2, PAGE - 2, 0, 0]), 2);
    assert_eq!(call(68, [3, 18, 2, 2 * PAGE, 0, 0]), 2);
    assert_eq!(call(68, [4, 16, 1, 0, 0, 0]), 1);
    let src = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    let dst = files.map_file_page(&mut fs, 4, 0, true).unwrap();
    // SAFETY: both pages stay pinned, with guest accesses serialized by FILES.
    let mapped = dst.address() as *mut u8;
    unsafe {
        (src.address() as *mut u8).add(PAGE - 1).write(b'Z');
        mapped.add(1).write(0xaa); // dirty padding beyond EOF
        mapped.add(9).write(0xbb);
    }
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(32, &((PAGE - 2) as u64).to_le_bytes()).unwrap();
    HostUser::store(40, &5u64.to_le_bytes()).unwrap();
    assert_eq!(call(285, [3, 32, 4, 40, 3 * PAGE, 0]), (PAGE + 4) as isize);
    assert_eq!((user_word(32), user_word(40)), (8194, 4105));
    assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), 0);
    assert_eq!(call(62, [4, 0, 1, 0, 0, 0]), 0);
    // SAFETY: the pins still own the same pages under the mutex.
    unsafe {
        assert_eq!(std::slice::from_raw_parts(mapped, 7), b"a\0\0\0\0aZ");
        assert!(
            std::slice::from_raw_parts(mapped.add(7), PAGE - 7)
                .iter()
                .all(|&b| b == 0)
        );
        mapped.add(6).write(b'!');
        assert_eq!((src.address() as *const u8).add(PAGE - 1).read(), b'Z');
    }
    assert_eq!(call(67, [4, 64, 10, PAGE, 0, 0]), 9);
    USER.with_borrow(|b| assert_eq!(&b[64..73], b"\0\0\0\0\0\0\0cd"));

    // Rewrite two whole pages, including the hole, without inheriting old
    // bytes from either the mapped destination or the previous short copy.
    assert_eq!(call(285, [3, 0, 4, 0, 2 * PAGE, 0]), (2 * PAGE) as isize);
    assert_eq!(call(67, [4, 64, 5, PAGE - 2, 0, 0]), 5);
    USER.with_borrow(|b| assert_eq!(&b[64..69], b"aZ\0\0\0"));
    assert_eq!(call(67, [4, 64, 2, PAGE + 7, 0, 0]), 2);
    USER.with_borrow(|b| assert_eq!(&b[64..66], b"\0\0"));
    assert_eq!(call(62, [4, 0, 2, 0, 0, 0]), (2 * PAGE) as isize);
    files.release_file_page(src);
    files.release_file_page(dst);
}

#[test]
fn copy_file_range_quota_commits_only_the_prefix_and_permits_overwrites() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(0, b"/tmp/m\0").unwrap();
    HostUser::store(16, b"tmpfs\0").unwrap();
    HostUser::store(32, b"size=8k\0").unwrap();
    HostUser::store(48, b"/tmp/m/s\0").unwrap();
    HostUser::store(64, b"/tmp/m/d\0").unwrap();
    HostUser::store(80, b"abcdef").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(40, [16, 0, 16, 0, 32, 0]), 0);
    assert_eq!(call(56, [cwd, 48, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(56, [cwd, 64, 0o102, 0o600, 0, 0]), 4);
    assert_eq!(call(68, [3, 80, 6, 0, 0, 0]), 6);
    assert_eq!(call(62, [4, 4093, 0, 0, 0, 0]), 4093);
    assert_eq!(call(285, [3, 0, 4, 0, 6, 0]), 3);
    assert_eq!(call(285, [3, 0, 4, 0, 3, 0]), -28);
    assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), 3);
    assert_eq!(call(62, [4, 0, 1, 0, 0, 0]), 4096);
    assert_eq!(call(67, [4, 128, 5, 4092, 0, 0]), 4);
    USER.with_borrow(|b| assert_eq!(&b[128..132], b"\0abc"));
    assert_eq!(call(62, [4, 4093, 0, 0, 0, 0]), 4093);
    assert_eq!(call(71, [4, 3, 0, 6, 0, 0]), 3);
    assert_eq!(call(67, [4, 128, 3, 4093, 0, 0]), 3);
    USER.with_borrow(|b| assert_eq!(&b[128..131], b"def"));
}

#[test]
fn copy_file_range_preserves_seals_and_same_inode_checks() {
    use vfs::User;
    stage4_case("copy-seals", |call| {
        HostUser::store(16, b"data\0").unwrap();
        for fd in 3..=5 {
            assert_eq!(call(279, [16, 2, 0, 0, 0, 0]), fd);
        }
        assert_eq!(call(68, [3, 16, 4, 0, 0, 0]), 4);
        assert_eq!(call(25, [4, 1033, 8, 0, 0, 0]), 0); // F_SEAL_WRITE
        assert_eq!(call(285, [3, 0, 4, 0, 4, 0]), -1);
        assert_eq!(call(46, [5, 4096, 0, 0, 0, 0]), 0);
        assert_eq!(call(25, [5, 1033, 4, 0, 0, 0]), 0); // F_SEAL_GROW
        assert_eq!(call(62, [5, 4094, 0, 0, 0, 0]), 4094);
        assert_eq!(call(285, [3, 0, 5, 0, 4, 0]), 2);
        assert_eq!(call(285, [3, 0, 5, 0, 2, 0]), -1);
        assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), 2);
        HostUser::store(32, &0u64.to_le_bytes()).unwrap();
        HostUser::store(40, &2u64.to_le_bytes()).unwrap();
        assert_eq!(call(285, [3, 32, 3, 40, 4, 0]), -22);
        assert_eq!(call(285, [3, 32, 3, 40, 2, 0]), 2);
        assert_eq!(call(67, [3, 64, 4, 0, 0, 0]), 4);
        USER.with_borrow(|b| assert_eq!(&b[64..68], b"dada"));
    });
}

#[test]
fn shared_file_pages_alias_syscalls_and_outlive_unlink_and_close() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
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
    assert!(first.may_write && alias.may_write);
    // Opening the same RAM inode O_RDONLY limits this mapping alone.
    let ro = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert!(ro >= 0);
    let readonly = files.map_file_page(&mut fs, ro as usize, 0, false).unwrap();
    assert_eq!(readonly.address(), first.address());
    assert!(!readonly.may_write);
    files.release_file_page(readonly);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [ro as usize, 0, 0, 0, 0, 0]),
        0
    );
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
        0
    );
    assert_eq!(files.map_file_page(&mut fs, 3, 0, true).unwrap_err(), -6);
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
    files.reset(&mut fs, 2);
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
    assert!(!tail.may_write);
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
    files.reset(&mut fs, 2);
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
fn live_images_block_writes_through_aliases_until_last_exit_or_exec() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(41).unwrap();
    let cwd = -100isize as usize;
    macro_rules! sys {
        ($id:expr,$a:expr,$b:expr,$c:expr,$d:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$a, $b, $c, $d, 0, 0])
        };
    }
    for (ptr, path) in [
        (0, b"/tmp/prog\0".as_slice()),
        (32, b"/tmp/ld\0"),
        (64, b"/tmp/next\0"),
    ] {
        HostUser::store(ptr, path).unwrap();
        assert_eq!(sys!(56, cwd, ptr, 0o101, 0o755), 3);
        assert_eq!(sys!(64, 3, ptr, 4, 0), 4);
        assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    }
    HostUser::store(96, b"/tmp/alias\0").unwrap();
    HostUser::store(128, b"/tmp/moved\0").unwrap();
    assert_eq!(sys!(37, cwd, 0, cwd, 96), 0);
    let exe = files.exec_identity(&mut fs, "/tmp/prog").unwrap();
    let ld = files.exec_identity(&mut fs, "/tmp/ld").unwrap();
    let next = files.exec_identity(&mut fs, "/tmp/next").unwrap();
    files.set_exec_identity(exe, Some(ld));
    files.fork_process(41, 52).unwrap();
    files.select_process(41).unwrap();
    files.set_exec_identity(next, None);
    assert_eq!(sys!(38, cwd, 0, cwd, 128), 0);
    for ptr in [96, 128, 32] {
        for mode in [1, 2, 0o1000, 0o1101] {
            assert_eq!(sys!(56, cwd, ptr, mode, 0o755), -26);
        }
        assert_eq!(sys!(45, ptr, 0, 0, 0), -26);
        assert_eq!(sys!(56, cwd, ptr, 0, 0), 3);
        assert_eq!(sys!(62, 3, 0, 2, 0), 4);
        assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    }
    // The vacated pathname can name a fresh object.
    assert_eq!(sys!(56, cwd, 0, 0o101, 0o755), 3);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    files.exit_process(52);
    files.select_process(41).unwrap();
    assert_eq!(sys!(45, 96, 0, 0, 0), 0);
    assert_eq!(sys!(56, cwd, 32, 2, 0), 3);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    assert_eq!(sys!(56, cwd, 64, 1, 0), -26);
    files.set_exec_identity(exe, None);
    assert_eq!(sys!(56, cwd, 64, 1, 0), 3);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
}

// fork 后先关闭一方的写描述符。另一方仍能写入时，执行检查必须继续拒绝，
// 否则按单个进程统计写者也可能通过这个测试。
#[test]
fn execution_waits_for_the_last_writable_description_across_fork() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(11).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(0, b"/tmp/program\0").unwrap();
    let call = |f: &mut vfs::FileState, fs: &mut Ext4<'_, Image>, id, args| {
        f.syscall::<HostUser, _>(fs, id, args)
    };
    assert_eq!(
        call(&mut files, &mut fs, 56, [cwd, 0, 0o101, 0o755, 0, 0]),
        3
    );
    assert_eq!(call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]), 4);
    files.fork_process(11, 12).unwrap();
    files.select_process(11).unwrap();
    assert_eq!(call(&mut files, &mut fs, 57, [3, 0, 0, 0, 0, 0]), 0);
    assert!(matches!(
        files.load_exec_at(&mut fs, (cwd, 0), "/tmp/program", &mut [0; 16], &mut None),
        Err(-26)
    ));
    files.select_process(12).unwrap();
    assert_eq!(call(&mut files, &mut fs, 57, [3, 0, 0, 0, 0, 0]), 0);
    files.select_process(11).unwrap();
    assert!(
        files
            .load_exec_at(&mut fs, (cwd, 0), "/tmp/program", &mut [0; 16], &mut None)
            .is_ok()
    );
}

#[test]
fn exec_at_uses_the_open_inode_and_checks_close_on_exec_for_scripts() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    const PATH: usize = 0o10000000;
    const CLOEXEC: usize = 0o2000000;
    const EMPTY: usize = 0x1000;
    let mut output = [0u8; 64];
    let mut cache = None;
    macro_rules! sys {
        ($id:expr,$a:expr,$b:expr,$c:expr,$d:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$a, $b, $c, $d, 0, 0])
        };
    }
    macro_rules! load {
        ($fd:expr,$path:expr,$flags:expr) => {
            files
                .load_exec_at(&mut fs, ($fd, $flags), $path, &mut output, &mut cache)
                .map(|v| v.0)
        };
    }
    HostUser::store(0, b"/tmp/job\0").unwrap();
    HostUser::store(32, b"/tmp\0").unwrap();
    HostUser::store(64, b"ELF-one\0").unwrap();
    HostUser::store(96, b"#!/bin/sh\n").unwrap();
    assert_eq!(sys!(56, cwd, 0, 0o101, 0o755), 3);
    assert_eq!(sys!(64, 3, 64, 7, 0), 7);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    assert_eq!(sys!(56, cwd, 0, PATH | CLOEXEC, 0), 3);
    assert_eq!(sys!(56, cwd, 32, PATH | CLOEXEC, 0), 4);
    assert_eq!(load!(4, "job", 0), Ok(7));
    assert_eq!(load!(3, "job", 0), Err(-20));
    assert_eq!(load!(3, "", 0), Err(-2));
    assert_eq!(load!(99, "", EMPTY), Err(-9));
    assert_eq!(load!(99, "/tmp/job", 0), Ok(7));
    assert_eq!(load!(3, "", EMPTY), Ok(7));
    assert_eq!(sys!(35, cwd, 0, 0, 0), 0);
    assert_eq!(sys!(56, cwd, 0, 0o101, 0o755), 5);
    assert_eq!(sys!(64, 5, 96, 10, 0), 10);
    assert_eq!(sys!(57, 5, 0, 0, 0), 0);
    assert_eq!(load!(3, "", EMPTY), Ok(7));
    assert_eq!(&output[..7], b"ELF-one");
    assert_eq!(load!(4, "job", 0), Err(-2));
    assert_eq!(load!(4, "/tmp/job", 0), Ok(10));
    assert_eq!(load!(4, "/tmp/job", 2), Err(-22));
}

#[test]
fn exec_reads_complete_images_from_cwd_and_preserves_state_on_failure() {
    use vfs::User;
    let mut image = sample();
    // Mark inode 3 executable on this otherwise read-only test disk.
    put16(&mut image.0, 8192 + 2 * 256, 0o100755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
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
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o2000000, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 62, [3, 12, 0, 0, 0, 0]),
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
    // Reading a mutable inode into the shared staging buffer must retire the
    // EXT4 key. An equal-length rewrite must also be visible on the next exec.
    let mut cached = None;
    assert_eq!(
        files.read_exec_cached(&mut fs, "/file", &mut disk_image, &mut cached),
        Ok(5000)
    );
    assert_eq!(
        files.read_exec_cached(&mut fs, "program", &mut disk_image, &mut cached),
        Ok(12)
    );
    assert_eq!(&disk_image[..12], b"test payload");
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    HostUser::store(0, b"program\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 1, 0, 0, 0]),
        3
    );
    HostUser::store(16, b"new contents").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 12, 0, 0, 0]),
        12
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o2000000, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.read_exec_cached(&mut fs, "program", &mut disk_image, &mut cached),
        Ok(12)
    );
    assert_eq!(&disk_image[..12], b"new contents");
    assert_eq!(
        files.read_exec_cached(&mut fs, "/file", &mut disk_image, &mut cached),
        Ok(5000)
    );
    assert_eq!(disk_image[0], 0);
    // Losing an executable or rejecting its image must leave CLOEXEC intact.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [3, 1, 0, 0, 0, 0]),
        1
    );
}

#[test]
fn exec_reuses_only_complete_reads_of_the_same_disk_inode() {
    struct Reader {
        image: Image,
        payload_reads: usize,
        fail_sector: Option<u64>,
    }
    impl ReadAt for Reader {
        fn size_bytes(&self) -> u64 {
            self.image.size_bytes()
        }
        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
            if offset >= 4 * 4096 {
                self.payload_reads += 1;
            }
            if let Some(fail) = self.fail_sector {
                let end = offset + out.len() as u64;
                if offset <= fail && fail < end {
                    let prefix = (fail - offset) as usize;
                    if prefix != 0 {
                        self.image.read_at(offset, &mut out[..prefix])?;
                    }
                    return Err(Error::Io);
                }
            }
            self.image.read_at(offset, out)
        }
    }

    let mut image = sample();
    let first = 8192 + 2 * 256;
    put16(&mut image.0, first, 0o100755);
    image.0.copy_within(first..first + 256, first + 256);
    put32(&mut image.0, first + 256 + 0x3c, 6);
    // /next has the same size but occupies other blocks than /file.
    let root = 3 * 4096;
    put16(&mut image.0, root + 4, 12);
    put32(&mut image.0, root + 12, 4);
    put16(&mut image.0, root + 16, 4096 - 12);
    image.0[root + 18..root + 24].copy_from_slice(b"\x04\x01next");
    image.0[6 * 4096..8 * 4096].fill(0xa5);
    let mut reader = Reader {
        image,
        payload_reads: 0,
        fail_sector: None,
    };
    let mut fs = Ext4::open(&mut reader).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|err| err.into_inner());
    files.reset(&mut fs, 2);
    let mut buf = [0; 5000];
    let mut cached = None;
    assert_eq!(
        files.read_exec_cached(&mut fs, "/file", &mut buf, &mut cached),
        Ok(5000)
    );
    let reads = fs.storage().payload_reads;
    assert_eq!(reads, 1);
    assert_eq!(
        files.read_exec_cached(&mut fs, "./file", &mut buf, &mut cached),
        Ok(5000)
    );
    assert_eq!(fs.storage().payload_reads, reads);
    fs.storage().fail_sector = Some(7 * 4096);
    assert_eq!(
        files.read_exec_cached(&mut fs, "/next", &mut buf, &mut cached),
        Err(-5)
    );
    assert_eq!(buf[0], 0xa5); // The first block was replaced before the failure.
    assert_eq!(
        files.read_exec_cached(&mut fs, "/file", &mut buf, &mut cached),
        Ok(5000)
    );
    assert_eq!(buf[0], 0);
}

#[test]
fn successful_exec_closes_only_the_callers_flagged_descriptors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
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

// 这里同时检验两种共享范围。读操作推进同一个打开文件的偏移，
// FD_CLOEXEC 则保存在各自的描述符槽中。
#[test]
fn dup_retains_shared_offset_and_uses_per_descriptor_cloexec() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    assert!(vfs::FileState::supports(&fs));
    files.reset(&mut fs, 2);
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
fn faccessat_checks_real_files_permissions_and_directory_fds() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(0, b"file\0").unwrap();
    HostUser::store(16, b"/file\0").unwrap();
    HostUser::store(32, b".\0").unwrap();
    HostUser::store(48, b"missing\0").unwrap();
    HostUser::store(64, b"executable\0").unwrap();
    HostUser::store(80, b"/proc\0").unwrap();
    let mut call = |id, a, b, c, d| files.syscall::<HostUser, _>(&mut fs, id, [a, b, c, d, 0, 0]);
    assert!(vfs::FileState::handles(48));
    let directory = call(56, cwd, 32, 0o200000, 0) as usize;
    let regular = call(56, cwd, 0, 0, 0) as usize;
    assert_eq!(call(48, directory, 0, 0, 0), 0); // F_OK, relative to an open directory.
    assert_eq!(call(48, 999, 16, 4, 0), 0); // Absolute paths ignore dirfd.
    assert_eq!(call(48, 999, 0, 0, 0), -9);
    assert_eq!(call(48, regular, 0, 0, 0), -20);
    assert_eq!(call(48, cwd, 48, 1, 0), -2);
    assert_eq!(call(48, cwd, 1025, 1, 0), -14);
    assert_eq!(call(48, cwd, 0, 8, 0), -22);
    assert_eq!(call(48, cwd, 0, 1, 0), -13); // No execute bits on the disk file.
    assert_eq!(call(48, cwd, 0, 2, 0), -30); // Lower file is read-only.
    assert_eq!(call(48, cwd, 32, 3, 0), 0); // Root directory accepts overlay children.
    assert_eq!(call(48, cwd, 80, 2, 0), -30);
    assert!(call(56, cwd, 64, 0o102, 0o001) >= 0);
    assert_eq!(call(48, directory, 64, 7, usize::MAX), 0); // Root, group/other execute bit.
}

#[test]
fn temporary_file_writes_append_sparse_truncate_and_survive_unlink() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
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
fn directory_index_checks_all_blocks_before_serving_a_lookup() {
    use vfs::User;
    for corrupt in [false, true] {
        let mut image = sample();
        let root = &mut image.0[8192 + 256..][..256];
        put32(root, 4, 8192);
        put16(root, 0x38, 2);
        put32(root, 0x3c, 8);
        image.0.copy_within(3 * 4096..4 * 4096, 8 * 4096);
        let second = &mut image.0[9 * 4096..][..4096];
        put32(second, 0, 3);
        put16(second, 4, if corrupt { 0 } else { 4096 });
        second[6..12].copy_from_slice(b"\x04\x01more");
        let mut fs = Ext4::open(&mut image).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
        // Simulate a directory read failure after a successful workspace setup.
        let mut initial = sample();
        files.reset(&mut Ext4::open(&mut initial).unwrap(), ext4::ROOT);
        HostUser::store(0, b"file\0").unwrap();
        HostUser::store(8, b"more\0").unwrap();
        let cwd = -100isize as usize;
        let mut open = |ptr| files.syscall::<HostUser, _>(&mut fs, 56, [cwd, ptr, 0, 0, 0, 0]);
        if corrupt {
            assert_eq!(open(0), -5);
            assert_eq!(open(8), -5);
        } else {
            assert_eq!(open(0), 3);
            assert_eq!(open(8), 4);
        }
    }
}

#[test]
fn path_cache_checks_full_keys_and_tracks_workspace_and_volume_changes() {
    use std::cell::Cell;
    use vfs::User;

    struct Counted<'a> {
        image: Image,
        reads: &'a Cell<usize>,
    }
    impl ReadAt for Counted<'_> {
        fn size_bytes(&self) -> u64 {
            self.image.size_bytes()
        }
        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
            self.reads.set(self.reads.get() + 1);
            self.image.read_at(offset, out)
        }
    }

    let mut image = sample().0;
    let table = 8192;
    for (inode, size, block, blocks) in [(4, 4096, 7, 1), (5, 8192, 8, 2)] {
        let start = table + (inode - 1) * 256;
        image.copy_within(table + 256..table + 512, start);
        put32(&mut image, start + 4, size);
        put16(&mut image, start + 0x38, blocks);
        put32(&mut image, start + 0x3c, block);
    }
    image.copy_within(table + 512..table + 768, table + 5 * 256);
    put32(&mut image, table + 5 * 256 + 4, 17);
    directory(&mut image, 3, &[(4, 2, b"small"), (5, 2, b"large")]);
    let long = [b'x'; 255];
    // The two names have identical full FNV-1a hashes.
    let same_hash = [(3, 1, b"k85l-331bt".as_slice()), (6, 1, b"k112f-1g6opkn")];
    directory(
        &mut image,
        7,
        &[(3, 1, b"file"), same_hash[0], same_hash[1]],
    );
    directory(
        &mut image,
        8,
        &[(6, 1, b"file"), same_hash[0], same_hash[1]],
    );
    directory(&mut image, 9, &[(3, 1, &long)]);

    let reads = Cell::new(0);
    let mut disk = Counted {
        image: Image(image.clone()),
        reads: &reads,
    };
    let mut fs = Ext4::open(&mut disk).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.start_case(&mut fs, ext4::ROOT, None).unwrap();
    let cwd = -100isize as usize;
    let mut lookup = |name: &[u8]| {
        HostUser::store(0, name).unwrap();
        HostUser::store(name.len(), b"\0").unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 48, [cwd, 0, 4, 0, 0, 0]),
            0
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 0, 320, 0, 0, 0]),
            0
        );
        let fd = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
        assert_eq!(fd, 3);
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
            0
        );
        USER.with_borrow(|user| u64::from_le_bytes(user[328..336].try_into().unwrap()))
    };
    for (dir, inode) in [(b"/small/".as_slice(), 3), (b"/large/", 6)] {
        let path = |name: &[u8]| [dir, name].concat();
        assert_eq!(lookup(&path(b"file")), inode);
        assert_eq!(lookup(&path(same_hash[0].2)), 3);
        assert_eq!(lookup(&path(same_hash[1].2)), 6);
        let warm_reads = reads.get();
        for _ in 0..8 {
            assert_eq!(lookup(&path(same_hash[0].2)), 3);
            assert_eq!(lookup(&path(same_hash[1].2)), 6);
        }
        assert_eq!(reads.get(), warm_reads);
    }
    assert_eq!(lookup(&[b"/large/", long.as_slice()].concat()), 3);

    HostUser::store(0, b"/small/work\0").unwrap();
    HostUser::store(40, b"/large/moved\0").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 0, 0, 0, 0, 0]), -2);
    assert_eq!(call(34, [cwd, 0, 0o700, 0, 0, 0]), 0);
    assert_eq!(call(276, [cwd, 0, cwd, 40, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 0, 0, 0, 0]), -2);
    assert_eq!(call(35, [cwd, 40, 0x200, 0, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 40, 0, 0, 0, 0]), -2);

    HostUser::store(0, b"/large/file\0").unwrap();
    assert_eq!(call(56, [cwd, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call(67, [3, 256, 4, 0, 0, 0]), 4);
    let warm_reads = reads.get();
    assert_eq!(call(67, [3, 256, 4, 0, 0, 0]), 4);
    assert_eq!(call(80, [3, 320, 0, 0, 0, 0]), 0);
    assert_eq!(reads.get(), warm_reads + 1); // The file bytes are the only second read.

    directory(&mut image, 7, &[(6, 1, b"file")]);
    put32(&mut image, table + 5 * 256 + 4, 23);
    let mut replacement = Image(image);
    let mut fs = Ext4::open(&mut replacement).unwrap();
    files.start_case(&mut fs, ext4::ROOT, None).unwrap();
    HostUser::store(0, b"/small/file\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 0, 320, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [3, 256, 24, 0, 0, 0]),
        23
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 80, [3, 320, 0, 0, 0, 0]),
        0
    );
    USER.with_borrow(|user| {
        assert_eq!(&user[328..336], &6u64.to_le_bytes());
        assert_eq!(&user[368..376], &23u64.to_le_bytes());
    });
}

#[test]
fn utimensat_requires_realtime_and_preserves_omitted_fields() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
    HostUser::store(16, b"stamped\0").unwrap();
    HostUser::store(32, b"file\0").unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(88, [cwd, 16, 0, 0, 0, 0]), -2);
    assert_eq!(call(88, [cwd, 32, 0, 0, 0, 0]), -30);
    assert_eq!(call(56, [cwd, 16, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(88, [cwd, 16, 0, 0, 0, 0]), -38);
    assert_eq!(call(88, [cwd, 16, 1000, 0, 0, 0]), -14);
    REALTIME.set(Some((1234, 567)));
    let times = [2000i64, 42, 0, (1 << 30) - 2];
    for (index, time) in times.into_iter().enumerate() {
        HostUser::store(64 + index * 8, &time.to_le_bytes()).unwrap();
    }
    assert_eq!(call(88, [3, 0, 64, 0, 0, 0]), 0);
    assert_eq!(call(80, [3, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        let fields: Vec<_> = user[200..248]
            .chunks_exact(8)
            .map(|bytes| i64::from_le_bytes(bytes.try_into().unwrap()))
            .collect();
        assert_eq!(fields, [2000, 42, 0, 0, 1234, 567]);
    });
    HostUser::store(72, &1_000_000_000i64.to_le_bytes()).unwrap();
    assert_eq!(call(88, [cwd, 16, 64, 0, 0, 0]), -22);
    REALTIME.set(None);
}

#[test]
fn positional_vectors_write_real_bytes_without_changing_shared_offset() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
    HostUser::store(0, b"vectors\0").unwrap();
    HostUser::store(32, b"abc").unwrap();
    HostUser::store(48, b"defg").unwrap();
    let put_vector = |at, address: usize, len: usize| {
        HostUser::store(at, &address.to_le_bytes()).unwrap();
        HostUser::store(at + 8, &len.to_le_bytes()).unwrap();
    };
    put_vector(64, 32, 3);
    put_vector(80, 48, 4);
    put_vector(96, 160, 2);
    put_vector(112, 176, 12);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(23, [3, 0, 0, 0, 0, 0]), 4);
    assert_eq!(call(62, [3, 27, 0, 0, 0, 0]), 27);
    assert_eq!(call(70, [4, 64, 2, 4094, 0, 0]), 7);
    assert_eq!(call(82, [4, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(83, [1, 0, 0, 0, 0, 0]), -22);
    assert_eq!(call(69, [4, 96, 2, 4094, 0, 0]), 7);
    assert_eq!(call(69, [4, 96, 2, 1 << 32, 0, 0]), 0);
    assert_eq!(call(70, [4, 64, 2, usize::MAX, 0, 0]), -22);
    assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), 27);
    USER.with_borrow(|user| {
        assert_eq!(&user[160..162], b"ab");
        assert_eq!(&user[176..181], b"cdefg");
    });
}

#[test]
fn rv_split_musl_install_follows_the_file_abi_and_preserves_existing_lib() {
    use vfs::User;
    const BUNDLED: &[u8] = b"bundled runtime fixture";
    const HARD: &str = "/lib/ld-musl-riscv64.so.1";
    fn directory_entry(block: &mut [u8], child: u32, kind: u8, name: &[u8]) {
        put32(block, 0, child);
        put16(block, 4, block.len() as u16);
        block[6] = name.len() as u8;
        block[7] = kind;
        block[8..8 + name.len()].copy_from_slice(name);
    }

    for (flags, name, existing_lib, disk_link) in [
        (0, "ld-musl-riscv64-sf.so.1", false, None),
        (0, "ld-musl-riscv64-sf.so.1", false, Some("libc.so")),
        (0, "ld-musl-riscv64-sf.so.1", false, Some("absent")),
        (4, "ld-musl-riscv64.so.1", false, None),
        (4, "ld-musl-riscv64.so.1", false, Some("libc.so")),
        (0, "ld-musl-riscv64-sf.so.1", true, None),
    ] {
        let mut image = sample();
        let data = &mut image.0;
        // Lower image: /musl/lib/libc.so. Reuse the sample's directory and file inodes.
        for (ino, block) in [(4, 8), (5, 9)] {
            let start = 8192 + (ino - 1) * 256;
            data.copy_within(8192 + 256..8192 + 512, start);
            put32(data, start + 0x3c, block);
        }
        let root = &mut data[3 * 4096..4 * 4096];
        directory_entry(root, 4, 2, b"musl");
        if existing_lib {
            put16(root, 4, 12);
            directory_entry(&mut root[12..], 3, 1, b"lib");
        }
        directory_entry(&mut data[8 * 4096..9 * 4096], 5, 2, b"lib");
        directory_entry(&mut data[9 * 4096..10 * 4096], 3, 1, b"libc.so");
        if let Some(target) = disk_link {
            let libdir = &mut data[9 * 4096..10 * 4096];
            put16(libdir, 4, 16);
            directory_entry(&mut libdir[16..], 6, 7, b"ld-musl-riscv64.so.1");
            let link = &mut data[8192 + 5 * 256..][..256];
            put16(link, 0, 0o120777);
            put32(link, 4, target.len() as u32);
            link[0x28..0x28 + target.len()].copy_from_slice(target.as_bytes());
        }
        put16(data, 8192 + 2 * 256, 0o100755);
        let payload = &mut data[4 * 4096..4 * 4096 + 64];
        payload[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        put16(payload, 16, 3);
        put16(payload, 18, 243);
        payload[48] = flags;
        let original = image.0.clone();
        let mut fs = Ext4::open(&mut image).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        files.reset(&mut fs, 2); // The next iteration supplies a different lower image.
        let scope = Some("loader-probe");
        files
            .start_rv_case(&mut fs, 2, scope, || None, Some(BUNDLED), None)
            .unwrap();
        let mut buffer = [0; 5000];
        let loaded = files.read_exec(&mut fs, &format!("/lib/{name}"), &mut buffer);
        if existing_lib {
            assert_eq!(loaded, Err(-20)); // The existing regular /lib was preserved.
        } else {
            assert_eq!(loaded, Ok(5000));
            assert_eq!(&buffer[..64], &original[4 * 4096..4 * 4096 + 64]);
        }
        if existing_lib {
            assert_eq!(files.read_exec(&mut fs, HARD, &mut buffer), Err(-20));
        } else if disk_link == Some("absent") {
            assert_eq!(files.read_exec(&mut fs, HARD, &mut buffer), Err(-2));
        } else if flags == 4 || disk_link.is_some() {
            // The actual disk target wins even if it is a soft-float ELF.
            // The ELF parser reports ELIBBAD for an incompatible interpreter.
            assert_eq!(files.read_exec(&mut fs, HARD, &mut buffer), Ok(5000));
            assert_eq!(&buffer[..64], &original[4 * 4096..4 * 4096 + 64]);
        } else {
            let read_runtime =
                |files: &vfs::FileState, fs: &mut Ext4<'_, Image>, buf: &mut [u8]| {
                    assert_eq!(files.read_exec(fs, HARD, buf), Ok(BUNDLED.len()));
                };
            read_runtime(&files, &mut fs, &mut buffer);
            assert_eq!(&buffer[..BUNDLED.len()], BUNDLED);
            HostUser::store(0, format!("{HARD}\0").as_bytes()).unwrap();
            let cwd = -100isize as usize;
            HostUser::store(64, b"/tmp/newname\0").unwrap();
            let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
            assert_eq!(call(56, [cwd, 0, 2, 0, 0, 0]), -30); // open read-write
            assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), -30); // unlinkat
            assert_eq!(call(276, [cwd, 0, cwd, 64, 0, 0]), -30); // renameat2
            let fd = call(56, [cwd, 0, 0, 0, 0, 0]);
            assert_eq!(fd, 3);
            HostUser::store(64, b"/lib\0").unwrap();
            assert_eq!(call(56, [cwd, 64, 0o200000, 0, 0, 0]), 4);
            let n = call(61, [4, 128, 512, 0, 0, 0]);
            assert!(n > 0);
            USER.with_borrow(|mem| {
                let mut at = 128;
                let mut matches = 0;
                while at < 128 + n as usize {
                    let len = u16::from_le_bytes([mem[at + 16], mem[at + 17]]) as usize;
                    let name = mem[at + 19..at + len].split(|c| *c == 0).next().unwrap();
                    if name == b"ld-musl-riscv64.so.1" {
                        assert_eq!(mem[at + 18], 8); // DT_REG
                        matches += 1;
                    }
                    at += len;
                }
                assert_eq!(matches, 1);
            });
            let page = files.map_file_page(&mut fs, fd as usize, 0, false).unwrap();
            // SAFETY: the pinned test page lives until release_file_page.
            let bytes = unsafe { core::slice::from_raw_parts(page.address() as *const u8, 4096) };
            assert_eq!(&bytes[..BUNDLED.len()], BUNDLED);
            assert!(bytes[BUNDLED.len()..].iter().all(|b| *b == 0));
            files.release_file_page(page);
            // A shared workspace keeps the same runtime. Reset releases it;
            // another fresh boot with the runtime supplied restores its path.
            files
                .start_rv_case(&mut fs, 2, scope, || None, None, None)
                .unwrap();
            read_runtime(&files, &mut fs, &mut buffer);
            files
                .start_rv_case(&mut fs, 2, None, || None, None, None)
                .unwrap();
            assert_eq!(files.read_exec(&mut fs, HARD, &mut buffer), Err(-2));
            files
                .start_rv_case(&mut fs, 2, None, || None, Some(BUNDLED), None)
                .unwrap();
            read_runtime(&files, &mut fs, &mut buffer);
        }
        assert_eq!(image.0, original);
    }
}

fn directory(data: &mut [u8], block: usize, entries: &[(u32, u8, &[u8])]) {
    let mut rest = &mut data[block * 4096..(block + 1) * 4096];
    rest.fill(0);
    for (i, &(ino, kind, name)) in entries.iter().enumerate() {
        let size = if i + 1 == entries.len() {
            rest.len()
        } else {
            (8 + name.len()).next_multiple_of(4)
        };
        put32(rest, 0, ino);
        put16(rest, 4, size as u16);
        rest[6] = name.len() as u8;
        rest[7] = kind;
        rest[8..8 + name.len()].copy_from_slice(name);
        rest = &mut rest[size..];
    }
}

fn split_runtime_disk(
    machine: u16,
    musl_flags: u8,
    glibc_flags: u8,
    glibc_loader: &[u8],
) -> Vec<u8> {
    let mut base = sample().0;
    put32(&mut base, 1024, 16);
    put32(&mut base, 1024 + 0x28, 16);
    for (ino, block) in [(5, 8), (6, 9), (7, 10), (8, 11), (10, 12)] {
        let start = 8192 + (ino - 1) * 256;
        base.copy_within(8192 + 256..8192 + 512, start);
        put32(&mut base, start + 0x3c, block);
    }
    for (ino, block, float_flags) in [(3, 4, musl_flags), (4, 6, glibc_flags)] {
        let start = 8192 + (ino - 1) * 256;
        base.copy_within(8192 + 2 * 256..8192 + 3 * 256, start);
        put16(&mut base, start, 0o100755);
        put32(&mut base, start + 4, 64);
        put32(&mut base, start + 0x3c, block);
        let header = &mut base[block as usize * 4096..][..64];
        header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        put16(header, 16, 3);
        put16(header, 18, machine);
        header[24] = ino as u8; // Distinguish the fixture files even when both ABIs use the same flags.
        put32(header, 48, u32::from(float_flags));
    }
    let link = &mut base[8192 + 8 * 256..][..256];
    put16(link, 0, 0o120777);
    put32(link, 4, 6);
    link[0x28..0x2e].copy_from_slice(b"absent");

    directory(&mut base, 3, &[(5, 2, b"musl"), (7, 2, b"glibc")]);
    directory(&mut base, 8, &[(6, 2, b"lib")]);
    directory(&mut base, 9, &[(3, 1, b"libc.so"), (3, 1, b"same.so")]);
    directory(&mut base, 10, &[(8, 2, b"lib")]);
    directory(&mut base, 11, &[(4, 1, glibc_loader), (4, 1, b"same.so")]);
    directory(&mut base, 12, &[(9, 7, b"existing")]);

    base
}

#[test]
fn rv_split_glibc_paths_preserve_each_runtime_and_native_entries() {
    const LOADER: &[u8] = b"ld-linux-riscv64-lp64d.so.1";
    const LOAD_PATH: &str = "/lib/ld-linux-riscv64-lp64d.so.1";

    let mut base = split_runtime_disk(243, 0, 4, LOADER);
    let check = |mut image: Image, expected: &[(&str, Result<u8, isize>)]| {
        let original = image.0.clone();
        let mut fs = Ext4::open(&mut image).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        files
            .start_rv_case(&mut fs, 2, None, || None, None, None)
            .unwrap();
        for &(path, flags) in expected {
            let mut header = [0u8; 64];
            let actual = files
                .read_exec(&mut fs, path, &mut header)
                .map(|_| header[48]);
            assert_eq!(actual, flags, "{path}");
        }
        assert_eq!(image.0, original);
    };
    check(
        Image(base.clone()),
        &[
            (LOAD_PATH, Ok(4)),
            ("/lib/ld-musl-riscv64-sf.so.1", Ok(0)),
            ("/lib/same.so", Ok(0)),
            ("/lib/riscv64-linux-gnu/same.so", Ok(4)),
        ],
    );

    // Both read-only supplemental files coexist on a split soft-float musl/glibc disk.
    // glibc and its multiarch alias must resolve the same unwind library.
    const HARD_PATH: &str = "/lib/ld-musl-riscv64.so.1";
    const UNWIND_PATH: &str = "/glibc/lib/libgcc_s.so.1";
    const MULTIARCH_PATH: &str = "/lib/riscv64-linux-gnu/libgcc_s.so.1";
    const HARD_RUNTIME: &[u8] = b"musl hard-float loader";
    const UNWIND_RUNTIME: &[u8] = b"glibc unwind library";
    let mut mixed = Image(base.clone());
    {
        use vfs::User;
        let mut fs = Ext4::open(&mut mixed).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        files
            .start_rv_case(
                &mut fs,
                2,
                None,
                || None,
                Some(HARD_RUNTIME),
                Some(UNWIND_RUNTIME),
            )
            .unwrap();
        for (path, payload) in [
            (HARD_PATH, HARD_RUNTIME),
            (UNWIND_PATH, UNWIND_RUNTIME),
            (MULTIARCH_PATH, UNWIND_RUNTIME),
        ] {
            HostUser::store(0, format!("{path}\0").as_bytes()).unwrap();
            let fd =
                files.syscall::<HostUser, _>(&mut fs, 56, [(-100isize) as usize, 0, 0, 0, 0, 0]);
            assert!(fd >= 0, "openat({path}) = {fd}");
            let n = files.syscall::<HostUser, _>(&mut fs, 63, [fd as usize, 128, 64, 0, 0, 0]);
            assert_eq!(n, payload.len() as isize, "{path}");
            USER.with_borrow(|user| assert_eq!(&user[128..128 + payload.len()], payload));
            let page = files.map_file_page(&mut fs, fd as usize, 0, false).unwrap();
            // SAFETY: the mapping pins this test page until release_file_page.
            let bytes = unsafe { core::slice::from_raw_parts(page.address() as *const u8, 4096) };
            assert_eq!(&bytes[..payload.len()], payload, "{path}");
            assert!(bytes[payload.len()..].iter().all(|&b| b == 0));
            files.release_file_page(page);
        }
        files
            .start_rv_case(&mut fs, 2, None, || None, None, None)
            .unwrap();
        let mut buf = [0u8; 64];
        for path in [HARD_PATH, UNWIND_PATH, MULTIARCH_PATH] {
            assert_eq!(files.read_exec(&mut fs, path, &mut buf), Err(-2), "{path}");
        }
    }
    assert_eq!(mixed.0, base);

    // An on-disk libgcc_s.so.1, including a dangling symlink, takes precedence.
    for (ino, kind, expected) in [(4, 1, Ok(4)), (9, 7, Err(-2))] {
        let mut image = Image(base.clone());
        directory(
            &mut image.0,
            11,
            &[(4, 1, LOADER), (ino, kind, b"libgcc_s.so.1")],
        );
        let original = image.0.clone();
        let mut fs = Ext4::open(&mut image).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        files
            .start_rv_case(&mut fs, 2, None, || None, None, Some(UNWIND_RUNTIME))
            .unwrap();
        for path in [UNWIND_PATH, MULTIARCH_PATH] {
            let mut buf = [0; 64];
            let loaded = files.read_exec(&mut fs, path, &mut buf).map(|_| buf[48]);
            assert_eq!(loaded, expected, "{path}");
        }
        assert_eq!(image.0, original);
    }

    let mut only_glibc = base.clone();
    directory(&mut only_glibc, 3, &[(7, 2, b"glibc")]);
    check(
        Image(only_glibc),
        &[(LOAD_PATH, Ok(4)), ("/lib/same.so", Ok(4))],
    );

    for (ino, kind) in [(10, 2), (9, 7)] {
        let mut native = base.clone();
        directory(&mut native, 3, &[(ino, kind, b"lib"), (7, 2, b"glibc")]);
        check(
            Image(native),
            &[(LOAD_PATH, Err(-2)), ("/lib/same.so", Err(-2))],
        );
    }
    let mut occupied = base.clone();
    directory(
        &mut occupied,
        9,
        &[
            (3, 1, b"libc.so"),
            (9, 7, LOADER),
            (9, 7, b"riscv64-linux-gnu"),
        ],
    );
    check(
        Image(occupied),
        &[
            (LOAD_PATH, Err(-2)),
            ("/lib/riscv64-linux-gnu/same.so", Err(-2)),
        ],
    );
    base[6 * 4096 + 48] = 0;
    check(
        Image(base),
        &[
            (LOAD_PATH, Err(-2)),
            ("/lib/ld-musl-riscv64-sf.so.1", Ok(0)),
        ],
    );
}

#[test]
fn la_split_glibc_exposes_the_interpreter_and_its_separate_system_search_path() {
    const NAME: &[u8] = b"ld-linux-loongarch-lp64d.so.1";
    const INTERP: &str = "/lib64/ld-linux-loongarch-lp64d.so.1";
    const MUSL: &str = "/lib64/ld-musl-loongarch-lp64d.so.1";
    const LIBRARY: &str = "/usr/lib64/same.so";
    let base = split_runtime_disk(258, 0x43, 0x43, NAME);

    let check = |mut image: Image, expected: &[(&str, Result<u8, isize>)]| {
        let original = image.0.clone();
        let mut fs = Ext4::open(&mut image).unwrap();
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        files.start_case(&mut fs, 2, None).unwrap();
        files
            .install_la_runtimes(&mut fs, &[23; 64], Some(&[42; 64]))
            .unwrap();
        for &(path, want) in expected {
            let mut header = [0u8; 64];
            let file = files
                .read_exec(&mut fs, path, &mut header)
                .map(|_| header[24]);
            assert_eq!(file, want, "{path}");
        }
        assert_eq!(image.0, original);
    };

    check(
        Image(base.clone()),
        &[
            (INTERP, Ok(4)),
            (MUSL, Ok(23)),
            (LIBRARY, Ok(4)),
            ("/usr/lib64/libgcc_s.so.1", Ok(42)),
            ("/glibc/lib/libgcc_s.so.1", Ok(42)),
            ("/musl/lib/libgcc_s.so.1", Err(-2)),
            ("/lib/same.so", Ok(3)),
        ],
    );
    let mut only_glibc = base.clone();
    directory(&mut only_glibc, 3, &[(7, 2, b"glibc")]);
    check(
        Image(only_glibc),
        &[(INTERP, Ok(4)), (LIBRARY, Ok(4)), (MUSL, Err(-2))],
    );

    for (ino, kind, want) in [(4, 1, Ok(4)), (9, 7, Err(-2))] {
        let mut image = base.clone();
        directory(
            &mut image,
            11,
            &[(4, 1, NAME), (ino, kind, b"libgcc_s.so.1")],
        );
        check(Image(image), &[("/usr/lib64/libgcc_s.so.1", want)]);
    }

    // Both an explicit musl interpreter and a dangling link take precedence.
    // The separate libc file on the read-only disk remains directly accessible.
    for (ino, kind, want) in [(4, 1, Ok(4)), (9, 7, Err(-2))] {
        let mut image = base.clone();
        directory(
            &mut image,
            9,
            &[
                (3, 1, b"libc.so"),
                (ino, kind, b"ld-musl-loongarch-lp64d.so.1"),
            ],
        );
        check(Image(image), &[(MUSL, want), ("/musl/lib/libc.so", Ok(3))]);
    }

    // The disk owns native /lib64 and any same-named loader under the split musl directory.
    for (ino, kind) in [(10, 2), (9, 7)] {
        let mut native = base.clone();
        directory(&mut native, 3, &[(7, 2, b"glibc"), (ino, kind, b"lib64")]);
        check(Image(native), &[(INTERP, Err(-2))]);
    }
    let mut occupied = base.clone();
    directory(&mut occupied, 9, &[(3, 1, b"libc.so"), (9, 7, NAME)]);
    check(
        Image(occupied),
        &[(INTERP, Err(-2)), (MUSL, Ok(23)), (LIBRARY, Ok(4))],
    );

    // Real /usr may accept an absent lib64 entry, but an existing directory or
    // dangling symlink keeps its lookup result.
    let mut usr = base.clone();
    directory(
        &mut usr,
        3,
        &[(5, 2, b"musl"), (7, 2, b"glibc"), (10, 2, b"usr")],
    );
    check(Image(usr.clone()), &[(LIBRARY, Ok(4))]);
    for (ino, kind, want) in [(6, 2, Ok(3)), (9, 7, Err(-2))] {
        let mut existing = usr.clone();
        directory(&mut existing, 12, &[(ino, kind, b"lib64")]);
        check(Image(existing), &[(LIBRARY, want), (INTERP, Ok(4))]);
    }
    let mut dangling_usr = base.clone();
    directory(
        &mut dangling_usr,
        3,
        &[(5, 2, b"musl"), (7, 2, b"glibc"), (9, 7, b"usr")],
    );
    check(Image(dangling_usr), &[(LIBRARY, Err(-2)), (INTERP, Ok(4))]);

    // Machine and LA ELF ABI both need to match before publishing glibc paths.
    for (machine, flags) in [(243, 0x43), (258, 0x41)] {
        let mut incompatible = base.clone();
        put16(&mut incompatible, 6 * 4096 + 18, machine);
        incompatible[6 * 4096 + 48] = flags;
        check(
            Image(incompatible),
            &[(INTERP, Err(-2)), (LIBRARY, Err(-2)), (MUSL, Ok(23))],
        );
    }
}

#[test]
fn rv_shm_files_use_real_fd_and_page_lifetimes_on_a_readonly_image() {
    use vfs::User;
    let mut image = sample();
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let root = ext4::ROOT;
    let cwd = -100isize as usize;
    let scope = Some("shared-memory");
    HostUser::store(0, b"/dev/shm/work-a\0").unwrap();
    HostUser::store(32, b"/dev/shm/work-b\0").unwrap();
    HostUser::store(64, b"V").unwrap();
    files
        .start_rv_case(&mut fs, root, scope, || None, None, None)
        .unwrap();
    for (path, fd) in [(0, 3), (32, 4)] {
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 56, [cwd, path, 0o302, 0o600, 0, 0]),
            fd
        );
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 64, 1, 0, 0, 0]),
        1
    );
    let page = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    assert!(page.may_write);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 35, [cwd, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]),
        -2
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    // SAFETY: the mutex serializes access and the pin outlives unlink and close.
    assert_eq!(unsafe { *(page.address() as *const u8) }, b'V');
    files.release_file_page(page);
    files
        .start_rv_case(&mut fs, root, scope, || None, None, None)
        .unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 32, 0, 0, 0, 0]),
        3
    );
    files
        .start_rv_case(&mut fs, root, None, || None, None, None)
        .unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 32, 0, 0, 0, 0]),
        -2
    );
    assert_eq!(image.0, original);
}

#[test]
fn rv_dev_lists_null_beside_shm_and_detaches_on_workspace_reset() {
    use vfs::User;
    const CWD: usize = -100isize as usize;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files
        .start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    HostUser::store(0, b"/dev\0").unwrap();
    let fd = files.syscall::<HostUser, _>(&mut fs, 56, [CWD, 0, 0o200000, 0, 0, 0]);
    assert_eq!(fd, 3);
    // A single dirent fits. Resume at each cookie through the device and RAM entries.
    for (name, kind) in [
        (b".".as_slice(), 4),
        (b"..", 4),
        (b"rtc0", 2),
        (b"null", 2),
        (b"zero", 2),
        (b"loop-control", 2),
        (b"loop0", 6),
        (b"loop1", 6),
        (b"loop2", 6),
        (b"loop3", 6),
        (b"ram0", 6),
        (b"ram1", 6),
        (b"ram2", 6),
        (b"ram3", 6),
        (b"vda2", 10),
        (b"shm", 4),
    ] {
        let cap = (19 + name.len() + 1).next_multiple_of(8);
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 61, [3, 128, cap, 0, 0, 0]),
            cap as isize
        );
        USER.with_borrow(|mem| {
            assert_eq!(mem[146], kind);
            assert_eq!(&mem[147..147 + name.len()], name);
            assert_eq!(mem[147 + name.len()], 0);
        });
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 61, [3, 128, 24, 0, 0, 0]),
        0
    );

    files.start_case(&mut fs, ext4::ROOT, None).unwrap();
    HostUser::store(0, b"/other\0").unwrap();
    HostUser::store(32, b"/other/null\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 34, [CWD, 0, 0o755, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [CWD, 32, 128, 0, 0, 0]),
        -2
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 35, [CWD, 0, 0x200, 0, 0, 0]),
        0
    );
}

#[test]
fn tmp_uses_ram_and_shares_the_case_workspace_lifetime() {
    use vfs::User;
    let mut image = sample();
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = -100isize as usize;
    HostUser::store(0, b"/tmp\0").unwrap();
    HostUser::store(16, b"/tmp/scratch\0").unwrap();
    HostUser::store(40, b"hello").unwrap();
    files
        .start_case(&mut fs, ext4::ROOT, Some("tmp-test"))
        .unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 0, 256, 0, 0, 0]),
        0
    );
    USER.with_borrow(|mem| {
        assert_eq!(
            u32::from_le_bytes(mem[272..276].try_into().unwrap()),
            0o041777
        )
    });
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0o302, 0o600, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 40, 5, 0, 0, 0]),
        5
    );
    files
        .start_case(&mut fs, ext4::ROOT, Some("tmp-test"))
        .unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [3, 56, 5, 0, 0, 0]),
        5
    );
    USER.with_borrow(|mem| assert_eq!(&mem[56..61], b"hello"));
    files.reset(&mut fs, ext4::ROOT);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0, 0, 0, 0]),
        -2
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]),
        3
    );
    assert_eq!(image.0, original);
}

#[test]
fn tmp_setup_keeps_lower_entries_and_propagates_lookup_errors() {
    use vfs::User;
    let mut image = sample();
    let dir = 3 * 4096;
    // A lower symlink named tmp can point to an existing workspace.
    image.0[dir + 6..dir + 11].copy_from_slice(b"\x03\x07tmp");
    let inode = 8192 + 2 * 256;
    put16(&mut image.0, inode, 0o120777);
    put32(&mut image.0, inode + 4, 1);
    put32(&mut image.0, inode + 0x20, 0);
    image.0[inode + 0x28] = b'/';
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(0, b"/tmp\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [(-100isize) as usize, 0, 32, 8, 0, 0]),
        1
    );
    USER.with_borrow(|mem| assert_eq!(mem[32], b'/'));
    put16(&mut image.0, dir + 4, 0);
    let mut broken = Ext4::open(&mut image).unwrap();
    assert_eq!(
        files.start_case(&mut broken, ext4::ROOT, None),
        Err(Error::CorruptMetadata)
    );
}

#[test]
fn workspace_retains_linked_files_only_in_matching_scope() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    HostUser::store(0, b"kept\0").unwrap();
    HostUser::store(16, b"bytes").unwrap();
    let cwd = -100isize as usize;
    files.start_case(&mut fs, 2, Some("group-musl")).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o600, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 5, 0, 0, 0]),
        5
    );
    files.start_case(&mut fs, 2, Some("group-musl")).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [3, 32, 5, 0, 0, 0]),
        -9
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [3, 32, 5, 0, 0, 0]),
        5
    );
    USER.with_borrow(|user| assert_eq!(&user[32..37], b"bytes"));
    files.start_case(&mut fs, 2, Some("group-glibc")).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]),
        -2
    );
}

#[test]
fn rename_preserves_open_files_cwd_and_lower_namespace() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
    for (address, name) in [
        (0, &b"from\0"[..]),
        (16, b"to\0"),
        (32, b"from/child\0"),
        (48, b"file\0"),
        (64, b"/moved\0"),
        (80, b"/to\0"),
    ] {
        HostUser::store(address, name).unwrap();
    }
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(56, [cwd, 16, 0o102, 0o600, 0, 0]), 4);
    assert_eq!(call(64, [4, 48, 4, 0, 0, 0]), 4);
    assert_eq!(call(276, [cwd, 0, cwd, 16, 1, 0]), -17);
    assert_eq!(call(38, [cwd, 0, cwd, 48, 0, 0]), -30);
    assert_eq!(call(38, [cwd, 0, cwd, 16, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 0, 0, 0, 0]), -2);
    assert_eq!(call(56, [cwd, 16, 0, 0, 0, 0]), 5);
    assert_eq!(call(63, [5, 96, 4, 0, 0, 0]), 0);
    assert_eq!(call(67, [4, 96, 4, 0, 0, 0]), 4);
    USER.with_borrow(|user| assert_eq!(&user[96..100], b"file"));

    assert_eq!(call(34, [cwd, 0, 0o700, 0, 0, 0]), 0);
    assert_eq!(call(34, [cwd, 32, 0o700, 0, 0, 0]), 0);
    assert_eq!(call(276, [cwd, 0, cwd, 32, 0, 0]), -22);
    assert_eq!(call(49, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(38, [cwd, 64, cwd, 80, 0, 0]), -2);
    HostUser::store(112, b"/from\0").unwrap();
    assert_eq!(call(38, [cwd, 112, cwd, 80, 0, 0]), -20);
    assert_eq!(call(38, [cwd, 112, cwd, 64, 0, 0]), 0);
    assert_eq!(call(17, [128, 32, 0, 0, 0, 0]), 13);
    USER.with_borrow(|user| assert_eq!(&user[128..141], b"/moved/child\0"));
}

// 空管道暂时没有数据与所有写端都已关闭，读者看到的结果不同。
// 保留一个写端副本，才能检查关闭原 fd 时是否过早产生 EOF。
#[test]
fn nonblocking_pipe_poll_and_duplicate_writer_lifetime() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, 2);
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

#[test]
fn blocking_pipe_retries_preserve_atomic_writes_and_signal_only_real_changes() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let mut call = |id, fd, ptr, len| {
        let before = files.pipe_generation();
        let value = files.syscall_may_block::<HostUser, _>(&mut fs, id, [fd, ptr, len, 0, 0, 0], 0);
        (value, files.pipe_generation() != before)
    };
    assert_eq!(call(59, 0, 0, 0), (Some(0), false));
    assert_eq!(call(25, 4, 1032, 0), (Some(65536), false));
    assert_eq!(call(25, 4, 1031, 4096), (Some(4096), true));
    assert_eq!(call(63, 3, 0, 1), (None, false));
    assert_eq!(call(64, 4, 0, 0), (Some(0), false));
    // Leave one byte of space; a two-byte writev must wait as a unit.
    for len in [1024, 1024, 1024, 1023] {
        assert_eq!(call(64, 4, 0, len), (Some(len as isize), true));
    }
    for (addr, value) in [(32, 128usize), (40, 1), (48, 160), (56, 1)] {
        HostUser::store(addr, &value.to_ne_bytes()).unwrap();
    }
    assert_eq!(call(66, 4, 32, 2), (None, false));
    assert_eq!(call(63, 3, 1024, 1), (Some(-14), false)); // Fault after peek.
    assert_eq!(call(63, 3, 0, 1), (Some(1), true));
    assert_eq!(call(66, 4, 32, 2), (Some(2), true));
    assert_eq!(call(64, 4, 0, 1), (None, false));
    assert_eq!(call(25, 4, 4, 0o4000), (Some(0), false));
    assert_eq!(call(64, 4, 0, 1), (Some(-11), false)); // O_NONBLOCK.
    assert_eq!(call(57, 3, 0, 0), (Some(0), true));
    assert_eq!(call(64, 4, 0, 1), (Some(-32), false)); // Reader closed.
}

#[test]
fn local_poll_detects_close_and_dup_over_only_in_the_waiting_table() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    // Keep fd 5 as a second reference to the read end in fd 3.
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 59, [0; 6]), 0);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 23, [3, 0, 0, 0, 0, 0]),
        5
    );
    HostUser::store(128, &[3, 0, 0, 0, 1, 0, 0, 0]).unwrap();
    assert_eq!(
        files.poll_ready::<HostUser>(128, 1, false),
        Ok((None, false))
    );
    let mut wait = files.local_poll_wait::<HostUser>(128);

    // Another pipe's transitions wake neither this fd nor its owning task.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 59, [16, 0, 0, 0, 0, 0]),
        0
    );
    HostUser::store(200, b"r").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [7, 200, 1, 0, 0, 0]),
        1
    );
    assert!(!wait.changed(&files));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [4, 200, 1, 0, 0, 0]),
        1
    );
    assert!(wait.changed(&files));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [3, 200, 1, 0, 0, 0]),
        1
    );
    assert!(!wait.changed(&files));

    // A fork's close leaves the parent's table and the shared pipe unchanged.
    files.fork_process(2, 3).unwrap();
    files.select_process(3).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert!(!wait.changed(&files));

    // Replacing fd 3 in the shared table makes the previously blocked read ready.
    files.select_process(2).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [0, 3, 0, 0, 0, 0]),
        3
    );
    assert!(wait.changed(&files));
    assert_eq!(
        files.poll_ready::<HostUser>(128, 1, false),
        Ok((Some(1), false))
    );
    USER.with_borrow(|user| assert_eq!(&user[134..136], &1u16.to_le_bytes()));

    // Restore the empty pipe and close just this number while fd 5 stays valid.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [5, 3, 0, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.poll_ready::<HostUser>(128, 1, false),
        Ok((None, false))
    );
    let mut wait = files.local_poll_wait::<HostUser>(128);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert!(wait.changed(&files));
    assert_eq!(
        files.poll_ready::<HostUser>(128, 1, false),
        Ok((Some(1), false))
    );
    USER.with_borrow(|user| assert_eq!(&user[134..136], &0x20u16.to_le_bytes()));
}

#[test]
fn pipe_readv_returns_partial_progress_and_retries_until_last_writer_closes() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let mut call = |id, fd, ptr, len| {
        let before = files.pipe_generation();
        let value = files.syscall_may_block::<HostUser, _>(&mut fs, id, [fd, ptr, len, 0, 0, 0], 0);
        (value, files.pipe_generation() != before)
    };
    for (addr, value) in [(32, 128usize), (40, 2), (48, 160), (56, 3)] {
        HostUser::store(addr, &value.to_ne_bytes()).unwrap();
    }
    HostUser::store(200, b"ok").unwrap();
    assert_eq!(call(59, 0, 0, 0), (Some(0), false));
    assert_eq!(call(23, 4, 0, 0), (Some(5), false));
    assert_eq!(call(64, 4, 200, 2), (Some(2), true));
    assert_eq!(call(65, 3, 32, 2), (Some(2), true));
    USER.with_borrow(|user| assert_eq!(&user[128..130], b"ok"));
    assert_eq!(call(65, 3, 32, 2), (None, false));
    assert_eq!(call(57, 4, 0, 0), (Some(0), false));
    assert_eq!(call(65, 3, 32, 2), (None, false));
    assert_eq!(call(57, 5, 0, 0), (Some(0), true));
    assert_eq!(call(65, 3, 32, 2), (Some(0), false)); // EOF is ready.
}

#[test]
fn seek_refreshes_the_task_snapshot_only_for_proc_descriptors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let args = [cwd, 0, 0, 0, 0, 0];
    HostUser::store(0, b"file\0").unwrap();
    let fd = files.syscall::<HostUser, _>(&mut fs, 56, args);
    assert!(fd >= 0);
    let seek = [fd as usize, 0, 0, 0, 0, 0];
    files.begin_lazy_proc();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 62, seek), 0);
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 57, seek), 0);
    files.begin_lazy_proc();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 62, seek), -9);

    // A reused descriptor must follow the new object, not its previous kind.
    HostUser::store(0, b"/proc/mounts\0").unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, args), fd);
    files.begin_lazy_proc();
    let first = files.syscall_may_block::<HostUser, _>(&mut fs, 62, seek, 1);
    assert_eq!(first, None);
    assert!(files.take_needs_proc_retry());
    files.mark_proc_fresh();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 62, seek), 0);
}

#[test]
fn proc_mounts_is_a_read_only_file_with_normal_fd_offsets() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(0, b"/proc\0").unwrap();
    HostUser::store(16, b"mounts\0").unwrap();
    HostUser::store(32, b"/proc/new\0").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    let dir = call(56, [cwd, 0, 0o200000, 0, 0, 0]);
    assert!(dir >= 0);
    let dir = dir as usize;
    assert_eq!(call(56, [dir, 16, 1, 0, 0, 0]), -30);
    assert_eq!(call(56, [cwd, 32, 0o101, 0o600, 0, 0]), -30);
    let fd = call(56, [dir, 16, 0, 0, 0, 0]);
    assert!(fd >= 0);
    let fd = fd as usize;
    let expected = b"/dev/vda / ext4 ro 0 0\nproc /proc proc ro 0 0\n";
    assert_eq!(call(63, [fd, 256, 5, 0, 0, 0]), 5);
    assert_eq!(
        call(63, [fd, 261, 128, 0, 0, 0]),
        (expected.len() - 5) as isize
    );
    assert_eq!(call(63, [fd, 400, 128, 0, 0, 0]), 0);
    USER.with_borrow(|user| assert_eq!(&user[256..256 + expected.len()], expected));
    assert_eq!(call(62, [fd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(63, [fd, 400, 128, 0, 0, 0]), expected.len() as isize);
    assert_eq!(call(35, [dir, 16, 0, 0, 0, 0]), -30);
}

#[test]
fn statfs_reports_the_mounted_ext4_capacity_separately_from_proc() {
    use vfs::User;
    let mut image = sample();
    let sb = &mut image.0[1024..2048];
    put32(sb, 0x08, 2); // Reserved blocks.
    put32(sb, 0x0c, 6); // Free blocks, including reserved blocks.
    put32(sb, 0x10, 4); // Free inodes.
    put32(sb, 0x248, 3); // Metadata overhead in clusters. One cluster is one block here.
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(0, b"/\0").unwrap();
    HostUser::store(16, b"/proc/mounts\0").unwrap();
    HostUser::store(32, b"/absent\0").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert!(vfs::FileState::handles(43));
    assert_eq!(call(43, [0, 128, 0, 0, 0, 0]), 0);
    assert_eq!(call(43, [16, 256, 0, 0, 0, 0]), 0);
    let proc_fd = call(56, [(-100isize) as usize, 16, 0, 0, 0, 0]);
    assert!(proc_fd >= 0);
    assert_eq!(call(44, [proc_fd as usize, 512, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| assert_eq!(&user[256..376], &user[512..632]));
    assert_eq!(call(44, [usize::MAX, 512, 0, 0, 0, 0]), -9);
    assert_eq!(call(43, [32, 128, 0, 0, 0, 0]), -2);
    assert_eq!(call(43, [0, 1020, 0, 0, 0, 0]), -14);
    USER.with_borrow(|user| {
        let word = |pos: usize| u64::from_le_bytes(user[pos..pos + 8].try_into().unwrap());
        assert_eq!((word(128), word(136)), (0xef53, 4096));
        assert_eq!((word(144), word(152), word(160)), (13, 6, 4));
        assert_eq!((word(168), word(176)), (8, 4));
        assert_eq!((word(256), word(272)), (0x9fa0, 0));
    });
}

#[test]
fn proc_mount_shadows_a_lower_entry_and_enumerates_once() {
    use vfs::User;
    // This test checks the exact root cookies on a disk without /dev.
    // Other suites attach a persistent RTC overlay to their shared state.
    static mut POOL: vfs::FilePages = vfs::FilePages::new();
    // SAFETY: this fixture exclusively owns POOL under its own mutex.
    static RAM: vfs::RamStorage =
        unsafe { vfs::RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    static FILES: std::sync::Mutex<vfs::FileState> =
        std::sync::Mutex::new(vfs::FileState::new(&RAM));
    let mut image = sample();
    // Place a real file named "proc" in the synthetic EXT4 root.
    image.0[3 * 4096 + 8..3 * 4096 + 12].copy_from_slice(b"proc");
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(0, b"/\0").unwrap();
    HostUser::store(16, b"proc\0").unwrap();

    let root =
        files.syscall::<HostUser, _>(&mut fs, 56, [(-100isize) as usize, 0, 0o200000, 0, 0, 0]);
    assert!(root >= 0);
    let dir = files.syscall::<HostUser, _>(&mut fs, 56, [root as usize, 16, 0o200000, 0, 0, 0]);
    assert!(dir >= 0);

    HostUser::store(48, b"sys/kernel\0").unwrap();
    let kernel = files.syscall::<HostUser, _>(&mut fs, 56, [dir as usize, 48, 0o200000, 0, 0, 0]);
    assert!(kernel >= 0);
    let mut entries = |fd: usize, expected: &[(&[u8], u8)]| {
        for &(name, kind) in expected {
            // Give each call exactly one record to exercise the directory cookie.
            let capacity = (19 + name.len() + 1).next_multiple_of(8);
            let n = files.syscall::<HostUser, _>(&mut fs, 61, [fd, 128, capacity, 0, 0, 0]);
            assert_eq!(n, capacity as isize);
            USER.with_borrow(|user| {
                assert_eq!(user[128 + 18], kind);
                assert_eq!(&user[128 + 19..128 + 19 + name.len()], name);
            });
        }
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 61, [fd, 128, 64, 0, 0, 0]),
            0
        );
    };
    entries(
        root as usize,
        &[(b"proc", 4), (b"tmp", 4), (b"etc", 4), (b"boot", 4)],
    );
    entries(
        dir as usize,
        &[
            (b".", 4),
            (b"..", 4),
            (b"mounts", 8),
            (b"sys", 4),
            (b"cpuinfo", 8),
            (b"version", 8),
            (b"filesystems", 8),
            (b"cgroups", 8),
        ],
    );
    entries(
        kernel as usize,
        &[(b".", 4), (b"..", 4), (b"pid_max", 8), (b"tainted", 8)],
    );
    HostUser::store(32, b"meminfo\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [dir as usize, 32, 0, 0, 0, 0]),
        -2
    );
}

#[test]
fn ram_device_nodes_keep_type_and_device_number_separate_from_driver_access() {
    use vfs::User;
    const CWD: usize = -100isize as usize;
    static mut POOL: vfs::FilePages = vfs::FilePages::new();
    static RAM: vfs::RamStorage =
        unsafe { vfs::RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    static DEVICE_FILES: std::sync::Mutex<vfs::FileState> =
        std::sync::Mutex::new(vfs::FileState::new(&RAM));
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = DEVICE_FILES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.attach_rtc(&mut fs, || None).unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    for (address, name) in [(0, b"/tmp/zero-alias\0".as_slice()), (32, b"/tmp/blk\0")] {
        HostUser::store(address, name).unwrap();
    }
    assert_eq!(call(33, [CWD, 0, 0o020666, 0x105, 0, 0]), 0);
    let fd = call(56, [CWD, 0, 2, 0, 0, 0]);
    assert!(fd >= 0);
    let fd = fd as usize;
    HostUser::store(256, &[0x5a; 4]).unwrap();
    assert_eq!(call(63, [fd, 256, 4, 0, 0, 0]), 4);
    USER.with_borrow(|user| assert_eq!(&user[256..260], &[0; 4]));
    assert_eq!(call(46, [fd, 1, 0, 0, 0, 0]), -22);
    assert_eq!(call(80, [fd, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u32::from_le_bytes(user[272..276].try_into().unwrap()) & 0xf000,
            0x2000
        );
        assert_eq!(
            u64::from_le_bytes(user[288..296].try_into().unwrap()),
            0x105
        );
    });
    // Use the same major and minor bits as the character driver, plus a
    // high minor byte, to check statx and ensure block opens require a driver.
    assert_eq!(call(33, [CWD, 32, 0o060600, 0x0100_0105, 0, 0]), 0);
    assert_eq!(call(56, [CWD, 32, 0, 0, 0, 0]), -6);
    assert_eq!(call(291, [CWD, 32, 0, 0x7ff, 256, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u16::from_le_bytes(user[284..286].try_into().unwrap()) & 0xf000,
            0x6000
        );
        assert_eq!(u32::from_le_bytes(user[384..388].try_into().unwrap()), 1);
        assert_eq!(
            u32::from_le_bytes(user[388..392].try_into().unwrap()),
            0x1005
        );
    });
}

#[test]
fn ofd_record_lock_survives_dup_and_reports_a_description_as_its_owner() {
    use vfs::User;
    const CWD: usize = -100isize as usize;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(0, b"/tmp/ofd\0").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let owner = call(56, [CWD, 0, 0o102, 0o600, 0, 0]) as usize;
    let duplicate = call(23, [owner, 0, 0, 0, 0, 0]) as usize;
    let separate = call(56, [CWD, 0, 2, 0, 0, 0]) as usize;
    let mut record = [0; 32];
    record[0] = 1; // F_WRLCK
    HostUser::store(128, &record).unwrap();
    assert_eq!(call(25, [owner, 37, 128, 0, 0, 0]), 0);
    assert_eq!(call(57, [owner, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(25, [separate, 6, 128, 0, 0, 0]), -11);
    assert_eq!(call(25, [separate, 36, 128, 0, 0, 0]), 0);
    USER.with_borrow(|user| assert_eq!(&user[152..156], &(-1i32).to_le_bytes()));
    assert_eq!(call(25, [separate, 37, 128, 0, 0, 0]), -22);
    assert_eq!(call(57, [duplicate, 0, 0, 0, 0, 0]), 0);
    HostUser::store(128, &record).unwrap();
    assert_eq!(call(25, [separate, 37, 128, 0, 0, 0]), 0);
}

#[test]
fn proc_describes_the_la_task_and_keeps_an_open_pid_distinct_from_a_reused_slot() {
    use vfs::User;
    const CWD: usize = (-100isize) as usize;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.proc_exec(
        0,
        "/musl/busybox",
        [b"/musl/busybox".as_slice(), b"sh", b"a script.sh"],
    );
    files.proc_task(0, (11, 1), (1, 1), (b'S', 1), 34, 9);
    files.proc_fork(0, 1);
    files.proc_task(1, (17, 11), (1, 1), (b'R', 3), 0, 53);
    let mut target = linux_credentials::Credentials::ROOT;
    target.uid = linux_credentials::Ids {
        real: 1001,
        effective: 1002,
        saved: 1003,
        fs: 1004,
    };
    target.gid = linux_credentials::Ids {
        real: 101,
        effective: 102,
        saved: 103,
        fs: 104,
    };
    target.effective = 0;
    target.permitted = 0;
    files.proc_credentials(1, target, false);
    assert_eq!(files.can_read_maps(17), Ok(true)); // CAP_SYS_PTRACE
    files.credentials = target;
    assert_eq!(files.can_read_maps(17), Ok(false));
    assert_eq!(files.can_read_maps(1234), Err(-2));
    files.credentials = linux_credentials::Credentials::ROOT;
    HostUser::store(0, b"/proc/17/stat\0").unwrap();
    HostUser::store(40, b"/proc/17/cmdline\0").unwrap();
    HostUser::store(80, b"/proc/11/cmdline\0").unwrap();
    HostUser::store(112, b"/proc/17/status\0").unwrap();
    HostUser::store(144, b"/proc/17/mounts\0").unwrap();
    HostUser::store(176, b"/proc/mounts\0").unwrap();
    let mut syscall =
        |files: &mut vfs::FileState, id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let stat = syscall(&mut files, 56, [CWD, 0, 0, 0, 0, 0]) as usize;
    let args = syscall(&mut files, 56, [CWD, 40, 0, 0, 0, 0]) as usize;
    let parent = syscall(&mut files, 56, [CWD, 80, 0, 0, 0, 0]) as usize;
    let status = syscall(&mut files, 56, [CWD, 112, 0, 0, 0, 0]) as usize;
    let mounts = syscall(&mut files, 56, [CWD, 144, 0, 0, 0, 0]) as usize;
    let global_mounts = syscall(&mut files, 56, [CWD, 176, 0, 0, 0, 0]) as usize;
    let inherited = b"/musl/busybox\0sh\0a script.sh\0";
    assert_eq!(syscall(&mut files, 63, [args, 256, 5, 0, 0, 0]), 5);
    assert_eq!(
        syscall(&mut files, 63, [args, 261, 128, 0, 0, 0]),
        (inherited.len() - 5) as isize
    );
    USER.with_borrow(|user| assert_eq!(&user[256..256 + inherited.len()], inherited));

    let text = b"Name:\tbusybox\nState:\tR (running)\nTgid:\t17\nPid:\t17\nPPid:\t11\n\
          Uid:\t1001\t1002\t1003\t1004\nGid:\t101\t102\t103\t104\nGroups:\t\nThreads:\t3\n\
          Cpus_allowed:\t1\nCpus_allowed_list:\t0\nMems_allowed:\t1\nMems_allowed_list:\t0\n\
          CapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\n";
    let mut text = text.to_vec();
    text.extend_from_slice(
        format!(
            "CapBnd:\t{:016x}\n",
            linux_credentials::Credentials::ROOT.bounding
        )
        .as_bytes(),
    );
    assert_eq!(syscall(&mut files, 63, [status, 256, 7, 0, 0, 0]), 7);
    assert_eq!(
        syscall(&mut files, 63, [status, 263, 384, 0, 0, 0]),
        (text.len() - 7) as isize
    );
    assert_eq!(syscall(&mut files, 63, [status, 256, 128, 0, 0, 0]), 0);
    USER.with_borrow(|user| assert_eq!(&user[256..256 + text.len()], text));
    assert_eq!(syscall(&mut files, 80, [status, 512, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        assert_eq!(
            u32::from_le_bytes(user[528..532].try_into().unwrap()),
            0o100444
        );
        assert_eq!(u64::from_le_bytes(user[560..568].try_into().unwrap()), 0);
    });
    let count = syscall(&mut files, 67, [mounts, 256, 100, 5, 0, 0]);
    assert!(count > 0);
    assert_eq!(
        syscall(&mut files, 67, [global_mounts, 384, 100, 5, 0, 0]),
        count
    );
    USER.with_borrow(|user| {
        let count = count as usize;
        assert_eq!(&user[256..256 + count], &user[384..384 + count]);
    });

    // Exec replaces the child's command, preserving its PID and its parent's argv.
    files.proc_exec(1, "./busybox", [b"./busybox".as_slice(), b"ps"]);
    let new_args = b"./busybox\0ps\0";
    assert_eq!(
        syscall(&mut files, 67, [args, 256, 128, 0, 0, 0]),
        new_args.len() as isize
    );
    USER.with_borrow(|user| assert_eq!(&user[256..256 + new_args.len()], new_args));
    assert_eq!(
        syscall(&mut files, 63, [parent, 256, 128, 0, 0, 0]),
        inherited.len() as isize
    );
    USER.with_borrow(|user| assert_eq!(&user[256..256 + inherited.len()], inherited));

    files.proc_priority(Some(1), -7, 0);
    let n = syscall(&mut files, 67, [stat, 128, 800, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|user| {
        let stat = std::str::from_utf8(&user[128..128 + n as usize]).unwrap();
        let fields: Vec<_> = stat.split_ascii_whitespace().collect();
        assert_eq!(&fields[17..19], &["13", "-7"]);
        assert_eq!(&fields[39..41], &["0", "0"]);
    });

    files.proc_priority(Some(1), -7, 30);
    files.proc_task(1, (17, 11), (17, 17), (b'Z', 1), 19, 53);
    let n = syscall(&mut files, 63, [stat, 128, 800, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|user| {
        let stat = std::str::from_utf8(&user[128..128 + n as usize]).unwrap();
        let fields: Vec<_> = stat.split_ascii_whitespace().collect();
        assert_eq!(&fields[..6], &["17", "(busybox)", "Z", "11", "17", "17"]);
        assert_eq!((fields[13], fields[21]), ("19", "53"));
        assert_eq!(&fields[17..19], &["-31", "-7"]);
        assert_eq!(&fields[39..41], &["30", "1"]);
    });
    assert_eq!(syscall(&mut files, 67, [args, 256, 128, 0, 0, 0]), 0);

    files.proc_task(1, (0, 0), (1, 1), (0, 1), 0, 0);
    files.proc_exec(1, "/new", [b"replacement".as_slice()]);
    files.proc_task(1, (123, 11), (1, 1), (b'R', 1), 0, 75);
    assert_eq!(syscall(&mut files, 56, [CWD, 40, 0, 0, 0, 0]), -2);
    assert!(syscall(&mut files, 67, [args, 256, 128, 0, 0, 0]) <= 0);
    assert_eq!(syscall(&mut files, 67, [status, 256, 128, 0, 0, 0]), -2);
    assert_eq!(syscall(&mut files, 67, [mounts, 256, 128, 0, 0, 0]), -2);
}

#[test]
fn proc_meminfo_tracks_ram_file_pages_and_matches_sysinfo() {
    use vfs::User;
    use vfs::memory::MemoryPages;
    const CWD: usize = (-100isize) as usize;
    // Keep a separate LA-like FileState; other host tests exercise the VFS
    // without an architecture VM provider. Only this mutex accesses its pool.
    static mut POOL: vfs::FilePages = vfs::FilePages::new();
    static RAM: vfs::RamStorage =
        unsafe { vfs::RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    static LA_FILES: std::sync::Mutex<vfs::FileState> =
        std::sync::Mutex::new(vfs::FileState::new(&RAM).with_vm_memory(|| MemoryPages {
            total: 5,
            free: 3,
            shared: 1,
            cached: 1,
        }));
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = LA_FILES.lock().unwrap_or_else(|err| err.into_inner());
    files
        .start_with_config(&mut fs, ext4::ROOT, None, &[])
        .unwrap();
    let empty = files.memory();
    assert_eq!(
        (empty.total - empty.free, empty.shared, empty.cached),
        (2, 1, 1)
    );
    files.reset(&mut fs, ext4::ROOT);
    let mut call =
        |files: &mut vfs::FileState, id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let mut seed_pages = 0usize;
    for path in [
        b"/etc/passwd\0".as_slice(),
        b"/etc/group\0".as_slice(),
        b"/boot/config-4.15.0-nailong\0".as_slice(),
    ] {
        HostUser::store(64, path).unwrap();
        assert_eq!(call(&mut files, 79, [CWD, 64, 256, 0, 0, 0]), 0);
        let size = USER.with_borrow(|user| u64::from_le_bytes(user[304..312].try_into().unwrap()));
        assert!(size > 0);
        seed_pages += usize::try_from(size.div_ceil(4096)).unwrap();
    }
    assert_eq!(seed_pages, 3);
    HostUser::store(0, b"/proc/meminfo\0").unwrap();
    HostUser::store(20, b"/proc\0").unwrap();
    HostUser::store(32, b"temporary\0").unwrap();
    let before = files.memory();
    assert_eq!(before.free, empty.free - seed_pages);
    assert_eq!(
        (before.total - before.free, before.shared, before.cached),
        (2 + seed_pages, 1 + seed_pages, 1 + seed_pages)
    );
    let dir = call(&mut files, 56, [CWD, 20, 0o200000, 0, 0, 0]);
    assert!(dir >= 0);
    let n = call(&mut files, 61, [dir as usize, 256, 512, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|user| {
        assert!(
            user[256..256 + n as usize]
                .windows(8)
                .any(|s| s == b"meminfo\0")
        )
    });
    assert_eq!(call(&mut files, 56, [CWD, 0, 1, 0, 0, 0]), -30);
    let mem = call(&mut files, 56, [CWD, 0, 0, 0, 0, 0]);
    let file = call(&mut files, 56, [CWD, 32, 0o102, 0o600, 0, 0]);
    assert!(mem >= 0 && file >= 0);
    let (mem, file) = (mem as usize, file as usize);
    assert_eq!(call(&mut files, 64, [file, 32, 1, 0, 0, 0]), 1);
    let pages = files.memory();
    assert_eq!((pages.total, pages.free), (before.total, before.free - 1));
    assert_eq!(
        (pages.shared, pages.cached),
        (before.shared + 1, before.cached + 1)
    );

    // BusyBox combines LP64 sysinfo page counts with KiB fields in meminfo.
    let info = pages.sysinfo(19, 3);
    let word = |offset| u64::from_le_bytes(info[offset..offset + 8].try_into().unwrap()) as usize;
    assert_eq!(
        (word(0), word(32), word(40), word(48)),
        (19, pages.total, pages.free, pages.shared)
    );
    assert_eq!((word(56), word(64), word(72)), (0, 0, 0));
    assert_eq!(u16::from_le_bytes(info[80..82].try_into().unwrap()), 3);
    assert_eq!(u32::from_le_bytes(info[104..108].try_into().unwrap()), 4096);

    assert_eq!(call(&mut files, 63, [mem, 256, 7, 0, 0, 0]), 7);
    let n = call(&mut files, 63, [mem, 263, 512, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|user| {
        let text = std::str::from_utf8(&user[256..263 + n as usize]).unwrap();
        for (key, count) in [
            ("MemTotal", pages.total),
            ("MemFree", pages.free),
            ("MemAvailable", pages.free),
            ("Shmem", pages.shared),
            ("Cached", pages.cached),
        ] {
            assert!(
                text.lines()
                    .any(|line| line == format!("{key}: {} kB", count * 4))
            );
        }
    });
    assert_eq!(call(&mut files, 63, [mem, 256, 1, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 35, [CWD, 32, 0, 0, 0, 0]), 0);
    assert_eq!(files.memory().free, pages.free); // Still open after unlink.
    assert_eq!(call(&mut files, 57, [file, 0, 0, 0, 0, 0]), 0);
    let after = files.memory();
    assert_eq!(
        (after.free, after.shared, after.cached),
        (before.free, before.shared, before.cached)
    );
    files.reset(&mut fs, ext4::ROOT);
    let reinitialized = files.memory();
    assert_eq!(
        (
            reinitialized.total,
            reinitialized.free,
            reinitialized.shared,
            reinitialized.cached
        ),
        (before.total, before.free, before.shared, before.cached)
    );
}

#[test]
fn rtc_reads_the_clock_through_real_descriptors_and_preserves_disk_children() {
    use vfs::User;
    const CWD: usize = (-100isize) as usize;
    const RD_TIME: usize = 0x8024_7009;
    thread_local! {
        static SAMPLE: std::cell::Cell<Option<[u8;36]>> = const { std::cell::Cell::new(None) };
    }
    static mut POOL: vfs::FilePages = vfs::FilePages::new();
    // SAFETY: only this test uses the pool and all access goes through this mutex.
    static RAM: vfs::RamStorage =
        unsafe { vfs::RamStorage::new(&mut *core::ptr::addr_of_mut!(POOL)) };
    static RTC_FILES: std::sync::Mutex<vfs::FileState> =
        std::sync::Mutex::new(vfs::FileState::new(&RAM));
    let mut files = RTC_FILES.lock().unwrap_or_else(|err| err.into_inner());
    let read_clock = || SAMPLE.with(std::cell::Cell::get);
    for disk_has_dev in [false, true] {
        let mut image = sample();
        if disk_has_dev {
            // Split the existing root entry, add /dev (inode 4, block 6) and
            // place a link to the original file there under the name "note".
            let root = 3 * 4096;
            put16(&mut image.0, root + 4, 12);
            put32(&mut image.0, root + 12, 4);
            put16(&mut image.0, root + 16, 4084);
            image.0[root + 18..root + 23].copy_from_slice(b"\x03\x02dev");
            let table = 2 * 4096;
            image
                .0
                .copy_within(table + 256..table + 512, table + 3 * 256);
            put32(&mut image.0, table + 3 * 256 + 0x3c, 6);
            let dir = 6 * 4096;
            put32(&mut image.0, dir, 3);
            put16(&mut image.0, dir + 4, 4096);
            image.0[dir + 6..dir + 12].copy_from_slice(b"\x04\x01note");
        }
        let mut fs = Ext4::open(&mut image).unwrap();
        files.attach_rtc(&mut fs, read_clock).unwrap();
        files.reset(&mut fs, ext4::ROOT);
        let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
        HostUser::store(0, b"/dev/rtc0\0").unwrap();
        HostUser::store(32, b"/dev\0").unwrap();
        HostUser::store(64, b"rtc0\0").unwrap();
        HostUser::store(96, b"/file\0").unwrap();
        HostUser::store(128, b"note\0").unwrap();
        let dev = call(56, [CWD, 32, 0o200000, 0, 0, 0]);
        assert!(dev >= 0);
        let size = call(61, [dev as usize, 400, 512, 0, 0, 0]);
        assert!(size > 0);
        USER.with_borrow(|mem| {
            let mut data = &mem[400..400 + size as usize];
            let mut rtc_count = 0;
            let mut zero_count = 0;
            let mut notes = 0;
            while !data.is_empty() {
                let len = u16::from_le_bytes(data[16..18].try_into().unwrap()) as usize;
                assert!((20..=data.len()).contains(&len));
                let name = data[19..len].split(|&byte| byte == 0).next().unwrap();
                if name == b"rtc0" {
                    assert_eq!(data[18], 2); // DT_CHR
                    rtc_count += 1;
                }
                if name == b"zero" {
                    assert_eq!(data[18], 2); // DT_CHR
                    zero_count += 1;
                }
                notes += usize::from(name == b"note");
                data = &data[len..];
            }
            assert_eq!(
                (rtc_count, zero_count, notes),
                (1, 1, usize::from(disk_has_dev))
            );
        });
        if disk_has_dev {
            assert!(call(56, [dev as usize, 128, 0, 0, 0, 0]) >= 0);
        }
        let abs = call(56, [CWD, 0, 0, 0, 0, 0]);
        let rel = call(56, [dev as usize, 64, 0, 0, 0, 0]);
        let plain = call(56, [CWD, 96, 0, 0, 0, 0]);
        assert!(abs >= 0 && rel >= 0 && plain >= 0);
        let copy = call(23, [abs as usize, 0, 0, 0, 0, 0]);
        assert!(copy >= 0);
        assert_eq!(call(57, [abs as usize, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(29, [abs as usize, RD_TIME, 256, 0, 0, 0]), -9);
        assert_eq!(call(29, [plain as usize, RD_TIME, 256, 0, 0, 0]), -25);
        assert_eq!(call(29, [copy as usize, 0xdead, 256, 0, 0, 0]), -25);
        SAMPLE.set(Some([0x3c; 36]));
        HostUser::store(255, &[0xa5; 38]).unwrap();
        // The disk musl ioctl wrapper sign-extends the 32-bit request in $a1.
        let musl_request = RD_TIME as i32 as isize as usize;
        assert_eq!(call(29, [copy as usize, musl_request, 256, 0, 0, 0]), 0);
        USER.with_borrow(|mem| {
            assert_eq!((mem[255], mem[292]), (0xa5, 0xa5));
            assert_eq!(&mem[256..292], &[0x3c; 36]);
        });
        assert_eq!(call(29, [rel as usize, RD_TIME, 1000, 0, 0, 0]), -14);
        SAMPLE.set(None);
        assert_eq!(call(29, [rel as usize, RD_TIME, 256, 0, 0, 0]), -5);
    }
}

#[test]
fn proc_exe_tracks_the_resolved_file_through_fork_rename_unlink_and_exec() {
    use vfs::User;
    let mut image = sample_with_disk_link();
    put16(&mut image.0, 8192 + 2 * 256, 0o100755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = -100isize as usize;
    for (ptr, bytes) in [
        (0, b"/tmp/live\0".as_slice()),
        (40, b"/tmp/alias\0"),
        (80, b"/tmp/moved\0"),
        (120, b"/proc/self/exe\0"),
        (160, b"/proc/52/exe\0"),
        (200, b"/proc/self\0"),
        (240, b"ELF-A"),
        (280, b"/proc/self/exe/tail\0"),
    ] {
        HostUser::store(ptr, bytes).unwrap();
    }
    macro_rules! sys {
        ($id:expr,$a:expr,$b:expr,$c:expr,$d:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$a, $b, $c, $d, 0, 0])
        };
    }
    macro_rules! link {
        ($ptr:expr,$target:expr) => {{
            let want = $target;
            assert_eq!(sys!(78, cwd, $ptr, 512, 128), want.len() as isize);
            USER.with_borrow(|m| assert_eq!(&m[512..512 + want.len()], want));
        }};
    }
    assert_eq!(sys!(56, cwd, 0, 66, 0o755), 3);
    assert_eq!(sys!(64, 3, 240, 5, 0), 5);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    assert_eq!(sys!(36, 0, cwd, 40, 0), 0);
    let exe = files.exec_identity(&mut fs, "/tmp/alias").unwrap();
    // Initial executable registration can precede first process selection.
    files.set_exec_identity(exe, None);
    files.select_process(41).unwrap();
    link!(200, b"41");
    link!(120, b"/tmp/live");
    assert_eq!(sys!(56, cwd, 280, 0, 0), -20);
    files.fork_process(41, 52).unwrap();
    link!(160, b"/tmp/live");
    assert_eq!(sys!(38, cwd, 0, cwd, 80), 0);
    link!(120, b"/tmp/moved");
    link!(160, b"/tmp/moved");
    assert_eq!(sys!(35, cwd, 80, 0, 0), 0);
    link!(120, b"/tmp/moved (deleted)");
    // Reusing the previous path must not change what execve opens via proc.
    assert_eq!(sys!(56, cwd, 80, 66, 0o755), 3);
    assert_eq!(sys!(57, 3, 0, 0, 0), 0);
    let mut data = [0; 5];
    assert_eq!(files.read_exec(&mut fs, "/proc/self/exe", &mut data), Ok(5));
    assert_eq!(&data, b"ELF-A");
    let held = files.exec_identity(&mut fs, "/proc/self/exe").unwrap();
    files.set_exec_identity(held, None);
    files.select_process(52).unwrap();
    link!(200, b"52");
    let replacement = files.exec_identity(&mut fs, "/link").unwrap();
    files.set_exec_identity(replacement, None);
    link!(120, b"/file");
    files.select_process(41).unwrap();
    link!(120, b"/tmp/moved (deleted)");
    link!(160, b"/file");
    files.exit_process(52);
    files.select_process(41).unwrap();
    assert_eq!(sys!(78, cwd, 160, 512, 128), -2);
    // LA may reuse the dead child's descriptor-table slot while it still
    // has a zombie in the scheduler. The next child's exe belongs to PID 53.
    files.fork_process(41, 53).unwrap();
    files.proc_task(0, (41, 1), (1, 1), (b'R', 1), 0, 0);
    files.proc_task(1, (52, 41), (1, 1), (b'Z', 1), 0, 0);
    files.proc_task(2, (53, 41), (1, 1), (b'R', 1), 0, 0);
    files.select_process(53).unwrap();
    HostUser::store(320, b"/proc/53/exe\0").unwrap();
    link!(320, b"/tmp/moved (deleted)");
    link!(200, b"53");
    assert_eq!(sys!(78, cwd, 160, 512, 128), -2);
    files.exit_process(53);
    files.exit_process(41);
}

#[test]
fn ram_symlinkat_readlink_and_exec_follow_ext4_and_ram_names() {
    use vfs::User;
    let mut image = sample_with_disk_link();
    put16(&mut image.0, 8192 + 2 * 256, 0o100755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = -100isize as usize;
    for (p, value) in [
        (0, b"tools\0".as_slice()),
        (32, b"../link\0"),
        (64, b"cmd\0"),
        (96, b"/tools/cmd\0"),
        (128, b"other\0"),
        (160, b"missing\0"),
        (192, b"/cycle\0"),
    ] {
        HostUser::store(p, value).unwrap();
    }
    assert!(vfs::FileState::handles(36));
    // A relative target resolves from the directory containing the link.
    // The second hop is a fast EXT4 link to the original executable inode.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [32, 3, 64, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [32, 3, 64, 0, 0, 0]),
        -17
    );
    HostUser::store(256, b"zzzz").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [3, 64, 256, 3, 0, 0]),
        3
    );
    USER.with_borrow(|m| assert_eq!(&m[256..260], b"../z"));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [3, 64, 256, 0, 0, 0]),
        -22
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [3, 64, 1024, 3, 0, 0]),
        -14
    );
    let count = files.syscall::<HostUser, _>(&mut fs, 61, [3, 256, 512, 0, 0, 0]);
    assert!(count > 0);
    USER.with_borrow(|m| {
        let bytes = &m[256..256 + count as usize];
        assert!(bytes.windows(5).any(|window| window == b"\x0acmd\0")); // DT_LNK
    });
    let mut direct = [0; 5000];
    let mut via_link = [0; 5000];
    assert_eq!(files.read_exec(&mut fs, "/file", &mut direct), Ok(5000));
    assert_eq!(
        files.read_exec(&mut fs, "/tools/cmd", &mut via_link),
        Ok(5000)
    );
    assert_eq!(direct, via_link);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [96, cwd, 128, 0, 0, 0]),
        0
    );
    assert_eq!(files.read_exec(&mut fs, "other", &mut via_link), Ok(5000));
    // Dangling links still retain readable target bytes. Cycles stop at ELOOP.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 35, [3, 64, 0, 0, 0, 0]),
        0
    );
    assert_eq!(files.read_exec(&mut fs, "other", &mut via_link), Err(-2));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [160, 3, 64, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [3, 64, 256, 128, 0, 0]),
        7
    );
    USER.with_borrow(|m| assert_eq!(&m[256..263], b"missing"));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [192, cwd, 192, 0, 0, 0]),
        0
    );
    assert_eq!(files.read_exec(&mut fs, "/cycle", &mut via_link), Err(-40));
}

#[test]
fn failed_symlinkat_creation_does_not_publish_an_empty_link() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    let cwd = -100isize as usize;
    for (addr, name) in [(0, b"a\0"), (2, b"b\0"), (4, b"c\0")] {
        HostUser::store(addr, name).unwrap();
    }
    let space = files.memory().free * 4096;
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o600, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 47, [3, 1, 0, space, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [0, cwd, 4, 0, 0, 0]),
        -28
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 78, [cwd, 4, 16, 4, 0, 0]),
        -2
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 46, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 36, [0, cwd, 4, 0, 0, 0]),
        0
    );
}

#[test]
fn core_replacement_is_atomic_and_leaves_lower_files_and_open_inodes_alone() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o040755);
    image.0[3 * 4096 + 8..3 * 4096 + 12].copy_from_slice(b"core");
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    assert_eq!(files.write_core(&mut fs, b"lower"), Err(-30));

    let cwd = -100isize as usize;
    HostUser::store(0, b"work\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 34, [cwd, 0, 0o700, 0, 0, 0]),
        0
    );
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 49, [0; 6]), 0);
    files.write_core(&mut fs, b"first").unwrap();
    HostUser::store(0, b"core\0").unwrap();
    let open_core = [cwd, 0, 0, 0, 0, 0];
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open_core), 3);
    // Exhaust the pages with the staging write, while the old inode is open.
    let available = files.memory().free * 4096;
    assert_eq!(files.write_core(&mut fs, &vec![0; available + 1]), Err(-28));
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open_core), 4);
    files.write_core(&mut fs, b"new").unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open_core), 5);
    for (fd, expected) in [(3, &b"first"[..]), (4, &b"first"[..]), (5, &b"new"[..])] {
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 63, [fd, 32, 16, 0, 0, 0]),
            expected.len() as isize
        );
        USER.with_borrow(|user| assert_eq!(&user[32..32 + expected.len()], expected));
    }
}

#[test]
fn sparse_file_offsets_and_short_writes_preserve_pages_on_enospc() {
    use vfs::User;
    const PAGE: usize = 4096;
    const LARGE: usize = 1 << 40;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let capacity = files.memory().free * PAGE;
    let cwd = -100isize as usize;
    HostUser::store(0, b"file-a\0file-b\0").unwrap();
    HostUser::store(32, b"abc").unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 0, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call(56, [cwd, 7, 0o102, 0o600, 0, 0]), 4);

    // One allocated page at a 1 TiB offset, with zeroes in the preceding hole.
    assert_eq!(call(68, [3, 32, 3, LARGE, 0, 0]), 3);
    assert_eq!(call(67, [3, 48, 5, LARGE - 2, 0, 0]), 5);
    USER.with_borrow(|user| assert_eq!(&user[48..53], b"\0\0abc"));
    assert_eq!(call(80, [3, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|user| {
        let word = |offset| u64::from_le_bytes(user[offset..offset + 8].try_into().unwrap());
        assert_eq!(word(128 + 48), (LARGE + 3) as u64); // st_size
        assert_eq!(word(128 + 64), 8); // st_blocks in 512-byte units
    });

    assert_eq!(call(62, [3, LARGE - 1, 3, 0, 0, 0]), LARGE as isize);
    assert_eq!(call(62, [3, LARGE - 1, 4, 0, 0, 0]), (LARGE - 1) as isize);
    assert_eq!(call(62, [3, LARGE, 4, 0, 0, 0]), (LARGE + 3) as isize);
    assert_eq!(call(62, [3, LARGE + 3, 3, 0, 0, 0]), -6);
    assert_eq!(call(62, [3, usize::MAX, 3, 0, 0, 0]), -6);

    // Fill all but one page, leaving a real boundary for an ordinary write.
    assert_eq!(call(47, [4, 1, 0, capacity, 0, 0]), -28);
    assert_eq!(call(47, [4, 1, 0, capacity - 2 * PAGE, 0, 0]), 0);
    assert_eq!(
        call(62, [3, LARGE + 2 * PAGE - 1, 0, 0, 0, 0]),
        (LARGE + 2 * PAGE - 1) as isize
    );
    // 从页尾写三个字节时只有第一个能落盘。先返回已写长度并推进偏移，
    // 下一次写入毫无进展时才返回 ENOSPC。
    assert_eq!(call(64, [3, 32, 3, 0, 0, 0]), 1);
    assert_eq!(call(62, [3, 0, 1, 0, 0, 0]), (LARGE + 2 * PAGE) as isize);
    assert_eq!(call(64, [3, 32, 3, 0, 0, 0]), -28);

    // Truncation at the current length releases KEEP_SIZE preallocation.
    assert_eq!(call(46, [4, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(64, [3, 32, 3, 0, 0, 0]), 3);
    assert_eq!(call(68, [3, 32, 3, i64::MAX as usize - 1, 0, 0]), 1);
    assert_eq!(call(68, [3, 32, 1, i64::MAX as usize, 0, 0]), -27);
    assert_eq!(call(46, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(files.memory().free * PAGE, capacity);
}

#[test]
fn fifo_poll_tracks_each_open_and_preserves_data_until_the_last_close() {
    use vfs::User;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(8, b"fifo\0").unwrap();
    HostUser::store(16, b"abc").unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, a, b, c| files.syscall::<HostUser, _>(&mut fs, id, [a, b, c, 0, 0, 0]);
    assert_eq!(call(33, cwd, 8, 0o010666), 0);
    assert_eq!(call(56, cwd, 8, 0o4000), 3);
    assert_eq!(call(56, cwd, 8, 0o4000), 4);

    let poll = |fd: i32, events: u16| {
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&fd.to_le_bytes());
        bytes[4..6].copy_from_slice(&events.to_le_bytes());
        HostUser::store(24, &bytes).unwrap();
    };
    // Linux suppresses HUP for a nonblocking reader that has never seen a writer.
    poll(3, 1);
    assert_eq!(call(73, 24, 1, 64), 0);
    assert_eq!(call(63, 3, 32, 3), 0);
    assert_eq!(call(56, cwd, 8, 0o4001), 5);
    assert_eq!(call(63, 3, 32, 3), -11);
    assert_eq!(call(57, 3, 0, 0), 0);
    assert_eq!(call(64, 5, 16, 3), 3);
    assert_eq!(call(57, 5, 0, 0), 0);
    poll(4, 1);
    assert_eq!(call(73, 24, 1, 64), 1);
    USER.with_borrow(|user| assert_eq!(&user[30..32], &[0x11, 0])); // POLLIN | POLLHUP
    assert_eq!(call(63, 4, 32, 3), 3);
    USER.with_borrow(|user| assert_eq!(&user[32..35], b"abc"));
    assert_eq!(call(63, 4, 32, 3), 0);
    assert_eq!(call(57, 4, 0, 0), 0);

    assert_eq!(call(56, cwd, 8, 0o4002), 3);
    assert_eq!(call(63, 3, 32, 3), -11);
    assert_eq!(call(64, 3, 16, 3), 3);
    assert_eq!(call(63, 3, 32, 3), 3);
    assert_eq!(call(56, cwd, 8, 0o4001), 4);
    assert_eq!(call(57, 3, 0, 0), 0);
    assert_eq!(call(64, 4, 16, 3), -32);
}

#[test]
fn pipe_growth_uses_the_callers_effective_resource_capability() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 59, [200, 0, 0, 0, 0, 0]),
        0
    );
    let mut resize = |files: &mut vfs::FileState, size| {
        files.syscall::<HostUser, _>(&mut fs, 25, [3, 1031, size, 0, 0, 0])
    };
    let limit = 1usize << 20;
    files.credentials.effective &= !linux_credentials::CAP_SYS_RESOURCE;
    assert_eq!(resize(&mut files, limit), limit as isize);
    assert_eq!(resize(&mut files, limit + 1), -1);
    assert_eq!(resize(&mut files, (1usize << 31) + 1), -22);
    files.credentials.effective |= linux_credentials::CAP_SYS_RESOURCE;
    assert_eq!(resize(&mut files, 4 * limit), (4 * limit) as isize);
    files.credentials.effective &= !linux_credentials::CAP_SYS_RESOURCE;
    assert_eq!(resize(&mut files, limit + 1), (2 * limit) as isize);
    assert_eq!(resize(&mut files, 4 * limit), -1);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [4, 1032, 0, 0, 0, 0]),
        (2 * limit) as isize
    );
}

#[test]
fn new_pipe_and_fifo_capacity_obeys_the_creators_effective_limit() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    macro_rules! sys {
        ($id:expr,$a:expr,$b:expr,$c:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$a, $b, $c, 0, 0, 0])
        };
    }
    HostUser::store(8, b"/proc/sys/fs/pipe-max-size\0").unwrap();
    HostUser::store(48, b"4097\n").unwrap();
    HostUser::store(64, b"fifo\0").unwrap();
    assert_eq!(sys!(33, cwd, 64, 0o010666), 0);
    assert_eq!(sys!(56, cwd, 8, 2), 3);
    assert_eq!(sys!(64, 3, 48, 5), 5); // rounded to two pages
    assert_eq!(sys!(57, 3, 0, 0), 0);
    assert_eq!(sys!(59, 128, 0, 0), 0);
    files.credentials.effective &= !linux_credentials::CAP_SYS_RESOURCE;
    assert_eq!(sys!(25, 3, 1032, 0), 65536);
    assert_eq!(sys!(59, 128, 0o40000, 0), 0);
    assert_eq!(sys!(25, 5, 1032, 0), 8192);
    assert_eq!(sys!(25, 6, 1031, 16384), -1);
    assert_eq!(sys!(56, cwd, 64, 2), 7);
    assert_eq!(sys!(25, 7, 1032, 0), 8192);
    files.credentials.effective |= linux_credentials::CAP_SYS_RESOURCE;
    assert_eq!(sys!(56, cwd, 64, 2), 8);
    assert_eq!(sys!(25, 8, 1032, 0), 8192);
    assert_eq!(sys!(25, 5, 1031, 16384), 16384);
    assert_eq!(sys!(57, 7, 0, 0), 0);
    assert_eq!(sys!(57, 8, 0, 0), 0);
    assert_eq!(sys!(56, cwd, 64, 2), 7);
    assert_eq!(sys!(25, 7, 1032, 0), 65536);
}

#[test]
fn pipe_capacity_packet_mode_fionread_and_fstat_follow_linux_semantics() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // /proc/sys/fs/pipe-max-size default read and write.
    HostUser::store(0, b"/proc/sys/fs/pipe-max-size\0").unwrap();
    let sysctl = call(56, [cwd, 0, 2, 0, 0, 0]);
    assert!(sysctl >= 3);
    let n = call(63, [sysctl as usize, 64, 32, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|u| assert_eq!(&u[64..64 + n as usize], b"1048576\n"));
    HostUser::store(128, b"8192\n").unwrap();
    assert_eq!(call(62, [sysctl as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(64, [sysctl as usize, 128, 5, 0, 0, 0]), 5);
    assert_eq!(call(57, [sysctl as usize, 0, 0, 0, 0, 0]), 0);

    // Default 64 KiB pipe, F_GETPIPE_SZ, F_SETPIPE_SZ, FIONREAD, fstat.
    assert_eq!(call(59, [200, 0o40000, 0, 0, 0, 0]), 0); // pipe2(O_DIRECT)
    assert_eq!(call(25, [3, 1032, 0, 0, 0, 0]), 65536);
    assert_eq!(call(25, [3, 1031, 4096, 0, 0, 0]), 4096);
    assert_eq!(call(25, [3, 1031, (1usize << 31) + 1, 0, 0, 0]), -22);
    HostUser::store(256, b"hello").unwrap();
    HostUser::store(272, b"world").unwrap();
    assert_eq!(call(64, [4, 256, 5, 0, 0, 0]), 5);
    assert_eq!(call(64, [4, 272, 5, 0, 0, 0]), 5);
    assert_eq!(call(29, [3, 0x541b, 300, 0, 0, 0]), 0); // FIONREAD
    USER.with_borrow(|u| assert_eq!(i32::from_le_bytes(u[300..304].try_into().unwrap()), 10));
    // O_DIRECT packet read truncates the first packet without touching the second.
    assert_eq!(call(63, [3, 320, 3, 0, 0, 0]), 3);
    USER.with_borrow(|u| assert_eq!(&u[320..323], b"hel"));
    assert_eq!(call(63, [3, 320, 8, 0, 0, 0]), 5);
    USER.with_borrow(|u| assert_eq!(&u[320..325], b"world"));

    // dup2 + fstat share the same pipe inode.
    assert_eq!(call(24, [3, 9, 0, 0, 0, 0]), 9);
    assert_eq!(call(80, [3, 400, 0, 0, 0, 0]), 0);
    assert_eq!(call(80, [9, 600, 0, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        let ino1 = u64::from_le_bytes(u[408..416].try_into().unwrap());
        let ino2 = u64::from_le_bytes(u[608..616].try_into().unwrap());
        assert_eq!(ino1, ino2);
    });
}

#[test]
fn packet_mode_switch_preserves_unread_bytes_and_rolls_back_on_enomem() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let queued = |call: &mut dyn FnMut(usize, [usize; 6]) -> isize| {
        assert_eq!(call(29, [3, 0x541b, 1000, 0, 0, 0]), 0); // FIONREAD
        USER.with_borrow(|u| i32::from_le_bytes(u[1000..1004].try_into().unwrap()))
    };
    let direct = 0o40000;
    let nonblock = 0o4000;
    assert_eq!(call(59, [0, 0, 0, 0, 0, 0]), 0);
    for byte in b'A'..=b'E' {
        HostUser::store(0, &[byte; 1000]).unwrap();
        assert_eq!(call(64, [4, 0, 1000, 0, 0, 0]), 1000);
    }
    let original_flags = call(25, [4, 3, 0, 0, 0, 0]);
    assert_eq!(
        fail_next_allocation(|| call(25, [4, 4, direct | nonblock, 0, 0, 0])),
        -12
    );
    assert_eq!(call(25, [4, 3, 0, 0, 0, 0]), original_flags);
    assert_eq!(queued(&mut call), 5000);
    assert_eq!(call(63, [3, 0, 300, 0, 0, 0]), 300);
    USER.with_borrow(|u| assert_eq!(&u[..300], &[b'A'; 300]));
    assert_eq!(queued(&mut call), 4700);

    assert_eq!(call(25, [4, 4, direct | nonblock, 0, 0, 0]), 0);
    assert_eq!(call(25, [4, 3, 0, 0, 0, 0]), original_flags | 0o44000);
    assert_eq!(call(63, [3, 0, 160, 0, 0, 0]), 160);
    USER.with_borrow(|u| assert_eq!(&u[..160], &[b'A'; 160]));
    assert_eq!(queued(&mut call), 4700 - 4096);

    assert_eq!(call(25, [4, 4, 0, 0, 0, 0]), 0);
    assert_eq!(call(25, [4, 3, 0, 0, 0, 0]), original_flags);
    HostUser::store(0, &[b'F'; 128]).unwrap();
    assert_eq!(call(64, [4, 0, 128, 0, 0, 0]), 128);
    assert_eq!(call(63, [3, 0, 1000, 0, 0, 0]), 732);
    USER.with_borrow(|u| {
        assert_eq!(&u[..604], &[b'E'; 604]);
        assert_eq!(&u[604..732], &[b'F'; 128]);
    });
    assert_eq!(queued(&mut call), 0);
}

#[test]
fn splice_transfers_file_and_pipe_bytes_and_validates_errors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"src\0").unwrap();
    HostUser::store(8, b"dst\0").unwrap();
    HostUser::store(16, b"splice-payload").unwrap();
    let src = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    let dst = call(56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(64, [src, 16, 14, 0, 0, 0]), 14);
    assert_eq!(call(62, [src, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(59, [64, 0, 0, 0, 0, 0]), 0);
    let (pr, pw) = USER.with_borrow(|u| {
        (
            i32::from_le_bytes(u[64..68].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[68..72].try_into().unwrap()) as usize,
        )
    });
    // File -> file rejected with EINVAL; offset on pipe rejected with ESPIPE.
    assert_eq!(call(76, [src, 0, dst, 0, 14, 0]), -22);
    HostUser::store(80, &0u64.to_le_bytes()).unwrap();
    assert_eq!(call(76, [src, 0, pw, 80, 14, 0]), -29);
    // File -> pipe -> file round-trip.
    assert_eq!(call(76, [src, 0, pw, 0, 14, 0]), 14);
    assert_eq!(call(76, [pr, 0, dst, 0, 14, 0]), 14);
    assert_eq!(call(62, [dst, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(63, [dst, 128, 14, 0, 0, 0]), 14);
    USER.with_borrow(|u| assert_eq!(&u[128..142], b"splice-payload"));
}

#[test]
fn pipe_bulk_copy_commits_whole_pages_and_rolls_back_faults() {
    use std::cell::Cell;
    use vfs::User;
    const PAGE: usize = 4096;
    thread_local! {
        static FROM: Cell<usize> = const { Cell::new(0) };
        static INTO: Cell<usize> = const { Cell::new(0) };
        static DIRECT: Cell<bool> = const { Cell::new(true) };
    }
    struct Transfer;
    impl User for Transfer {
        fn independent_ram_buffer(_: usize, _: usize, _: bool) -> bool {
            DIRECT.get()
        }
        fn check(ptr: usize, n: usize, _: bool) -> bool {
            ptr.checked_add(n).is_some_and(|end| end <= PAGE + 17)
        }
        fn load(ptr: usize, bytes: &mut [u8]) -> Result<(), isize> {
            if !Self::check(ptr, bytes.len(), false) {
                bytes[0] = 1;
                return Err(-14);
            }
            INTO.set(bytes.as_ptr() as usize);
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = (i ^ 85) as u8;
            }
            Ok(())
        }
        fn store(ptr: usize, bytes: &[u8]) -> Result<(), isize> {
            if ptr == 0 && bytes.len() == 8 {
                return HostUser::store(ptr, bytes);
            }
            if !Self::check(ptr, bytes.len(), true) {
                return Err(-14);
            }
            FROM.set(bytes.as_ptr() as usize);
            assert!(bytes.iter().enumerate().all(|(i, b)| *b == (i ^ 85) as u8));
            Ok(())
        }
        fn path(_: usize, _: &mut [u8]) -> Result<&str, isize> {
            unreachable!()
        }
        fn console_write(_: &[u8]) {
            unreachable!()
        }
    }

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(2).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 59, [0, 0o4000, 0, 0, 0, 0]),
        0
    );
    let mut transfer = |id, p, len| {
        let fd = if id == 63 { 3 } else { 4 };
        f.syscall::<Transfer, _>(&mut fs, id, [fd, p, len, 0, 0, 0])
    };
    let start = core::ptr::addr_of!(FILE_PAGES) as usize;
    let pool = start..start + core::mem::size_of::<vfs::FilePages>();
    for direct in [true, false] {
        DIRECT.set(direct);
        // The failed copy must not publish bytes or consume capacity.
        for _ in 0..18 {
            assert_eq!(transfer(64, 18, PAGE), -14);
        }
        assert_eq!(transfer(63, 1, PAGE), -11);
        assert_eq!(transfer(64, 17, PAGE * 2), PAGE as isize);
        assert_eq!(pool.contains(&INTO.get()), direct);
        assert_eq!(transfer(63, 18, PAGE), -14);
        assert_eq!(transfer(63, 17, PAGE), PAGE as isize);
        assert_eq!(pool.contains(&FROM.get()), direct);
        assert_eq!(FROM.get(), INTO.get());
        assert_eq!(transfer(63, 1, PAGE), -11);
    }
}

#[test]
fn select_pipe_snapshot_ignores_unrelated_io_but_observes_hup_and_close() {
    use vfs::{User, select::Select};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr, $b:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, $b, 0, 0, 0])
        };
    }
    assert_eq!(call!(59, 0, 0, 0), 0);
    assert_eq!(call!(59, 8, 0, 0), 0);
    // Bit 5 is padding for nfds=4 but a second requested fd for nfds=6.
    HostUser::store(24, &40u64.to_le_bytes()).unwrap();
    let set = Select::load::<HostUser>(4, [24, 0, 0]).unwrap();
    let two = Select::load::<HostUser>(6, [24, 0, 0]).unwrap();
    let mixed = Select::load::<HostUser>(6, [24, 24, 0]).unwrap();
    assert!(two.pipe_interest(&files).is_none());
    assert!(mixed.pipe_interest(&files).is_none());
    assert_eq!(set.ready::<HostUser>(&files, false), Ok((None, false)));
    // select() may monitor the same pipe for data and exceptions.
    HostUser::store(40, &8u64.to_le_bytes()).unwrap();
    let data_and_oob = Select::load::<HostUser>(4, [24, 0, 40]).unwrap();
    let oob_only = Select::load::<HostUser>(4, [0, 0, 40]).unwrap();
    assert!(oob_only.pipe_interest(&files).is_none());
    assert_eq!(
        data_and_oob.pipe_interest(&files),
        set.pipe_interest(&files)
    );
    let interest = data_and_oob.pipe_interest(&files).unwrap();
    assert!(interest.unrelated_pipe(&files, 6));
    assert!(!interest.unrelated_pipe(&files, 4));
    assert!(!interest.unrelated_pipe(&files, 3));
    assert!(!interest.unrelated_pipe(&files, 42));
    assert_eq!(call!(23, 4, 0, 0), 7);
    assert!(!interest.unrelated_pipe(&files, 7));
    assert_eq!(call!(57, 7, 0, 0), 0);
    assert!(!interest.unrelated_pipe(&files, 6)); // changed table
    let mut interest = data_and_oob.pipe_interest(&files).unwrap();
    HostUser::store(24, &[0; 8]).unwrap();
    assert_eq!(call!(64, 6, 80, 1), 1);
    assert!(!interest.changed(&files));
    assert_eq!(call!(64, 4, 80, 1), 1);
    assert!(interest.changed(&files));
    assert_eq!(set.ready::<HostUser>(&files, false), Ok((Some(1), false)));
    assert_eq!(call!(63, 3, 90, 1), 1);
    let mut hup = set.pipe_interest(&files).unwrap();
    assert_eq!(call!(57, 4, 0, 0), 0);
    assert!(hup.changed(&files));
    let mut close = set.pipe_interest(&files).unwrap();
    assert_eq!(call!(57, 3, 0, 0), 0);
    assert!(close.changed(&files));
    assert_eq!(set.ready::<HostUser>(&files, false), Err(-9));
}

#[test]
fn resident_unlink_rechecks_opens_across_reuse_and_dispatch() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(41).unwrap();
    let cwd = -100isize as usize;
    let mut paths = vfs::PathWindow::new();
    macro_rules! change {
        ($op:expr, $flags:expr, $name:expr) => {
            files.resident_path::<HostUser>(
                &mut paths,
                $op,
                [cwd, 0, $flags, 0o600, 0, 0],
                $name,
                (19, 2),
            )
        };
    }
    let name = "/tmp/keep";
    HostUser::store(0, b"/tmp\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 0, 256, 0, 0, 0]),
        0
    );
    // 连续删除可复用同一父目录，随后两种 open 都会打破无持有者条件。
    for leaf in ["/tmp/first", "/tmp/second", name] {
        assert_eq!(change!(56, 0o302, leaf), Some(3));
        assert_eq!(files.resident_close(3), Some(0));
    }
    for leaf in ["/tmp/first", "/tmp/second"] {
        assert_eq!(change!(35, 0, leaf), Some(0));
    }
    for flags in [0, 0o302] {
        assert_eq!(change!(56, flags, name), Some(3));
        let inode = files.resident_stat(3).unwrap();
        assert_eq!(change!(35, 0, name), Some(0));
        assert_eq!(change!(56, 0, name), Some((-2isize) as usize));
        assert_eq!(change!(56, 0o302, name), Some(4));
        assert_eq!(&files.resident_stat(3).unwrap()[8..16], &inode[8..16]);
        assert_ne!(&files.resident_stat(4).unwrap()[8..16], &inode[8..16]);
        assert_eq!(files.resident_close(4), Some(0));
        assert_eq!(files.resident_close(3), Some(0));
        assert_eq!(change!(35, 0, name), Some(0));
    }
    // 另一个进程的文件表也必须计入。当前进程关闭后不能回收子进程的文件。
    assert_eq!(change!(56, 0o302, name), Some(3));
    HostUser::store(16, b"old").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [3, 16, 3, 0, 0, 0]),
        3
    );
    files.fork_process(41, 42).unwrap();
    assert_eq!(files.resident_close(3), Some(0));
    paths.clear();
    assert_eq!(change!(35, 0, name), Some(0));
    assert_eq!(change!(56, 0o302, name), Some(3));
    assert_eq!(files.resident_close(3), Some(0));
    files.select_process(42).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [3, 64, 3, 0, 0, 0]),
        3
    );
    USER.with_borrow(|u| assert_eq!(&u[64..67], b"old"));
    files.exit_process(42);
    files.select_process(41).unwrap();
    paths.clear();
    assert_eq!(change!(35, 0, name), Some(0));
    files.exit_process(41);
}

#[test]
fn resident_unlink_retains_pins_and_last_hard_link() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(32).unwrap();
    let cwd = -100isize as usize;
    let mut paths = vfs::PathWindow::new();
    let leaf = "/tmp/name";
    let alias = "/tmp/alias";
    macro_rules! call {
        ($id:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, $args)
        };
    }
    macro_rules! unlink {
        ($name:expr) => {
            assert_eq!(
                files.resident_path::<HostUser>(
                    &mut paths,
                    35,
                    [cwd, 0, 0, 0, 0, 0],
                    $name,
                    (91, 7)
                ),
                Some(0)
            )
        };
    }
    HostUser::store(0, b"/tmp/name\0").unwrap();
    HostUser::store(16, b"/tmp/alias\0").unwrap();
    HostUser::store(32, b"abc").unwrap();
    assert_eq!(call!(56, [cwd, 0, 0o302, 0o600, 0, 0]), 3);
    assert_eq!(call!(64, [3, 32, 3, 0, 0, 0]), 3);
    assert_eq!(call!(37, [cwd, 0, cwd, 16, 0, 0]), 0);
    assert_eq!(files.resident_close(3), Some(0));
    unlink!(leaf);
    assert_eq!(call!(56, [cwd, 16, 0, 0, 0, 0]), 3);
    assert_eq!(call!(63, [3, 64, 3, 0, 0, 0]), 3);
    USER.with_borrow(|u| assert_eq!(&u[64..67], b"abc"));
    assert_eq!(files.resident_close(3), Some(0));
    paths.clear();
    unlink!(alias);
    // 最后一个名字和 fd 都消失后，映射持有的旧页仍不得复用。
    assert_eq!(call!(56, [cwd, 0, 0o302, 0o600, 0, 0]), 3);
    assert_eq!(call!(64, [3, 32, 3, 0, 0, 0]), 3);
    let pinned = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    assert_eq!(files.resident_close(3), Some(0));
    paths.clear();
    unlink!(leaf);
    assert_eq!(call!(56, [cwd, 0, 0o302, 0o600, 0, 0]), 3);
    assert_eq!(call!(64, [3, 32, 3, 0, 0, 0]), 3);
    let fresh = files.map_file_page(&mut fs, 3, 0, true).unwrap();
    assert_ne!(fresh.address(), pinned.address());
    files.release_file_page(fresh);
    files.release_file_page(pinned);
    assert_eq!(files.resident_close(3), Some(0));
    paths.clear();
    unlink!(leaf);
    files.exit_process(32);
}

#[test]
fn short_ram_paths_resolve_again_after_aliases_permissions_and_replacement() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    macro_rules! call {
        ($n:expr, $args:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $n, $args)
        };
    }
    let create = [cwd, 0, 0o1101, 0o666, 0, 0];
    let delete = [cwd, 0, 0, 0, 0, 0];
    let change = |f: &mut vfs::FileState, op, args, path| {
        f.resident_path::<HostUser>(&mut vfs::PathWindow::new(), op, args, path, (74, 1234))
    };
    f.select_process(12).unwrap();
    // Resolve the immutable root normally before any cache-only lookup.
    HostUser::store(0, b"/tmp\0").unwrap();
    assert_eq!(call!(79, [cwd, 0, 256, 0, 0, 0]), 0);
    // Exercise the linked, unshared last close. Names and CLOEXEC must
    // not leak across slot reuse, and unlink must release the file only
    // after the new open description drops its last reference.
    for path in ["/tmp/abcdef", "/tmp/x"] {
        let mut with_cloexec = create;
        with_cloexec[2] |= 0o2000000;
        assert_eq!(change(&mut f, 56, with_cloexec, path), Some(3));
        HostUser::store(400, b"/proc/self/fd/3\0").unwrap();
        let n = call!(78, [cwd, 400, 512, 128, 0, 0]);
        assert_eq!(n, path.len() as isize);
        USER.with_borrow(|u| assert_eq!(&u[512..512 + n as usize], path.as_bytes()));
        assert_eq!(call!(25, [3, 1, 0, 0, 0, 0]), 1);
        assert_eq!(f.resident_close(3), Some(0));
        assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), -9);
        HostUser::store(0, format!("{path}\0").as_bytes()).unwrap();
        assert_eq!(call!(56, [cwd, 0, 0, 0, 0, 0]), 3);
        assert_eq!(call!(25, [3, 1, 0, 0, 0, 0]), 0);
        assert_eq!(change(&mut f, 35, delete, path), Some(0));
        assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
        assert_eq!(f.resident_close(3), Some(0));
        assert_eq!(call!(79, [cwd, 0, 256, 0, 0, 0]), -2);
    }
    assert_eq!(change(&mut f, 56, create, "/tmp/a"), Some(3));
    assert!(f.resident_stat(3).is_some());
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    let mut stat = [0u8; 128];
    HostUser::load(256, &mut stat).unwrap();
    assert_eq!(
        u32::from_le_bytes(stat[16..20].try_into().unwrap()),
        0o100644
    );
    assert_eq!(u64::from_le_bytes(stat[88..96].try_into().unwrap()), 74);
    // Includes O_TRUNC: an existing file must go through full lease,
    // access, mapping and notification handling.
    assert_eq!(change(&mut f, 56, create, "/tmp/a"), None);
    for path in [
        "/tmp/../tmp/b",
        "/tmp//b",
        "/tmp/b/",
        "/dev/null",
        "/proc/self",
        "/tmp/a/k",
    ] {
        assert_eq!(change(&mut f, 56, create, path), None);
    }
    assert_eq!(call!(23, [3, 0, 0, 0, 0, 0]), 4);
    assert_eq!(f.resident_close(3), Some(0));
    assert_eq!(f.resident_close(3), None);
    assert_eq!(call!(80, [4, 256, 0, 0, 0, 0]), 0);
    let creds = f.credentials;
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    assert_eq!(change(&mut f, 35, delete, "/tmp/a"), None);
    HostUser::store(0, b"/tmp/a\0").unwrap();
    assert_eq!(call!(35, delete), -1);
    assert_eq!(change(&mut f, 56, create, "/tmp/b"), Some(3));
    assert_eq!(change(&mut f, 35, delete, "/tmp/b"), Some(0));
    assert_eq!(f.resident_close(3), Some(0));
    f.credentials = creds;
    assert_eq!(change(&mut f, 35, delete, "/tmp/a"), Some(0));
    assert_eq!(call!(79, [cwd, 0, 256, 0, 0, 0]), -2);
    assert_eq!(change(&mut f, 56, create, "/tmp/a"), Some(3));
    assert_ne!(
        &f.resident_stat(4).unwrap()[8..16],
        &f.resident_stat(3).unwrap()[8..16]
    );
    assert_eq!(call!(32, [3, 2, 0, 0, 0, 0]), 0);
    assert_eq!(f.resident_close(3), None);
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.resident_close(4), Some(0));
    assert_eq!(call!(59, [512, 0, 0, 0, 0, 0]), 0);
    assert!(f.resident_stat(3).is_none());
    assert_eq!(f.resident_close(3), None);
}

#[test]
fn pipe_reader_index_resolves_select_and_read_across_private_tables() {
    use vfs::{PipeReaders, PipeWake, User, select::Select};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    for offset in [0, 8, 16] {
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 59, [offset, 0, 0, 0, 0, 0]),
            0
        );
    }
    files.fork_process(2, 3).unwrap();
    files.fork_process(2, 4).unwrap();
    HostUser::store(32, &8u64.to_le_bytes()).unwrap();
    let mut selected = Select::load::<HostUser>(4, [32, 0, 0])
        .unwrap()
        .pipe_interest(&files)
        .unwrap();
    let queue_a = selected.read_queue(&files).unwrap();
    let mut readers = PipeReaders::EMPTY;
    readers.reset(&files);
    readers.insert(&files, &selected, 0);
    files.select_process(3).unwrap();
    let mut read = files.empty_pipe_wait(5).unwrap();
    let queue_b = read.read_queue(&files).unwrap();
    assert_ne!(queue_a, queue_b);
    readers.insert(&files, &read, 1);
    files.select_process(4).unwrap();
    let mut buf = [42u8];
    // 第三条管道的写和读都不能唤醒前两条。先让队尾就绪，再检查队首。
    for (fd, write, count, expected) in [
        (8, true, 2, PipeWake::Quiet),
        (7, false, 2, PipeWake::Quiet),
        (6, true, 2, PipeWake::Reader(queue_b)),
        (4, true, 1, PipeWake::Reader(queue_a)),
    ] {
        let before = files.local_poll_generation().0;
        assert_eq!(files.resident_pipe_io(fd, &mut buf, write), Some(1));
        assert_eq!(readers.transfer(&files, count, before, write), expected);
        assert_eq!(read.changed(&files), fd == 6 || fd == 4);
        assert_eq!(selected.changed(&files), fd == 4);
    }
}

#[test]
fn pipe_reader_index_falls_back_for_aliases_shared_tables_and_stale_snapshots() {
    use vfs::{PipeReaders, PipeWake};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 59, [0; 6]), 0);
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 59, [0; 6]), 0);
    files.fork_process(2, 3).unwrap();
    let reader = files.empty_pipe_wait(3).unwrap();
    let mut index = PipeReaders::EMPTY;
    let mut data = [7u8];
    files.select_process(3).unwrap();
    let alias = files.empty_pipe_wait(3).unwrap();
    let other = files.empty_pipe_wait(5).unwrap();
    for mode in 0..5 {
        index.reset(&files);
        index.insert(&files, &reader, 0);
        // 0. fork 别名重复。1. 信号先摘除旧订阅。2. 超时后补入另一个订阅。
        // 3. 跳过一次写和一次读。4. 未知事件源。
        let count = match mode {
            0 => {
                index.insert(&files, &alias, 1);
                2
            }
            1 => 0,
            2 => {
                index.insert(&files, &other, 0);
                1
            }
            3 => {
                assert_eq!(files.resident_pipe_io(6, &mut data, true), Some(1));
                assert_eq!(files.resident_pipe_io(5, &mut data, false), Some(1));
                1
            }
            _ => {
                index.insert(&files, &files.local_fd_wait(), 1);
                2
            }
        };
        let before = files.local_poll_generation().0;
        assert_eq!(files.resident_pipe_io(4, &mut data, true), Some(1));
        assert_eq!(index.transfer(&files, count, before, true), PipeWake::Scan);
        assert_eq!(files.resident_pipe_io(3, &mut data, false), Some(1));
    }
    files.clone_files(3, 3, 4, true, true, false).unwrap();
    index.reset(&files);
    index.insert(&files, &alias, 0);
    let before = files.local_poll_generation().0;
    assert_eq!(files.resident_pipe_io(4, &mut data, true), Some(1));
    assert_eq!(index.transfer(&files, 1, before, true), PipeWake::Scan);
}

#[test]
fn parked_pipe_reader_tracks_fork_alias_eof_and_descriptor_replacement() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, 0, 0, 0, 0])
        };
    }
    assert_eq!(call!(59, 0, 0), 0);
    assert_eq!(call!(59, 0, 0), 0);
    files.fork_process(2, 3).unwrap();
    assert!(files.selected_task(2, 2));
    assert!(!files.selected_task(3, 3));
    assert_eq!(call!(57, 4, 0), 0);
    let mut watch = files.empty_pipe_wait(3).unwrap();
    files.select_process(3).unwrap();
    assert!(files.selected_task(3, 3));
    assert!(!files.selected_task(3, 2));
    assert!(!files.selected_task(2, 3));
    let mut data = *b"abc";
    assert_eq!(files.resident_pipe_io(6, &mut data, true), Some(3));
    let other_queue = files.local_poll_generation().1.unwrap();
    assert_ne!(watch.reader_queue(), Some(other_queue));
    assert!(!watch.changed(&files)); // other pipe
    assert_eq!(call!(23, 4, 0), 7);
    assert_eq!(call!(57, 4, 0), 0);
    assert!(!watch.changed(&files)); // writer still held
    assert_eq!(files.resident_pipe_io(7, &mut data, true), Some(3));
    assert!(watch.reader_queue().is_some());
    assert_eq!(files.local_poll_generation().1, watch.reader_queue());
    assert!(watch.changed(&files));
    files.select_process(2).unwrap();
    assert_eq!(files.resident_pipe_io(3, &mut data, false), Some(3));
    let mut eof = files.empty_pipe_wait(3).unwrap();
    files.exit_process(3);
    files.select_process(2).unwrap();
    assert_eq!(files.local_poll_generation().1, None); // last writer closed
    assert!(eof.changed(&files));
    assert_eq!(files.resident_pipe_io(3, &mut data, false), Some(0));

    assert_eq!(files.resident_pipe_io(5, &mut data, false), Some(3));
    let mut replaced = files.empty_pipe_wait(5).unwrap();
    assert_eq!(call!(24, 3, 5), 5); // dup3 replaces the reader with an EOF pipe
    assert!(replaced.changed(&files));
    assert_eq!(files.resident_pipe_io(5, &mut data, false), Some(0));
}

#[test]
fn small_pipe_promotes_unread_suffix_and_preserves_packet_boundaries() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr, $b:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, $b, 0, 0, 0])
        };
    }
    assert_eq!(call!(59, 0, 0, 0), 0);
    for first in [1, 16, 32, 33] {
        let mut data = [0x51; 33];
        assert_eq!(
            files.resident_pipe_io(4, &mut data[..first], true),
            Some(first)
        );
        let consumed = first / 2;
        assert_eq!(call!(63, 3, 64, consumed), consumed as isize);
        HostUser::store(128, &[0xa2; 100]).unwrap();
        assert_eq!(call!(64, 4, 128, 100), 100);
        let kept = first - consumed;
        let mut out = [0; 160];
        assert_eq!(files.resident_pipe_io(3, &mut out, false), Some(kept + 100));
        assert_eq!(out[..kept], data[..kept]);
        assert_eq!(&out[kept..kept + 100], &[0xa2; 100]);
        assert!(files.empty_pipe_wait(3).is_some());
    }
    HostUser::store(128, b"abcde").unwrap();
    assert_eq!(call!(64, 4, 128, 3), 3);
    assert_eq!(call!(25, 4, 4, 0o40000), 0);
    assert_eq!(call!(64, 4, 131, 2), 2);
    assert_eq!(call!(63, 3, 64, 1), 1);
    assert_eq!(call!(63, 3, 65, 4), 2);
    let mut value = [0; 3];
    HostUser::load(64, &mut value).unwrap();
    assert_eq!(&value, b"ade");
}

#[test]
fn resident_pipe_matches_slow_io_and_defers_blocking_signals_and_packets() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr, $b:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, $b, 0, 0, 0])
        };
    }
    assert_eq!(call!(59, 0, 0, 0), 0);
    let mut data = *b"abcd";
    let mut buf = [0x5a; 7];
    let old = files.pipe_generation();
    let mut wait = files.empty_pipe_wait(3).unwrap();
    assert!(files.empty_pipe_wait(4).is_none());
    assert_eq!(files.resident_pipe_io(3, &mut data, false), None);
    assert_eq!(files.resident_pipe_io(3, &mut data, true), None);
    assert_eq!(files.resident_pipe_io(4, &mut buf, false), None);
    assert_eq!(files.pipe_generation(), old);
    assert_eq!(call!(23, 4, 0, 0), 5);
    assert_eq!(wait, files.local_io_wait(63, 3).unwrap());
    assert!(!wait.changed(&files));
    assert_eq!(files.resident_pipe_io(5, &mut data, true), Some(4));
    assert!(wait.changed(&files));
    assert!(files.empty_pipe_wait(3).is_none());
    assert_eq!(call!(63, 3, 80, 2), 2);
    USER.with_borrow(|user| assert_eq!(&user[80..82], b"ab"));
    HostUser::store(128, b"efg").unwrap();
    assert_eq!(call!(64, 4, 128, 3), 3);
    assert_eq!(files.resident_pipe_io(3, &mut buf, false), Some(5));
    assert_eq!(&buf, b"cdefgZZ");
    assert!(files.empty_pipe_wait(3).is_some());
    assert_eq!(call!(25, 3, 4, 0o4000), 0);
    assert!(files.empty_pipe_wait(3).is_none());
    assert_eq!(call!(57, 3, 0, 0), 0);
    assert_eq!(files.resident_pipe_io(4, &mut data, true), None);
    assert_eq!(call!(64, 4, 128, 1), -32);
    assert_eq!(call!(57, 4, 0, 0), 0);
    assert_eq!(call!(57, 5, 0, 0), 0);
    assert_eq!(call!(59, 0, 0o40000, 0), 0);
    assert_eq!(files.resident_pipe_io(4, &mut data, true), None);
    assert_eq!(call!(64, 4, 128, 3), 3);
    assert!(files.empty_pipe_wait(3).is_none());
    assert_eq!(files.resident_pipe_io(3, &mut buf, false), None);
    assert_eq!(call!(63, 3, 128, 1), 1);
    assert_eq!(call!(57, 4, 0, 0), 0);
    assert_eq!(call!(63, 3, 128, 2), 0);
}

#[test]
fn pipe_page_transfers_validate_before_publishing_and_preserve_fallbacks() {
    const PAGE: usize = 4096;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, 2);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr, $b:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, $b, 0, 0, 0])
        };
    }
    fn reject() -> Option<fn(usize, &mut [u8; PAGE])> {
        panic!("invalid transfer reached user memory")
    }
    fn fault() -> Option<fn(usize, &mut [u8; PAGE])> {
        None
    }
    assert_eq!(call!(59, 0, 0, 0), 0);
    let mut wait = files.empty_pipe_wait(3).unwrap();
    let generation = files.pipe_generation();
    assert_eq!(files.page_pipe_io(3, PAGE, false, reject), None);
    assert_eq!(files.page_pipe_io(3, PAGE, true, reject), None);
    assert_eq!(files.page_pipe_io(4, PAGE, false, reject), None);
    for n in [0, 1, PAGE - 1, PAGE + 1, 17 * PAGE] {
        assert_eq!(files.page_pipe_io(4, n, true, reject), None);
    }
    assert_eq!(files.page_pipe_io(4, 2 * PAGE, true, fault), None);
    assert_eq!(files.pipe_generation(), generation);
    assert!(!wait.changed(&files));
    assert_eq!(call!(23, 4, 0, 0), 5);
    let fill = || Some(|i: usize, p: &mut [u8; PAGE]| p.fill((i + 1) as u8));
    assert_eq!(files.page_pipe_io(5, 2 * PAGE, true, fill), Some(2 * PAGE));
    assert!(wait.changed(&files));
    let generation = files.pipe_generation();
    assert_eq!(files.page_pipe_io(4, 16 * PAGE, true, reject), None);
    assert_eq!(files.page_pipe_io(3, 3 * PAGE, false, reject), None);
    assert_eq!(files.page_pipe_io(3, 2 * PAGE, false, fault), None);
    assert_eq!(files.pipe_generation(), generation);
    let verify =
        || Some(|i: usize, p: &mut [u8; PAGE]| assert!(p.iter().all(|&b| b == (i + 1) as u8)));
    assert_eq!(
        files.page_pipe_io(3, 2 * PAGE, false, verify),
        Some(2 * PAGE)
    );
    assert!(files.empty_pipe_wait(3).is_some());
    assert_eq!(files.page_pipe_io(4, 2 * PAGE, true, fill), Some(2 * PAGE));
    assert_eq!(call!(63, 3, 128, 1), 1);
    assert_eq!(files.page_pipe_io(3, PAGE, false, reject), None);
    assert_eq!(files.page_pipe_io(4, PAGE, true, reject), None);
    assert_eq!(call!(57, 3, 0, 0), 0);
    assert_eq!(files.page_pipe_io(4, PAGE, true, reject), None);
    assert_eq!(call!(57, 4, 0, 0), 0);
    assert_eq!(call!(57, 5, 0, 0), 0);
    assert_eq!(call!(59, 0, 0o40000, 0), 0);
    assert_eq!(files.page_pipe_io(4, PAGE, true, reject), None);
    assert_eq!(call!(57, 3, 0, 0), 0);
    assert_eq!(call!(57, 4, 0, 0), 0);
}

// 复用同一个 fd 数值，检查旧管道通知是否还会误投给新对象。
// 只做 dup 和 close 无法区分按编号追踪与按打开文件追踪。
#[test]
fn pipe_notification_tracks_owners_across_dup_close_and_reuse() {
    use vfs::{SignalTarget, User};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    macro_rules! call {
        ($id:expr, $fd:expr, $a:expr, $b:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [$fd, $a, $b, 0, 0, 0])
        };
    }
    // Exercise both owner setters as the first registration in a fresh VFS.
    for extended in [true, false] {
        files.reset(&mut fs, ext4::ROOT);
        files.select_process(2).unwrap();
        assert_eq!(call!(59, 0, 0, 0), 0);
        assert_eq!(call!(25, 3, 4, 0o20000), 0); // O_ASYNC
        assert_eq!(call!(64, 4, 128, 1), 1);
        assert!(files.take_pending_signal().is_none());
        assert_eq!(call!(23, 3, 0, 0), 5);
        if extended {
            HostUser::store(32, &[0, 0, 0, 0, 2, 0, 0, 0]).unwrap();
            assert_eq!(call!(25, 5, 15, 32), 0); // F_SETOWN_EX, F_OWNER_TID
        } else {
            assert_eq!(call!(25, 5, 8, 2), 0); // F_SETOWN
        }
        assert_eq!(call!(57, 3, 0, 0), 0);
        assert_eq!(call!(64, 4, 128, 1), 1);
        let signal = files.take_pending_signal().expect("live pipe owner");
        assert_eq!(signal.signo, 29);
        match signal.target {
            SignalTarget::Tid(2) => assert!(extended),
            SignalTarget::Pid(2) => assert!(!extended),
            _ => panic!("unexpected SIGIO target"),
        }
        assert!(files.take_pending_signal().is_none());
        assert_eq!(call!(57, 5, 0, 0), 0);
        assert_eq!(call!(57, 4, 0, 0), 0);
        assert_eq!(call!(59, 0, 0, 0), 0);
        assert_eq!(call!(64, 4, 128, 1), 1);
        assert!(files.take_pending_signal().is_none());
    }
}

#[test]
fn file_leases_enforce_conflicts_break_signals_and_downgrade() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(0, b"leased\0").unwrap();
    let rw = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    // F_RDLCK fails with EAGAIN when opened for writing; F_WRLCK succeeds.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1024, 0, 0, 0, 0]),
        -11
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1024, 1, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1025, 0, 0, 0, 0]),
        1
    );

    // A nonblocking conflicting open returns EAGAIN and queues SIGIO.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o4000, 0, 0, 0]),
        -11
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1025, 0, 0, 0, 0]),
        0
    ); // breaking to F_RDLCK
    let sig = files.take_pending_signal().expect("lease break SIGIO");
    assert_eq!(sig.signo, 29);

    // Blocking truncate conflicts with F_WRLCK and upgrades break target to F_UNLCK.
    assert_eq!(
        files.syscall_may_block::<HostUser, _>(&mut fs, 45, [0, 0, 0, 0, 0, 0], 0),
        None
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1025, 0, 0, 0, 0]),
        2
    );
    // Unlocking releases the conflict so truncate succeeds.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [rw, 1024, 2, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 45, [0, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [rw, 0, 0, 0, 0, 0]),
        0
    );
}

#[test]
fn lease_break_notifies_twelve_processes_and_can_retry_after_enomem() {
    use vfs::{SignalTarget, User};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(1).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(0, b"shared-lease\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]),
        3
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    for pid in 2..=13 {
        files.fork_process(1, pid).unwrap();
        files.select_process(pid).unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]),
            3
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 25, [3, 1024, 0, 0, 0, 0]),
            0
        );
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [3, 8, 13, 0, 0, 0]),
        0
    ); // F_SETOWN
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 25, [3, 10, 35, 0, 0, 0]),
        0
    ); // F_SETSIG
    files.select_process(1).unwrap();
    let writer = [cwd, 0, 0o4001, 0, 0, 0];
    assert_eq!(
        fail_next_allocation(|| files.syscall::<HostUser, _>(&mut fs, 56, writer)),
        -12
    );
    assert!(files.take_pending_signal().is_none());
    assert_eq!(files.next_lease_deadline_ns(), None);
    for pid in 2..=13 {
        files.select_process(pid).unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 25, [3, 1025, 0, 0, 0, 0]),
            0
        );
    }

    files.select_process(1).unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, writer), -11);
    for pid in 2..=13 {
        let signal = files
            .take_pending_signal()
            .expect("lease-break notification");
        assert_eq!(signal.target, SignalTarget::Pid(pid));
        assert_eq!(signal.signo, if pid == 13 { 35 } else { 29 });
    }
    assert!(files.take_pending_signal().is_none());
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, writer), -11);
    assert!(files.take_pending_signal().is_none());
    for pid in 2..=13 {
        files.select_process(pid).unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 25, [3, 1025, 0, 0, 0, 0]),
            2
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 25, [3, 1024, 2, 0, 0, 0]),
            0
        );
    }
    files.select_process(1).unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, writer), 3);
}

#[test]
fn readahead_and_ram_statfs_validate_descriptors_and_report_pool_capacity() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"ramfile\0").unwrap();
    let rw = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    let wo = call(56, [cwd, 0, 1, 0, 0, 0]) as usize;
    let opath = call(56, [cwd, 0, 0o10000000, 0, 0, 0]) as usize;
    assert_eq!(call(213, [usize::MAX, 0, 4096, 0, 0, 0]), -9);
    assert_eq!(call(213, [wo, 0, 4096, 0, 0, 0]), -9);
    assert_eq!(call(213, [opath, 0, 4096, 0, 0, 0]), -9);
    assert_eq!(call(213, [rw, (-1isize) as usize, 4096, 0, 0, 0]), -22);
    assert_eq!(call(213, [rw, 0, 4096, 0, 0, 0]), 0);
    // RAM workspace file reports writable EXT4-compatible magic with real RAM pool blocks.
    assert_eq!(call(44, [rw, 128, 0, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        let magic = u64::from_le_bytes(u[128..136].try_into().unwrap());
        let avail = u64::from_le_bytes(u[160..168].try_into().unwrap());
        let flags = u64::from_le_bytes(u[208..216].try_into().unwrap());
        assert_eq!(magic, 0xef53);
        assert!(avail > 0 && avail <= 10240);
        assert_eq!(flags & 1, 0);
    });
}

#[test]
fn direct_ram_write_user_handles_multipage_partial_faults_and_holes() {
    use std::cell::RefCell;
    use vfs::User;

    thread_local! {
        static BIG: RefCell<Vec<u8>> = RefCell::new(vec![0u8; 12 * 4096]);
        static FAULT_AT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    struct BigUser;
    impl User for BigUser {
        fn check(address: usize, len: usize, _write: bool) -> bool {
            address.checked_add(len).is_some_and(|end| end <= 12 * 4096)
        }
        fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
            let end = address.checked_add(output.len()).ok_or(-14isize)?;
            if let Some(limit) = FAULT_AT.get()
                && end > limit
            {
                return Err(-14);
            }
            BIG.with_borrow(|mem| {
                let slice = mem.get(address..end).ok_or(-14isize)?;
                output.copy_from_slice(slice);
                Ok(())
            })
        }
        fn store(address: usize, input: &[u8]) -> Result<(), isize> {
            let end = address.checked_add(input.len()).ok_or(-14isize)?;
            BIG.with_borrow_mut(|mem| {
                let slice = mem.get_mut(address..end).ok_or(-14isize)?;
                slice.copy_from_slice(input);
                Ok(())
            })
        }
        fn path(address: usize, out: &mut [u8]) -> Result<&str, isize> {
            let len = BIG.with_borrow(|mem| {
                let rest = mem.get(address..).ok_or(-14isize)?;
                let len = rest.iter().position(|byte| *byte == 0).ok_or(-36isize)?;
                out.get_mut(..len)
                    .ok_or(-36isize)?
                    .copy_from_slice(&rest[..len]);
                Ok::<_, isize>(len)
            })?;
            core::str::from_utf8(&out[..len]).map_err(|_| -22)
        }
        fn console_write(_bytes: &[u8]) {}
    }

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<BigUser, _>(&mut fs, id, args);

    // Dirty a page in the pool first, then unlink it so recycled pages contain non-zero bytes.
    BigUser::store(0, b"dirty\0").unwrap();
    let dirty = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    BIG.with_borrow_mut(|m| m[4096..8192].fill(0xaa));
    assert_eq!(call(64, [dirty, 4096, 4096, 0, 0, 0]), 4096);
    assert_eq!(call(57, [dirty, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), 0);

    // Create sparse 8 KiB file with logical page 0 as a hole.
    BigUser::store(0, b"direct\0").unwrap();
    let fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(46, [fd, 8192, 0, 0, 0, 0]), 0);

    // First-byte EFAULT must return -14 without modifying size or data.
    FAULT_AT.set(Some(0));
    assert_eq!(call(68, [fd, 4096, 4096, 0, 0, 0]), -14);
    FAULT_AT.set(None);

    // Overwrite the 4 KiB hole from an unaligned user address whose second page faults:
    // bytes [0..2048] come from user buffer (0x55), bytes [2048..4096] must stay zero (NOT 0xaa).
    BIG.with_borrow_mut(|m| m[2048..6144].fill(0x55));
    FAULT_AT.set(Some(4096));
    assert_eq!(call(68, [fd, 2048, 4096, 0, 0, 0]), 2048);
    FAULT_AT.set(None);

    assert_eq!(call(67, [fd, 16384, 4096, 0, 0, 0]), 4096);
    BIG.with_borrow(|m| {
        assert!(m[16384..16384 + 2048].iter().all(|&b| b == 0x55));
        assert!(m[16384 + 2048..16384 + 4096].iter().all(|&b| b == 0));
    });

    // The same fault in an already initialized page must preserve its suffix.
    BIG.with_borrow_mut(|m| m[8192..12288].fill(0x38));
    assert_eq!(call(68, [fd, 8192, 4096, 0, 0, 0]), 4096);
    FAULT_AT.set(Some(4096));
    assert_eq!(call(68, [fd, 2048, 4096, 0, 0, 0]), 2048);
    FAULT_AT.set(None);
    assert_eq!(call(67, [fd, 16384, 4096, 0, 0, 0]), 4096);
    BIG.with_borrow(|m| {
        assert!(m[16384..16384 + 2048].iter().all(|&b| b == 0x55));
        assert!(m[16384 + 2048..16384 + 4096].iter().all(|&b| b == 0x38));
    });

    // Multi-page unaligned write + readback.
    BIG.with_borrow_mut(|m| {
        for (i, b) in m[100..100 + 9000].iter_mut().enumerate() {
            *b = (i.wrapping_mul(31) & 0xff) as u8;
        }
    });
    assert_eq!(call(68, [fd, 100, 9000, 500, 0, 0]), 9000);
    assert_eq!(call(67, [fd, 24576, 9000, 500, 0, 0]), 9000);
    BIG.with_borrow(|m| {
        assert_eq!(&m[24576..24576 + 9000], &m[100..100 + 9000]);
    });

    // In a page-aligned append, publish only the complete prefix on EFAULT.
    assert_eq!(call(46, [fd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(62, [fd, 0, 0, 0, 0, 0]), 0);
    BIG.with_borrow_mut(|m| {
        m[4096..8192].fill(0x31);
        m[8192..12288].fill(0x42);
        m[12288..16384].fill(0x53);
    });
    FAULT_AT.set(Some(8192));
    assert_eq!(call(64, [fd, 4096, 12288, 0, 0, 0]), 4096);
    assert_eq!(call(64, [fd, 8192, 8192, 0, 0, 0]), -14);
    assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 4096);
    assert_eq!(call(62, [fd, 0, 2, 0, 0, 0]), 4096);
    FAULT_AT.set(None);
    assert_eq!(call(64, [fd, 8192, 8192, 0, 0, 0]), 8192);
    assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 12288);
    assert_eq!(call(67, [fd, 24576, 16384, 0, 0, 0]), 12288);
    BIG.with_borrow(|m| {
        assert_eq!(&m[24576..36864], &m[4096..16384]);
    });
}

#[test]
fn procfs_fd_fdinfo_cwd_and_root_expose_live_descriptors_and_magic_links() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(12).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // Create a RAM directory and a file, open a pipe and a Unix stream pair.
    HostUser::store(0, b"/tmp/fd_dir\0").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    HostUser::store(32, b"/tmp/fd_dir/note\0").unwrap();
    let file_fd = call(56, [cwd, 32, 0o102 | 0o2000000, 0o644, 0, 0]) as usize;
    HostUser::store(64, b"hello-fd").unwrap();
    assert_eq!(call(64, [file_fd, 64, 8, 0, 0, 0]), 8);
    assert_eq!(call(59, [96, 0, 0, 0, 0, 0]), 0);
    let (pr, pw) = USER.with_borrow(|u| {
        (
            i32::from_le_bytes(u[96..100].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[100..104].try_into().unwrap()) as usize,
        )
    });
    assert_eq!(call(199, [1, 1, 0, 112, 0, 0]), 0); // socketpair AF_UNIX SOCK_STREAM
    let sock_fd =
        USER.with_borrow(|u| i32::from_le_bytes(u[112..116].try_into().unwrap()) as usize);

    // /proc/self/cwd and /proc/self/root readlink & magic traversal.
    assert_eq!(call(49, [0, 0, 0, 0, 0, 0]), 0); // chdir("/tmp/fd_dir")
    HostUser::store(128, b"/proc/self/cwd\0").unwrap();
    let len = call(78, [cwd, 128, 256, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[256..256 + len], b"/tmp/fd_dir"));
    HostUser::store(160, b"/proc/self/root\0").unwrap();
    let len = call(78, [cwd, 160, 256, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[256..256 + len], b"/"));
    HostUser::store(192, b"/proc/self/cwd/note\0").unwrap();
    let via_cwd = call(56, [cwd, 192, 0, 0, 0, 0]);
    assert!(via_cwd >= 0);
    assert_eq!(call(57, [via_cwd as usize, 0, 0, 0, 0, 0]), 0);

    // readlink /proc/self/fd/<file_fd>, pipe, socket, console.
    let path_str = format!("/proc/self/fd/{file_fd}\0");
    HostUser::store(400, path_str.as_bytes()).unwrap();
    let len = call(78, [cwd, 400, 512, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[512..512 + len], b"/tmp/fd_dir/note"));

    let pipe_str = format!("/proc/self/fd/{pr}\0");
    HostUser::store(440, pipe_str.as_bytes()).unwrap();
    let len = call(78, [cwd, 440, 512, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert!(u[512..512 + len].starts_with(b"pipe:[")));

    let sock_str = format!("/proc/self/fd/{sock_fd}\0");
    HostUser::store(480, sock_str.as_bytes()).unwrap();
    let len = call(78, [cwd, 480, 512, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert!(u[512..512 + len].starts_with(b"socket:[")));
    // Opening a socket via /proc/self/fd/<sock> returns ENXIO.
    assert_eq!(call(56, [cwd, 480, 0, 0, 0, 0]), -6);

    // Unlink file while open: readlink reports " (deleted)" and magic reopen reads its content!
    assert_eq!(call(35, [cwd, 32, 0, 0, 0, 0]), 0);
    let len = call(78, [cwd, 400, 512, 128, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[512..512 + len], b"/tmp/fd_dir/note (deleted)"));
    let reopened = call(56, [cwd, 400, 0, 0, 0, 0]);
    assert!(reopened >= 0);
    assert_eq!(call(63, [reopened as usize, 640, 8, 0, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(&u[640..648], b"hello-fd"));
    assert_eq!(call(57, [reopened as usize, 0, 0, 0, 0, 0]), 0);

    // Reopen a pipe read end through /proc/self/fd/<pr> and verify independent reader lifetime.
    let reopened_pr = call(56, [cwd, 440, 0, 0, 0, 0]);
    assert!(reopened_pr >= 0);
    assert_eq!(call(57, [pr, 0, 0, 0, 0, 0]), 0);
    HostUser::store(700, b"pipe-ok").unwrap();
    assert_eq!(call(64, [pw, 700, 7, 0, 0, 0]), 7);
    assert_eq!(call(63, [reopened_pr as usize, 720, 7, 0, 0, 0]), 7);
    USER.with_borrow(|u| assert_eq!(&u[720..727], b"pipe-ok"));
    assert_eq!(call(57, [reopened_pr as usize, 0, 0, 0, 0, 0]), 0);

    // /proc/self/fdinfo/<file_fd> reports pos, flags (with O_CLOEXEC), mnt_id, and ino.
    let info_str = format!("/proc/self/fdinfo/{file_fd}\0");
    HostUser::store(760, info_str.as_bytes()).unwrap();
    let info_fd = call(56, [cwd, 760, 0, 0, 0, 0]);
    assert!(info_fd >= 0);
    let n = call(63, [info_fd as usize, 800, 160, 0, 0, 0]) as usize;
    USER.with_borrow(|u| {
        let text = core::str::from_utf8(&u[800..800 + n]).unwrap();
        assert!(text.contains("pos:\t8\n"), "unexpected fdinfo: {text}");
        assert!(
            text.contains("flags:\t02000002\n"),
            "unexpected fdinfo: {text}"
        );
        assert!(text.contains("mnt_id:\t1\n"), "unexpected fdinfo: {text}");
        assert!(text.contains("ino:\t"), "unexpected fdinfo: {text}");
    });
    assert_eq!(call(57, [info_fd as usize, 0, 0, 0, 0, 0]), 0);

    // getdents64 on /proc/self/fd lists open descriptors (including 0, 1, 2, file_fd, and dir_fd).
    HostUser::store(0, b"/proc/self/fd\0").unwrap();
    let dir_fd = call(56, [cwd, 0, 0o200000, 0, 0, 0]);
    assert!(dir_fd >= 0);
    let bytes = call(61, [dir_fd as usize, 64, 900, 0, 0, 0]) as usize;
    assert!(bytes > 0);
    let mut names = Vec::new();
    USER.with_borrow(|u| {
        let mut pos = 0;
        while pos < bytes {
            let reclen =
                u16::from_le_bytes(u[64 + pos + 16..64 + pos + 18].try_into().unwrap()) as usize;
            let kind = u[64 + pos + 18];
            let raw = &u[64 + pos + 19..64 + pos + reclen];
            let end = raw.iter().position(|&b| b == 0).unwrap();
            names.push((String::from_utf8(raw[..end].to_vec()).unwrap(), kind));
            pos += reclen;
        }
    });
    assert!(names.contains(&("0".to_string(), 10)));
    assert!(names.contains(&(file_fd.to_string(), 10)));
    assert!(names.contains(&(dir_fd.to_string(), 10)));
    assert_eq!(call(57, [dir_fd as usize, 0, 0, 0, 0, 0]), 0);

    // chdir("/proc/self/fd") + getcwd returns "/proc/12/fd".
    assert_eq!(call(49, [0, 0, 0, 0, 0, 0]), 0);
    let cwd_len = call(17, [64, 128, 0, 0, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[64..64 + cwd_len - 1], b"/proc/12/fd"));

    // Stale fdinfo fd after child exits & slot is reused returns ENOENT on read.
    files.fork_process(12, 13).unwrap();
    files.select_process(12).unwrap();
    HostUser::store(200, b"/proc/13/fdinfo/0\0").unwrap();
    let child_info = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 200, 0, 0, 0, 0]);
    assert!(child_info >= 0);
    files.exit_process(13);
    files.fork_process(12, 14).unwrap();
    files.select_process(12).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 63, [child_info as usize, 256, 128, 0, 0, 0]),
        -2
    );
}

#[test]
fn fchdir_validates_descriptors_and_supports_opath_directories() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"/tmp/fchdir_target\0").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    HostUser::store(32, b"/tmp/fchdir_file\0").unwrap();
    let file_fd = call(56, [cwd, 32, 0o102, 0o644, 0, 0]) as usize;
    let dir_fd = call(56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let opath_fd = call(56, [cwd, 0, 0o10200000, 0, 0, 0]) as usize;
    assert_eq!(call(59, [64, 0, 0, 0, 0, 0]), 0);
    let pipe_fd = USER.with_borrow(|u| i32::from_le_bytes(u[64..68].try_into().unwrap()) as usize);

    // Invalid / non-directory fds return EBADF / ENOTDIR.
    assert_eq!(call(50, [usize::MAX, 0, 0, 0, 0, 0]), -9);
    assert_eq!(call(50, [99, 0, 0, 0, 0, 0]), -9);
    assert_eq!(call(50, [file_fd, 0, 0, 0, 0, 0]), -20);
    assert_eq!(call(50, [pipe_fd, 0, 0, 0, 0, 0]), -20);

    // Normal directory fd succeeds and updates getcwd.
    assert_eq!(call(50, [dir_fd, 0, 0, 0, 0, 0]), 0);
    let len = call(17, [128, 128, 0, 0, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[128..128 + len - 1], b"/tmp/fchdir_target"));

    // Return to root, then verify O_PATH directory fd also works.
    HostUser::store(96, b"/\0").unwrap();
    assert_eq!(call(49, [96, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(50, [opath_fd, 0, 0, 0, 0, 0]), 0);
    let len = call(17, [128, 128, 0, 0, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[128..128 + len - 1], b"/tmp/fchdir_target"));

    // Closing dir_fd then calling fchdir returns EBADF.
    assert_eq!(call(57, [dir_fd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(50, [dir_fd, 0, 0, 0, 0, 0]), -9);
}

#[test]
fn xattr_basic_crud_and_opath_rejection() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"/tmp/xfile\0").unwrap();
    let fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    let opath = call(56, [cwd, 0, 0o10000000, 0, 0, 0]) as usize;

    HostUser::store(32, b"user.key\0").unwrap();
    HostUser::store(64, b"val1").unwrap();
    HostUser::store(80, b"value2").unwrap();

    // Missing attribute returns ENODATA (-61); O_PATH fd returns EBADF (-9).
    assert_eq!(call(8, [0, 32, 128, 16, 0, 0]), -61);
    assert_eq!(call(10, [opath, 32, 128, 16, 0, 0]), -9);
    assert_eq!(call(52, [opath, 0o600, 0, 0, 0, 0]), -9);
    assert_eq!(call(55, [opath, 0, 0, 0, 0, 0]), -9);

    // setxattr create, XATTR_CREATE conflict (EEXIST), XATTR_REPLACE update.
    assert_eq!(call(5, [0, 32, 64, 4, 1, 0]), 0);
    assert_eq!(call(5, [0, 32, 64, 4, 1, 0]), -17);
    assert_eq!(call(7, [fd, 32, 80, 6, 2, 0]), 0);

    // getxattr / fgetxattr size query, ERANGE, and full read.
    assert_eq!(call(8, [0, 32, 0, 0, 0, 0]), 6);
    assert_eq!(call(8, [0, 32, 128, 3, 0, 0]), -34);
    assert_eq!(call(10, [fd, 32, 128, 16, 0, 0]), 6);
    USER.with_borrow(|u| assert_eq!(&u[128..134], b"value2"));

    // listxattr / flistxattr size query, ERANGE, and full read.
    assert_eq!(call(11, [0, 0, 0, 0, 0, 0]), 9);
    assert_eq!(call(11, [0, 160, 4, 0, 0, 0]), -34);
    assert_eq!(call(13, [fd, 160, 32, 0, 0, 0]), 9);
    USER.with_borrow(|u| assert_eq!(&u[160..169], b"user.key\0"));

    // removexattr / fremovexattr.
    assert_eq!(call(16, [fd, 32, 0, 0, 0, 0]), 0);
    assert_eq!(call(14, [0, 32, 0, 0, 0, 0]), -61);
    assert_eq!(call(11, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn xattr_semantics_enforce_namespaces_special_files_and_readonly_mounts() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // Create regular file, symlink, FIFO, and socket node.
    HostUser::store(0, b"/tmp/reg\0").unwrap();
    let reg_fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(57, [reg_fd, 0, 0, 0, 0, 0]), 0);
    HostUser::store(16, b"/tmp/sym\0").unwrap();
    assert_eq!(call(36, [0, cwd, 16, 0, 0, 0]), 0);
    HostUser::store(32, b"/tmp/fifo\0").unwrap();
    assert_eq!(call(33, [cwd, 32, 0o010644, 0, 0, 0]), 0);
    HostUser::store(48, b"/tmp/sock\0").unwrap();
    assert_eq!(call(33, [cwd, 48, 0o140644, 0, 0, 0]), 0);
    // Opening a socket node returns ENXIO (-6).
    assert_eq!(call(56, [cwd, 48, 0, 0, 0, 0]), -6);

    // Namespace validation: unknown prefix -> EOPNOTSUPP, empty suffix -> EINVAL, empty name -> ERANGE.
    HostUser::store(64, b"unknown.key\0").unwrap();
    HostUser::store(80, b"user.\0").unwrap();
    HostUser::store(96, b"\0").unwrap();
    HostUser::store(112, b"user.a\0").unwrap();
    HostUser::store(128, b"trusted.a\0").unwrap();
    HostUser::store(144, b"v").unwrap();
    assert_eq!(call(5, [0, 64, 144, 1, 0, 0]), -95);
    assert_eq!(call(5, [0, 80, 144, 1, 0, 0]), -22);
    assert_eq!(call(5, [0, 96, 144, 1, 0, 0]), -34);
    assert_eq!(call(5, [0, 112, 144, 1, 3, 0]), -22); // XATTR_CREATE | XATTR_REPLACE -> EINVAL

    // Special files and symlinks reject user.* with EPERM on set/remove and ENODATA on get,
    // while allowing trusted.*.
    for target in [16usize, 32, 48] {
        assert_eq!(call(6, [target, 112, 144, 1, 0, 0]), -1); // lsetxattr user.* -> EPERM
        assert_eq!(call(9, [target, 112, 200, 16, 0, 0]), -61); // lgetxattr user.* -> ENODATA
        assert_eq!(call(15, [target, 112, 0, 0, 0, 0]), -1); // lremovexattr user.* -> EPERM
        assert_eq!(call(6, [target, 128, 144, 1, 0, 0]), 0); // lsetxattr trusted.* -> OK
        assert_eq!(call(9, [target, 128, 200, 16, 0, 0]), 1);
        USER.with_borrow(|u| assert_eq!(&u[200..201], b"v"));
        assert_eq!(call(12, [target, 220, 32, 0, 0, 0]), 10); // "trusted.a\0"
        assert_eq!(call(15, [target, 128, 0, 0, 0, 0]), 0);
    }

    // Read-only tmpfs mount rejects setxattr and removexattr with EROFS (-30).
    HostUser::store(260, b"/tmp/ro_mnt\0").unwrap();
    assert_eq!(call(34, [cwd, 260, 0o755, 0, 0, 0]), 0);
    HostUser::store(280, b"tmpfs\0").unwrap();
    assert_eq!(call(40, [280, 260, 280, 0, 0, 0]), 0);
    HostUser::store(300, b"/tmp/ro_mnt/f\0").unwrap();
    let f = call(56, [cwd, 300, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(57, [f, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(5, [300, 112, 144, 1, 0, 0]), 0);
    // Remount read-only (MS_REMOUNT | MS_RDONLY = 32 | 1 = 33).
    assert_eq!(call(40, [280, 260, 280, 33, 0, 0]), 0);
    assert_eq!(call(5, [300, 128, 144, 1, 0, 0]), -30);
    assert_eq!(call(14, [300, 112, 0, 0, 0, 0]), -30);
    assert_eq!(call(8, [300, 112, 200, 16, 0, 0]), 1);
}

#[test]
fn o_tmpfile_creates_unlinked_files_and_supports_linkat_materialization() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(5).unwrap();
    let cwd = -100isize as usize;
    let o_tmpfile = 0o20200000usize;
    let o_excl = 0o200usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"/tmp\0").unwrap();
    // Invalid O_TMPFILE combinations return EINVAL (-22):
    // missing O_DIRECTORY, read-only access, or combined with O_CREAT.
    assert_eq!(call(56, [cwd, 0, 0o20000000 | 2, 0o600, 0, 0]), -22);
    assert_eq!(call(56, [cwd, 0, o_tmpfile, 0o600, 0, 0]), -22);
    assert_eq!(call(56, [cwd, 0, o_tmpfile | 2 | 0o100, 0o600, 0, 0]), -22);

    // Create a linkable O_TMPFILE, write data, verify st_nlink == 0, then materialize via /proc/self/fd.
    let tmp_fd = call(56, [cwd, 0, o_tmpfile | 2, 0o644, 0, 0]) as usize;
    HostUser::store(16, b"tmp-data").unwrap();
    assert_eq!(call(64, [tmp_fd, 16, 8, 0, 0, 0]), 8);
    assert_eq!(call(80, [tmp_fd, 32, 0, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        let nlink = u32::from_le_bytes(u[32 + 20..32 + 24].try_into().unwrap());
        assert_eq!(nlink, 0);
    });
    let proc_path = format!("/proc/self/fd/{tmp_fd}\0");
    HostUser::store(200, proc_path.as_bytes()).unwrap();
    HostUser::store(240, b"/tmp/materialized\0").unwrap();
    // linkat with AT_SYMLINK_FOLLOW (0x400) links the O_TMPFILE into /tmp/materialized.
    assert_eq!(call(37, [cwd, 200, cwd, 240, 0x400, 0]), 0);
    assert_eq!(call(80, [tmp_fd, 32, 0, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        let nlink = u32::from_le_bytes(u[32 + 20..32 + 24].try_into().unwrap());
        assert_eq!(nlink, 1);
    });
    assert_eq!(call(57, [tmp_fd, 0, 0, 0, 0, 0]), 0);
    let check_fd = call(56, [cwd, 240, 0, 0, 0, 0]) as usize;
    assert_eq!(call(63, [check_fd, 300, 8, 0, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(&u[300..308], b"tmp-data"));
    assert_eq!(call(57, [check_fd, 0, 0, 0, 0, 0]), 0);

    // O_TMPFILE | O_EXCL cannot be linked via /proc/self/fd or AT_EMPTY_PATH (returns ENOENT).
    let excl_fd = call(56, [cwd, 0, o_tmpfile | o_excl | 2, 0o600, 0, 0]) as usize;
    let excl_proc = format!("/proc/self/fd/{excl_fd}\0");
    HostUser::store(200, excl_proc.as_bytes()).unwrap();
    HostUser::store(280, b"/tmp/should_fail\0").unwrap();
    HostUser::store(320, b"\0").unwrap();
    assert_eq!(call(37, [cwd, 200, cwd, 280, 0x400, 0]), -2);
    assert_eq!(call(37, [excl_fd, 320, cwd, 280, 0x1000, 0]), -2);
    assert_eq!(call(57, [excl_fd, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn fallocate_supports_punch_hole_zero_collapse_insert_and_unshare_modes() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"/tmp/falloc_modes\0").unwrap();
    let fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;

    // Write 3 distinct 4 KiB blocks: 'A', 'B', 'C'.
    for (blk, ch) in [b'A', b'B', b'C'].into_iter().enumerate() {
        HostUser::store(64, &[ch; 512]).unwrap();
        for chunk in 0..8 {
            let off = blk * 4096 + chunk * 512;
            assert_eq!(call(68, [fd, 64, 512, off, 0, 0]), 512);
        }
    }
    let blocks_of = |call: &mut dyn FnMut(usize, [usize; 6]) -> isize| -> (u64, u64) {
        assert_eq!(call(80, [fd, 600, 0, 0, 0, 0]), 0);
        USER.with_borrow(|u| {
            let size = u64::from_le_bytes(u[600 + 48..600 + 56].try_into().unwrap());
            let blocks = u64::from_le_bytes(u[600 + 64..600 + 72].try_into().unwrap());
            (size, blocks)
        })
    };
    assert_eq!(blocks_of(&mut call), (12288, 24));

    // Invalid flag checks: PUNCH_HOLE without KEEP_SIZE -> EOPNOTSUPP (-95);
    // COLLAPSE_RANGE with KEEP_SIZE or unaligned -> EINVAL (-22).
    assert_eq!(call(47, [fd, 0x02, 0, 4096, 0, 0]), -95);
    assert_eq!(call(47, [fd, 0x08 | 0x01, 0, 4096, 0, 0]), -22);
    assert_eq!(call(47, [fd, 0x08, 100, 4096, 0, 0]), -22);
    assert_eq!(call(47, [fd, 0x20, 12288, 4096, 0, 0]), -22); // INSERT at EOF -> EINVAL

    // PUNCH_HOLE | KEEP_SIZE across [2048, 10240): zeroes partial head/tail and frees block 1!
    assert_eq!(call(47, [fd, 0x02 | 0x01, 2048, 8192, 0, 0]), 0);
    assert_eq!(blocks_of(&mut call), (12288, 16)); // block 1 freed!
    assert_eq!(call(67, [fd, 128, 16, 2040, 0, 0]), 16);
    USER.with_borrow(|u| {
        assert_eq!(&u[128..136], &[b'A'; 8]);
        assert_eq!(&u[136..144], &[0u8; 8]);
    });
    assert_eq!(call(67, [fd, 128, 16, 10232, 0, 0]), 16);
    USER.with_borrow(|u| {
        assert_eq!(&u[128..136], &[0u8; 8]);
        assert_eq!(&u[136..144], &[b'C'; 8]);
    });

    // ZERO_RANGE without KEEP_SIZE extends file to 16384 and allocates pages with zeros.
    assert_eq!(call(47, [fd, 0x10, 12288, 4096, 0, 0]), 0);
    assert_eq!(blocks_of(&mut call), (16384, 24));
    assert_eq!(call(67, [fd, 128, 16, 12288, 0, 0]), 16);
    USER.with_borrow(|u| assert_eq!(&u[128..144], &[0u8; 16]));

    // COLLAPSE_RANGE removes block 1 ([4096..8192)), shifting block 2 ('C' tail) down to 4096!
    assert_eq!(call(47, [fd, 0x08, 4096, 4096, 0, 0]), 0);
    assert_eq!(blocks_of(&mut call), (12288, 24));
    assert_eq!(call(67, [fd, 128, 8, 4096 + 2048, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(&u[128..136], &[b'C'; 8]));

    // INSERT_RANGE inserts a 4096-byte hole at offset 4096, shifting 'C' back to 8192!
    assert_eq!(call(47, [fd, 0x20, 4096, 4096, 0, 0]), 0);
    assert_eq!(blocks_of(&mut call), (16384, 24));
    assert_eq!(call(67, [fd, 128, 8, 4096, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(&u[128..136], &[0u8; 8]));
    assert_eq!(call(67, [fd, 128, 8, 8192 + 2048, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(&u[128..136], &[b'C'; 8]));

    // UNSHARE_RANGE | KEEP_SIZE succeeds on RAM files.
    assert_eq!(call(47, [fd, 0x40 | 0x01, 0, 4096, 0, 0]), 0);
}

#[test]
fn tee_duplicates_pipe_data_without_consuming_and_vmsplice_transfers_iovecs() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    assert_eq!(call(59, [0, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(59, [8, 0, 0, 0, 0, 0]), 0);
    let (p1r, p1w, p2r, p2w) = USER.with_borrow(|u| {
        (
            i32::from_le_bytes(u[0..4].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[4..8].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[8..12].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[12..16].try_into().unwrap()) as usize,
        )
    });

    // vmsplice write two user iovecs into pipe 1.
    HostUser::store(64, b"hello-").unwrap();
    HostUser::store(80, b"vmsplice").unwrap();
    let mut iov = [0u8; 32];
    iov[0..8].copy_from_slice(&64usize.to_le_bytes());
    iov[8..16].copy_from_slice(&6usize.to_le_bytes());
    iov[16..24].copy_from_slice(&80usize.to_le_bytes());
    iov[24..32].copy_from_slice(&8usize.to_le_bytes());
    HostUser::store(128, &iov).unwrap();
    assert_eq!(call(75, [p1w, 128, 2, 0, 0, 0]), 14);

    // Same-pipe tee returns EINVAL; non-pipe vmsplice returns EBADF.
    assert_eq!(call(77, [p1r, p1w, 14, 0, 0, 0]), -22);
    HostUser::store(200, b"/tmp/reg_vm\0").unwrap();
    let reg = call(56, [cwd, 200, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(75, [reg, 128, 1, 0, 0, 0]), -9);
    assert_eq!(call(77, [reg, p2w, 14, 0, 0, 0]), -22);

    // tee duplicates from pipe 1 into pipe 2 WITHOUT consuming pipe 1!
    assert_eq!(call(77, [p1r, p2w, 14, 0, 0, 0]), 14);
    assert_eq!(call(63, [p1r, 256, 14, 0, 0, 0]), 14);
    USER.with_borrow(|u| assert_eq!(&u[256..270], b"hello-vmsplice"));

    // vmsplice read from pipe 2 into user iovec.
    let mut read_iov = [0u8; 16];
    read_iov[0..8].copy_from_slice(&320usize.to_le_bytes());
    read_iov[8..16].copy_from_slice(&14usize.to_le_bytes());
    HostUser::store(300, &read_iov).unwrap();
    assert_eq!(call(75, [p2r, 300, 1, 0, 0, 0]), 14);
    USER.with_borrow(|u| assert_eq!(&u[320..334], b"hello-vmsplice"));
}

#[test]
fn fadvise64_and_sync_file_range_validate_descriptors_flags_and_ranges() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    HostUser::store(0, b"/tmp/adv_file\0").unwrap();
    let reg = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(59, [16, 0, 0, 0, 0, 0]), 0);
    let pr = USER.with_borrow(|u| i32::from_le_bytes(u[16..20].try_into().unwrap()) as usize);

    // fadvise64: valid advices 0..=5 succeed; bad fd -> EBADF; pipe -> ESPIPE; bad advice/len -> EINVAL.
    for advice in 0..=5 {
        assert_eq!(call(223, [reg, 0, 4096, advice, 0, 0]), 0);
    }
    assert_eq!(call(223, [99, 0, 4096, 0, 0, 0]), -9);
    assert_eq!(call(223, [pr, 0, 4096, 0, 0, 0]), -29);
    assert_eq!(call(223, [reg, 0, 4096, 6, 0, 0]), -22);
    assert_eq!(call(223, [reg, 0, (-1isize) as usize, 0, 0, 0]), -22);

    // sync_file_range: valid flags 0..=7 succeed; bad fd -> EBADF; pipe -> ESPIPE; negative/overflow/flags -> EINVAL.
    assert_eq!(call(84, [reg, 0, 4096, 7, 0, 0]), 0);
    assert_eq!(call(84, [99, 0, 4096, 0, 0, 0]), -9);
    assert_eq!(call(84, [pr, 0, 4096, 0, 0, 0]), -29);
    assert_eq!(call(84, [reg, (-1isize) as usize, 1, 0, 0, 0]), -22);
    assert_eq!(call(84, [reg, 0, (-1isize) as usize, 0, 0, 0]), -22);
    assert_eq!(call(84, [reg, i64::MAX as usize, 1, 0, 0, 0]), -22);
    assert_eq!(call(84, [reg, 0, 4096, 8, 0, 0]), -22);
}

#[test]
fn open_sync_creat_dir_and_readlinkat_empty_path_match_linux() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // O_SYNC / O_NOATIME accepted on regular files; O_RDONLY | O_CREAT on existing dir -> EISDIR.
    HostUser::store(0, b"/tmp/sync_dir\0").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 0o100, 0o644, 0, 0]), -21);
    HostUser::store(32, b"/tmp/sync_file\0").unwrap();
    let fd = call(56, [cwd, 32, 0o102 | 0o4010000 | 0o1000000, 0o644, 0, 0]);
    assert!(fd >= 0);
    assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);

    // readlinkat(fd, "", buf, cap) on an O_PATH | O_NOFOLLOW symlink fd reads its target.
    HostUser::store(64, b"/tmp/link_empty\0").unwrap();
    assert_eq!(call(36, [32, cwd, 64, 0, 0, 0]), 0);
    let sym_fd = call(56, [cwd, 64, 0o10400000, 0, 0, 0]) as usize;
    HostUser::store(96, b"\0").unwrap();
    let len = call(78, [sym_fd, 96, 128, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[128..128 + len], b"/tmp/sync_file"));
    assert_eq!(call(78, [sym_fd, 96, 128, 0, 0, 0]), -22);
    assert_eq!(call(78, [sym_fd, 96, 128, (-1isize) as usize, 0, 0]), -22);
}

#[test]
fn eventfd2_counter_semaphore_nonblock_poll_and_procfs_views() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(7).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // Unknown flags -> EINVAL (-22).
    assert_eq!(call(19, [0, 0x100, 0, 0, 0, 0]), -22);

    // Nonblocking normal eventfd with initval = 3.
    let efd = call(19, [3, 0o4000 | 0o2000000, 0, 0, 0, 0]) as usize;
    // Short read/write (< 8 bytes) -> EINVAL; write u64::MAX -> EINVAL.
    assert_eq!(call(63, [efd, 0, 4, 0, 0, 0]), -22);
    assert_eq!(call(64, [efd, 0, 4, 0, 0, 0]), -22);
    HostUser::store(0, &u64::MAX.to_le_bytes()).unwrap();
    assert_eq!(call(64, [efd, 0, 8, 0, 0, 0]), -22);

    // Add 5 -> counter becomes 8, read drains all 8, second read -> EAGAIN (-11).
    HostUser::store(0, &5u64.to_le_bytes()).unwrap();
    assert_eq!(call(64, [efd, 0, 8, 0, 0, 0]), 8);
    assert_eq!(call(63, [efd, 16, 8, 0, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(u64::from_le_bytes(u[16..24].try_into().unwrap()), 8));
    assert_eq!(call(63, [efd, 16, 8, 0, 0, 0]), -11);

    // Overflow write returns EAGAIN (-11) in nonblock mode.
    HostUser::store(0, &(u64::MAX - 2).to_le_bytes()).unwrap();
    assert_eq!(call(64, [efd, 0, 8, 0, 0, 0]), 8);
    HostUser::store(0, &2u64.to_le_bytes()).unwrap();
    assert_eq!(call(64, [efd, 0, 8, 0, 0, 0]), -11);

    // EFD_SEMAPHORE decrements by 1 per read and shows eventfd-count in procfs fdinfo.
    let sem = call(19, [2, 1 | 0o4000, 0, 0, 0, 0]) as usize;
    assert_eq!(call(63, [sem, 16, 8, 0, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(u64::from_le_bytes(u[16..24].try_into().unwrap()), 1));
    let link_path = format!("/proc/self/fd/{sem}\0");
    HostUser::store(64, link_path.as_bytes()).unwrap();
    let len = call(78, [cwd, 64, 128, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[128..128 + len], b"anon_inode:[eventfd]"));
    let info_path = format!("/proc/self/fdinfo/{sem}\0");
    HostUser::store(64, info_path.as_bytes()).unwrap();
    let info_fd = call(56, [cwd, 64, 0, 0, 0, 0]) as usize;
    let n = call(63, [info_fd, 200, 160, 0, 0, 0]) as usize;
    USER.with_borrow(|u| {
        let text = core::str::from_utf8(&u[200..200 + n]).unwrap();
        assert!(
            text.contains("eventfd-count:\t1\n"),
            "unexpected fdinfo: {text}"
        );
    });
}

#[test]
fn memfd_create_seals_validation_and_procfs_target() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(8).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // Bad flags & conflicting flags -> EINVAL (-22); bad pointer -> EFAULT (-14).
    HostUser::store(0, b"demo\0").unwrap();
    assert_eq!(call(279, [0, 0x100, 0, 0, 0, 0]), -22);
    assert_eq!(call(279, [0, 0x08 | 0x10, 0, 0, 0, 0]), -22);
    assert_eq!(call(279, [2048, 0, 0, 0, 0, 0]), -14);

    // 250-byte name -> EINVAL; 249-byte name -> succeeds.
    HostUser::store(0, &[b'a'; 250]).unwrap();
    HostUser::store(250, b"\0").unwrap();
    assert_eq!(call(279, [0, 0, 0, 0, 0, 0]), -22);
    HostUser::store(249, b"\0").unwrap();
    let long_fd = call(279, [0, 1, 0, 0, 0, 0]);
    assert!(long_fd >= 0);
    assert_eq!(call(25, [long_fd as usize, 1, 0, 0, 0, 0]), 1); // FD_CLOEXEC
    assert_eq!(call(25, [long_fd as usize, 1034, 0, 0, 0, 0]), 1); // F_SEAL_SEAL
    assert_eq!(call(25, [long_fd as usize, 1033, 2, 0, 0, 0]), -1); // EPERM
    assert_eq!(call(57, [long_fd as usize, 0, 0, 0, 0, 0]), 0);

    // Sealing lifecycle: shrink, grow, write, seal-seal, and /proc/self/fd target.
    HostUser::store(0, b"seal\0").unwrap();
    let mfd = call(279, [0, 2, 0, 0, 0, 0]) as usize; // MFD_ALLOW_SEALING
    assert_eq!(call(25, [mfd, 1034, 0, 0, 0, 0]), 0);
    let link_path = format!("/proc/self/fd/{mfd}\0");
    HostUser::store(64, link_path.as_bytes()).unwrap();
    let len = call(78, [cwd, 64, 128, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[128..128 + len], b"/memfd:seal (deleted)"));

    // Read-only reopen cannot add seals -> EPERM (-1), but can read seals.
    let ro = call(56, [cwd, 64, 0, 0, 0, 0]) as usize;
    assert_eq!(call(25, [ro, 1034, 0, 0, 0, 0]), 0);
    assert_eq!(call(25, [ro, 1033, 2, 0, 0, 0]), -1);

    // Grow file to 16 bytes, seal SHRINK and GROW.
    assert_eq!(call(46, [mfd, 16, 0, 0, 0, 0]), 0);
    assert_eq!(call(25, [mfd, 1033, 2 | 4, 0, 0, 0]), 0);
    assert_eq!(call(46, [mfd, 8, 0, 0, 0, 0]), -1); // shrink blocked
    assert_eq!(call(46, [mfd, 32, 0, 0, 0, 0]), -1); // grow blocked
    assert_eq!(call(46, [mfd, 16, 0, 0, 0, 0]), 0); // same size allowed
    HostUser::store(0, b"hello").unwrap();
    assert_eq!(call(64, [mfd, 0, 5, 0, 0, 0]), 5); // in-bounds write allowed
    assert_eq!(call(68, [mfd, 0, 5, 14, 0, 0]), -1); // past EOF blocked by GROW

    // Add F_SEAL_WRITE + F_SEAL_SEAL -> writes and punch-hole fail, further seals fail.
    assert_eq!(call(25, [mfd, 1033, 8 | 1, 0, 0, 0]), 0);
    assert_eq!(call(25, [mfd, 1034, 0, 0, 0, 0]), 1 | 2 | 4 | 8);
    assert_eq!(call(64, [mfd, 0, 1, 0, 0, 0]), -1);
    assert_eq!(call(47, [mfd, 3, 0, 4, 0, 0]), -1); // PUNCH_HOLE | KEEP_SIZE
    assert_eq!(call(25, [mfd, 1033, 16, 0, 0, 0]), -1);

    // MFD_NOEXEC_SEAL sets F_SEAL_EXEC and prevents adding execute bits.
    HostUser::store(0, b"noexec\0").unwrap();
    let ne = call(279, [0, 0x08 | 0x02, 0, 0, 0, 0]) as usize;
    assert_eq!(call(25, [ne, 1034, 0, 0, 0, 0]), 0x20);
    assert_eq!(call(52, [ne, 0o755, 0, 0, 0, 0]), -1);
    assert_eq!(call(52, [ne, 0o600, 0, 0, 0, 0]), 0);
}

#[test]
fn openat2_validates_open_how_and_resolve_constraints() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(9).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    let write_how = |addr: usize, flags: u64, mode: u64, resolve: u64| {
        let mut buf = [0u8; 24];
        buf[0..8].copy_from_slice(&flags.to_le_bytes());
        buf[8..16].copy_from_slice(&mode.to_le_bytes());
        buf[16..24].copy_from_slice(&resolve.to_le_bytes());
        HostUser::store(addr, &buf).unwrap();
    };

    // Setup /tmp/o2_root/file and symlinks.
    HostUser::store(0, b"/tmp/o2_root\0").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    let root_fd = call(56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    HostUser::store(0, b"/tmp/o2_root/file\0").unwrap();
    let f = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(57, [f, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/o2_outside\0").unwrap();
    let f = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(57, [f, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"file\0").unwrap();
    HostUser::store(32, b"sym_rel\0").unwrap();
    assert_eq!(call(36, [0, root_fd, 32, 0, 0, 0]), 0);
    HostUser::store(0, b"/file\0").unwrap();
    HostUser::store(32, b"sym_abs\0").unwrap();
    assert_eq!(call(36, [0, root_fd, 32, 0, 0, 0]), 0);
    HostUser::store(0, b"../o2_outside\0").unwrap();
    HostUser::store(32, b"sym_esc\0").unwrap();
    assert_eq!(call(36, [0, root_fd, 32, 0, 0, 0]), 0);

    // Invalid size (< 24 -> EINVAL), non-zero extension (> 24 -> E2BIG), zero extension -> OK.
    HostUser::store(0, b"file\0").unwrap();
    write_how(64, 0, 0, 0);
    assert_eq!(call(437, [root_fd, 0, 64, 16, 0, 0]), -22);
    HostUser::store(88, &[0u8; 8]).unwrap();
    let ok = call(437, [root_fd, 0, 64, 32, 0, 0]);
    assert!(ok >= 0);
    assert_eq!(call(57, [ok as usize, 0, 0, 0, 0, 0]), 0);
    HostUser::store(88, &[1u8; 8]).unwrap();
    assert_eq!(call(437, [root_fd, 0, 64, 32, 0, 0]), -7); // E2BIG

    // Strict mode/flags/resolve checks.
    write_how(64, 0, 0o644, 0); // mode without O_CREAT/O_TMPFILE -> EINVAL
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -22);
    write_how(64, 0o10000000 | 2, 0, 0); // O_PATH | O_RDWR -> EINVAL
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -22);
    write_how(64, 0, 0, 0x08 | 0x10); // BENEATH | IN_ROOT -> EINVAL
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -22);
    write_how(64, 0, 0, 0x100); // unknown resolve -> EINVAL
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -22);

    // RESOLVE_NO_SYMLINKS blocks symlink traversal with ELOOP (-40).
    HostUser::store(0, b"sym_rel\0").unwrap();
    write_how(64, 0, 0, 0x04);
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -40);

    // RESOLVE_BENEATH rejects .., absolute paths, and escaping symlinks with EXDEV (-18).
    write_how(64, 0, 0, 0x08);
    HostUser::store(0, b"../o2_outside\0").unwrap();
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -18);
    HostUser::store(0, b"/tmp/o2_root/file\0").unwrap();
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -18);
    HostUser::store(0, b"sym_esc\0").unwrap();
    assert_eq!(call(437, [root_fd, 0, 64, 24, 0, 0]), -18);

    // RESOLVE_IN_ROOT resolves /file and /../file and sym_abs inside root_fd.
    write_how(64, 0, 0, 0x10);
    for path in [b"/file\0".as_slice(), b"/../file\0", b"sym_abs\0"] {
        HostUser::store(0, path).unwrap();
        let fd = call(437, [root_fd, 0, 64, 24, 0, 0]);
        assert!(fd >= 0);
        assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
    }

    // RESOLVE_NO_XDEV blocks crossing from root fs into /proc with EXDEV (-18).
    HostUser::store(0, b"/proc/mounts\0").unwrap();
    write_how(64, 0, 0, 0x01);
    assert_eq!(call(437, [cwd, 0, 64, 24, 0, 0]), -18);

    // RESOLVE_NO_MAGICLINKS blocks /proc/self/fd/<root_fd> with ELOOP (-40).
    let magic = format!("/proc/self/fd/{root_fd}\0");
    HostUser::store(0, magic.as_bytes()).unwrap();
    write_how(64, 0, 0, 0x02);
    assert_eq!(call(437, [cwd, 0, 64, 24, 0, 0]), -40);
}

#[test]
fn fs_ioc_flags_enforce_immutable_append_and_sync_statx() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    const FS_IOC_GETFLAGS: usize = 0x8008_6601;
    const FS_IOC_SETFLAGS: usize = 0x4008_6602;
    const FS_IMMUTABLE_FL: u32 = 0x10;
    const FS_APPEND_FL: u32 = 0x20;
    const FS_NODUMP_FL: u32 = 0x40;

    HostUser::store(0, b"/tmp/flag_file\0").unwrap();
    let fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;

    // Initial flags are 0; set IMMUTABLE | NODUMP.
    assert_eq!(call(29, [fd, FS_IOC_GETFLAGS, 64, 0, 0, 0]), 0);
    USER.with_borrow(|u| assert_eq!(u32::from_le_bytes(u[64..68].try_into().unwrap()), 0));
    HostUser::store(64, &(FS_IMMUTABLE_FL | FS_NODUMP_FL).to_le_bytes()).unwrap();
    assert_eq!(call(29, [fd, FS_IOC_SETFLAGS, 64, 0, 0, 0]), 0);
    assert_eq!(call(29, [fd, FS_IOC_GETFLAGS, 68, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        assert_eq!(
            u32::from_le_bytes(u[68..72].try_into().unwrap()),
            FS_IMMUTABLE_FL | FS_NODUMP_FL
        );
    });

    // statx reports stx_attributes and stx_attributes_mask.
    assert_eq!(call(291, [cwd, 0, 0, 0x07ff, 128, 0]), 0);
    USER.with_borrow(|u| {
        let attrs = u64::from_le_bytes(u[128 + 8..128 + 16].try_into().unwrap());
        let mask = u64::from_le_bytes(u[128 + 56..128 + 64].try_into().unwrap());
        assert_eq!(attrs, u64::from(FS_IMMUTABLE_FL | FS_NODUMP_FL));
        assert_eq!(
            mask & u64::from(FS_IMMUTABLE_FL | FS_APPEND_FL | FS_NODUMP_FL),
            u64::from(FS_IMMUTABLE_FL | FS_APPEND_FL | FS_NODUMP_FL)
        );
    });

    // Immutable blocks write, open(O_RDWR), setxattr, truncate, chmod, unlink.
    HostUser::store(32, b"user.a\0").unwrap();
    HostUser::store(48, b"val").unwrap();
    assert_eq!(call(5, [0, 32, 48, 3, 0, 0]), -1); // setxattr EPERM
    assert_eq!(call(56, [cwd, 0, 2, 0, 0, 0]), -1); // open O_RDWR EPERM
    assert_eq!(call(46, [fd, 4, 0, 0, 0, 0]), -1); // ftruncate EPERM
    assert_eq!(call(52, [fd, 0o600, 0, 0, 0, 0]), -1); // fchmod EPERM
    assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), -1); // unlink EPERM

    // Switch to APPEND-only: O_WRONLY without O_APPEND fails, O_WRONLY|O_APPEND succeeds, setxattr/unlink fail.
    HostUser::store(64, &FS_APPEND_FL.to_le_bytes()).unwrap();
    assert_eq!(call(29, [fd, FS_IOC_SETFLAGS, 64, 0, 0, 0]), 0);
    assert_eq!(call(56, [cwd, 0, 1, 0, 0, 0]), -1); // O_WRONLY without O_APPEND -> EPERM
    let ap = call(56, [cwd, 0, 1 | 0o2000, 0, 0, 0]);
    assert!(ap >= 0);
    assert_eq!(call(64, [ap as usize, 48, 3, 0, 0, 0]), 3);
    assert_eq!(call(25, [ap as usize, 4, 0, 0, 0, 0]), -1); // F_SETFL clearing O_APPEND -> EPERM
    assert_eq!(call(5, [0, 32, 48, 3, 0, 0]), -1); // setxattr on append-only -> EPERM
    assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), -1); // unlink on append-only -> EPERM
    assert_eq!(call(57, [ap as usize, 0, 0, 0, 0, 0]), 0);

    // Clear flags -> setxattr and unlink succeed again.
    HostUser::store(64, &0u32.to_le_bytes()).unwrap();
    assert_eq!(call(29, [fd, FS_IOC_SETFLAGS, 64, 0, 0, 0]), 0);
    assert_eq!(call(5, [0, 32, 48, 3, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn preadv2_and_pwritev2_support_rwf_flags_and_append_semantics() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    const RWF_DSYNC: usize = 0x02;
    const RWF_SYNC: usize = 0x04;
    const RWF_NOWAIT: usize = 0x08;
    const RWF_APPEND: usize = 0x10;

    let write_iov = |slot: usize, base: usize, len: usize| {
        let mut raw = [0u8; 16];
        raw[0..8].copy_from_slice(&(base as u64).to_le_bytes());
        raw[8..16].copy_from_slice(&(len as u64).to_le_bytes());
        HostUser::store(slot, &raw).unwrap();
    };

    HostUser::store(0, b"/tmp/rwf_file\0").unwrap();
    let fd = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(32, b"abcd").unwrap();
    HostUser::store(40, b"ef").unwrap();
    HostUser::store(48, b"gh").unwrap();

    // Unknown RWF flag -> EOPNOTSUPP (-95).
    write_iov(64, 32, 4);
    assert_eq!(call(287, [fd, 64, 1, 0, 0, 0x100]), -95);
    assert_eq!(call(286, [fd, 64, 1, 0, 0, 0x100]), -95);

    // Initial write at offset -1 advances cursor to 4.
    assert_eq!(
        call(
            287,
            [fd, 64, 1, (-1isize) as usize, 0, RWF_DSYNC | RWF_SYNC]
        ),
        4
    );
    assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 4);

    // Seek to 1, then pwritev2(offset=0, RWF_APPEND) appends at EOF without moving cursor.
    assert_eq!(call(62, [fd, 1, 0, 0, 0, 0]), 1);
    write_iov(64, 40, 2);
    assert_eq!(call(287, [fd, 64, 1, 0, 0, RWF_APPEND]), 2);
    assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 1);

    // pwritev2(offset=-1, RWF_APPEND) appends at EOF AND moves cursor to new EOF (8).
    write_iov(64, 48, 2);
    assert_eq!(call(287, [fd, 64, 1, (-1isize) as usize, 0, RWF_APPEND]), 2);
    assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 8);

    // preadv2 with RWF_NOWAIT reads full appended content "abcdefgh".
    write_iov(64, 128, 8);
    assert_eq!(call(286, [fd, 64, 1, 0, 0, RWF_NOWAIT]), 8);
    USER.with_borrow(|u| assert_eq!(&u[128..136], b"abcdefgh"));

    // RWF_NOWAIT on a pipe returns EOPNOTSUPP (-95).
    assert_eq!(call(59, [200, 0, 0, 0, 0, 0]), 0);
    let rfd = USER.with_borrow(|u| i32::from_le_bytes(u[200..204].try_into().unwrap())) as usize;
    assert_eq!(
        call(286, [rfd, 64, 1, (-1isize) as usize, 0, RWF_NOWAIT]),
        -95
    );
}

#[test]
fn epoll_edges_follow_the_watched_object_not_unrelated_writes() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let ep = call(20, [0; 6]) as usize;
    let outer = call(20, [0; 6]) as usize;
    let counter = call(19, [0; 6]) as usize;
    assert_eq!(call(59, [64, 0, 0, 0, 0, 0]), 0);
    let fd = |at: usize| {
        USER.with_borrow(|u| i32::from_le_bytes(u[at..at + 4].try_into().unwrap()) as usize)
    };
    let (rd, wr) = (fd(64), fd(68));
    let tag = || USER.with_borrow(|u| u64::from_le_bytes(u[136..144].try_into().unwrap()));
    HostUser::store(80, &1u64.to_ne_bytes()).unwrap();
    for (target, watched, events) in [
        (outer, ep, 1u32),
        (ep, rd, 1 | 1 << 31),
        (ep, counter, 1 | 1 << 31),
    ] {
        HostUser::store(32, &events.to_ne_bytes()).unwrap();
        HostUser::store(40, &(watched as u64).to_ne_bytes()).unwrap();
        assert_eq!(call(21, [target, 1, watched, 32, 0, 0]), 0);
    }
    let wait = [ep, 128, 4, 0, 0, 0];
    assert_eq!(call(64, [wr, 80, 1, 0, 0, 0]), 1);
    assert_eq!(call(22, [outer, 128, 4, 0, 0, 0]), 1);
    assert_eq!(call(22, wait), 1);
    assert_eq!(tag(), rd as u64);
    assert_eq!(call(22, wait), 0);
    // Both objects stay readable. Only the source of the new edge is reported.
    for (writer, len, expected) in [(counter, 8, counter), (wr, 1, rd), (counter, 8, counter)] {
        assert_eq!(call(64, [writer, 80, len, 0, 0, 0]), len as isize);
        assert_eq!(call(22, wait), 1);
        assert_eq!(tag(), expected as u64);
        assert_eq!(call(22, wait), 0);
        assert_eq!(call(22, [outer, 128, 4, 0, 0, 0]), 0);
    }
    // A replacement opened under the old number must not inherit its watch.
    assert_eq!(call(57, [counter, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(19, [1, 0, 0, 0, 0, 0]), counter as isize);
    assert_eq!(call(22, wait), 0);
}

#[test]
fn epoll_ctl_level_edge_oneshot_nesting_and_procfs_views() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    const EPOLL_CTL_ADD: usize = 1;
    const EPOLL_CTL_DEL: usize = 2;
    const EPOLL_CTL_MOD: usize = 3;
    const EPOLLIN: u32 = 0x0001;
    const EPOLLONESHOT: u32 = 1 << 30;
    const EPOLLET: u32 = 1 << 31;

    let write_ev = |addr: usize, events: u32, data: u64| {
        let mut raw = [0u8; 16];
        raw[0..4].copy_from_slice(&events.to_le_bytes());
        raw[8..16].copy_from_slice(&data.to_le_bytes());
        HostUser::store(addr, &raw).unwrap();
    };

    // Invalid flags -> EINVAL; EPOLL_CLOEXEC succeeds.
    assert_eq!(call(20, [1, 0, 0, 0, 0, 0]), -22);
    let ep = call(20, [0o2000000, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(25, [ep, 1, 0, 0, 0, 0]), 1);

    // Regular file cannot be added -> EPERM (-1); self-add -> EINVAL (-22).
    HostUser::store(0, b"/tmp/ep_reg\0").unwrap();
    let reg = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    write_ev(32, EPOLLIN, 1);
    assert_eq!(call(21, [ep, EPOLL_CTL_ADD, reg, 32, 0, 0]), -1);
    assert_eq!(call(21, [ep, EPOLL_CTL_ADD, ep, 32, 0, 0]), -22);

    // Pipe with level-triggered EPOLLIN.
    assert_eq!(call(59, [64, 0, 0, 0, 0, 0]), 0);
    let (rfd, wfd) = USER.with_borrow(|u| {
        (
            i32::from_le_bytes(u[64..68].try_into().unwrap()) as usize,
            i32::from_le_bytes(u[68..72].try_into().unwrap()) as usize,
        )
    });
    write_ev(32, EPOLLIN, 0x1234);
    assert_eq!(call(21, [ep, EPOLL_CTL_ADD, rfd, 32, 0, 0]), 0);
    assert_eq!(call(21, [ep, EPOLL_CTL_ADD, rfd, 32, 0, 0]), -17); // EEXIST
    assert_eq!(call(22, [ep, 128, 4, 0, 0, 0]), 0);

    // Write 4 bytes -> ready; edge-triggered reports once until drained or new write.
    HostUser::store(80, b"abcd").unwrap();
    assert_eq!(call(64, [wfd, 80, 4, 0, 0, 0]), 4);
    assert_eq!(call(22, [ep, 128, 4, 0, 0, 0]), 1);
    USER.with_borrow(|u| {
        assert_eq!(u32::from_le_bytes(u[128..132].try_into().unwrap()), EPOLLIN);
        assert_eq!(u64::from_le_bytes(u[136..144].try_into().unwrap()), 0x1234);
    });

    // Switch to EPOLLET | EPOLLONESHOT: fires once, then disabled until MOD.
    write_ev(32, EPOLLIN | EPOLLET | EPOLLONESHOT, 0x5678);
    assert_eq!(call(21, [ep, EPOLL_CTL_MOD, rfd, 32, 0, 0]), 0);
    assert_eq!(call(22, [ep, 128, 4, 0, 0, 0]), 1);
    assert_eq!(call(22, [ep, 128, 4, 0, 0, 0]), 0);

    // procfs /proc/self/fd and fdinfo views.
    let link_path = format!("/proc/self/fd/{ep}\0");
    HostUser::store(200, link_path.as_bytes()).unwrap();
    let len = call(78, [cwd, 200, 256, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[256..256 + len], b"anon_inode:[eventpoll]"));

    // Cycle check for nested epoll: ep2 -> ep -> ep2 returns ELOOP (-40).
    let ep2 = call(20, [0, 0, 0, 0, 0, 0]) as usize;
    write_ev(32, EPOLLIN, 99);
    assert_eq!(call(21, [ep2, EPOLL_CTL_ADD, ep, 32, 0, 0]), 0);
    assert_eq!(call(21, [ep, EPOLL_CTL_ADD, ep2, 32, 0, 0]), -40);
    assert_eq!(call(21, [ep, EPOLL_CTL_DEL, rfd, 0, 0, 0]), 0);
    assert_eq!(call(21, [ep, EPOLL_CTL_DEL, rfd, 0, 0, 0]), -2); // ENOENT
}

#[test]
fn timerfd_oneshot_periodic_abstime_epoll_and_procfs_views() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(11).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    let write_its = |addr: usize, isec: i64, insec: i64, vsec: i64, vnsec: i64| {
        let mut raw = [0u8; 32];
        raw[0..8].copy_from_slice(&isec.to_le_bytes());
        raw[8..16].copy_from_slice(&insec.to_le_bytes());
        raw[16..24].copy_from_slice(&vsec.to_le_bytes());
        raw[24..32].copy_from_slice(&vnsec.to_le_bytes());
        HostUser::store(addr, &raw).unwrap();
    };

    vfs::set_test_clocks(1_700_000_000_000_000_000, 10_000_000_000);

    // Invalid clockid / flags -> EINVAL (-22).
    assert_eq!(call(85, [99, 0, 0, 0, 0, 0]), -22);
    assert_eq!(call(85, [1, 1, 0, 0, 0, 0]), -22);

    // Create nonblocking CLOCK_MONOTONIC timerfd.
    let tfd = call(85, [1, 0o4000 | 0o2000000, 0, 0, 0, 0]) as usize;
    assert_eq!(call(25, [tfd, 1, 0, 0, 0, 0]), 1); // FD_CLOEXEC
    assert_eq!(call(63, [tfd, 0, 4, 0, 0, 0]), -22); // < 8 bytes -> EINVAL
    assert_eq!(call(63, [tfd, 0, 8, 0, 0, 0]), -11); // disarmed -> EAGAIN

    // Arm periodic timer: initial 100ms, interval 50ms.
    write_its(32, 0, 50_000_000, 0, 100_000_000);
    assert_eq!(call(86, [tfd, 0, 32, 64, 0, 0]), 0);
    // Advance clock by 40ms -> 60ms remaining, still EAGAIN.
    vfs::set_test_clocks(1_700_000_000_040_000_000, 10_040_000_000);
    assert_eq!(call(87, [tfd, 64, 0, 0, 0, 0]), 0);
    USER.with_borrow(|u| {
        assert_eq!(u64::from_le_bytes(u[64..72].try_into().unwrap()), 0);
        assert_eq!(
            u64::from_le_bytes(u[72..80].try_into().unwrap()),
            50_000_000
        );
        assert_eq!(u64::from_le_bytes(u[80..88].try_into().unwrap()), 0);
        assert_eq!(
            u64::from_le_bytes(u[88..96].try_into().unwrap()),
            60_000_000
        );
    });
    assert_eq!(call(63, [tfd, 0, 8, 0, 0, 0]), -11);

    // Advance clock to +210ms -> fired at 100ms, 150ms, 200ms => 3 expirations!
    vfs::set_test_clocks(1_700_000_000_210_000_000, 10_210_000_000);
    let ep = call(20, [0, 0, 0, 0, 0, 0]) as usize;
    let mut ev = [0u8; 16];
    ev[0..4].copy_from_slice(&1u32.to_le_bytes()); // EPOLLIN
    ev[8..16].copy_from_slice(&0x77u64.to_le_bytes());
    HostUser::store(128, &ev).unwrap();
    assert_eq!(call(21, [ep, 1, tfd, 128, 0, 0]), 0);
    assert_eq!(call(22, [ep, 160, 2, 0, 0, 0]), 1);
    assert_eq!(call(63, [tfd, 0, 8, 0, 0, 0]), 8);
    USER.with_borrow(|u| assert_eq!(u64::from_le_bytes(u[0..8].try_into().unwrap()), 3));
    assert_eq!(call(63, [tfd, 0, 8, 0, 0, 0]), -11);

    // procfs /proc/self/fd target is anon_inode:[timerfd].
    let link_path = format!("/proc/self/fd/{tfd}\0");
    HostUser::store(200, link_path.as_bytes()).unwrap();
    let len = call(78, [cwd, 200, 256, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[256..256 + len], b"anon_inode:[timerfd]"));
}

#[test]
fn inotify_watches_events_rename_unlink_fionread_and_procfs() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(12).unwrap();
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);

    // Invalid flags -> EINVAL; IN_NONBLOCK | IN_CLOEXEC succeeds.
    assert_eq!(call(26, [1, 0, 0, 0, 0, 0]), -22);
    let infd = call(26, [0o4000 | 0o2000000, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(25, [infd, 1, 0, 0, 0, 0]), 1);

    HostUser::store(0, b"/tmp/in_dir\0").unwrap();
    assert_eq!(call(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    let wd = call(27, [infd, 0, 0x0fff, 0, 0, 0]);
    assert_eq!(wd, 1);
    assert_eq!(call(63, [infd, 128, 128, 0, 0, 0]), -11); // EAGAIN

    // Create, write, close, rename, unlink inside watched directory.
    HostUser::store(0, b"/tmp/in_dir/a\0").unwrap();
    let f = call(56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(32, b"hi").unwrap();
    assert_eq!(call(64, [f, 32, 2, 0, 0, 0]), 2);
    assert_eq!(call(57, [f, 0, 0, 0, 0, 0]), 0);
    HostUser::store(48, b"/tmp/in_dir/b\0").unwrap();
    assert_eq!(call(38, [cwd, 0, cwd, 48, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 48, 0, 0, 0, 0]), 0);

    // FIONREAD reports queued event bytes; small read (< event) returns EINVAL.
    assert_eq!(call(29, [infd, 0x541b, 96, 0, 0, 0]), 0);
    let queued = USER.with_borrow(|u| i32::from_le_bytes(u[96..100].try_into().unwrap()));
    assert!(queued >= 16);
    assert_eq!(call(63, [infd, 128, 8, 0, 0, 0]), -22);
    let n = call(63, [infd, 128, 512, 0, 0, 0]) as usize;
    assert_eq!(n, queued as usize);

    // procfs target & rm_watch emits IN_IGNORED (0x8000).
    let link_path = format!("/proc/self/fd/{infd}\0");
    HostUser::store(200, link_path.as_bytes()).unwrap();
    let len = call(78, [cwd, 200, 256, 64, 0, 0]) as usize;
    USER.with_borrow(|u| assert_eq!(&u[256..256 + len], b"anon_inode:inotify"));
    assert_eq!(call(28, [infd, wd as usize, 0, 0, 0, 0]), 0);
    assert_eq!(call(63, [infd, 128, 64, 0, 0, 0]), 16);
    USER.with_borrow(|u| {
        assert_eq!(
            i32::from_le_bytes(u[128..132].try_into().unwrap()),
            wd as i32
        );
        assert_eq!(u32::from_le_bytes(u[132..136].try_into().unwrap()), 0x8000);
    });
}

#[test]
fn inotify_directory_move_and_delete_distinguish_parent_and_self() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let mut call = |id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(0, b"/tmp\0").unwrap();
    HostUser::store(16, b"/tmp/a\0").unwrap();
    HostUser::store(32, b"/tmp/b\0").unwrap();
    assert_eq!(call(34, [cwd, 16, 0o755, 0, 0, 0]), 0);
    let fd = call(26, [0o4000, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(27, [fd, 0, 0x02c0, 0, 0, 0]), 1);
    assert_eq!(call(27, [fd, 16, 0x0c00, 0, 0, 0]), 2);
    assert_eq!(call(38, [cwd, 16, cwd, 32, 0, 0]), 0);
    assert_eq!(call(35, [cwd, 32, 0x200, 0, 0, 0]), 0);
    let count = call(63, [fd, 128, 512, 0, 0, 0]) as usize;
    USER.with_borrow(|user| {
        let mut input = &user[128..128 + count];
        let mut events = Vec::new();
        while !input.is_empty() {
            let field = |offset| u32::from_le_bytes(input[offset..offset + 4].try_into().unwrap());
            let len = field(12) as usize;
            events.push((
                field(0),
                field(4),
                field(8),
                input[16..16 + len].first().copied(),
            ));
            input = &input[16 + len..];
        }
        let cookie = events[0].2;
        assert_ne!(cookie, 0);
        assert_eq!(
            events,
            [
                (1, 0x4000_0040, cookie, Some(b'a')),
                (1, 0x4000_0080, cookie, Some(b'b')),
                (2, 0x0800, 0, None),
                (1, 0x4000_0200, 0, Some(b'b')),
                (2, 0x0400, 0, None),
                (2, 0x8000, 0, None),
            ]
        );
    });
    assert_eq!(call(63, [fd, 128, 512, 0, 0, 0]), -11);
}

#[test]
fn chroot_preserves_cwd_and_resolves_paths_against_each_process_root() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let path = |value: &[u8]| HostUser::store(0, value).unwrap();
    let syscall = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let open = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, dir, name, flags| {
        path(name);
        syscall(files, fs, 56, [dir, 0, flags, 0o755, 0, 0])
    };
    for dir in [b"/tmp/jail\0".as_slice(), b"/tmp/jail/sub\0"] {
        path(dir);
        assert_eq!(
            syscall(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]),
            0
        );
    }
    let outside = open(&mut files, &mut fs, cwd, b"/tmp\0", 0o10000000) as usize;
    let procfd = open(&mut files, &mut fs, cwd, b"/proc\0", 0o10000000) as usize;
    let sub = open(&mut files, &mut fs, cwd, b"/tmp/jail/sub\0", 0o10000000) as usize;
    let executable = open(&mut files, &mut fs, sub, b"prog\0", 0o101) as usize;
    HostUser::store(96, b"guest").unwrap();
    assert_eq!(
        syscall(&mut files, &mut fs, 64, [executable, 96, 5, 0, 0, 0]),
        5
    );
    assert_eq!(
        syscall(&mut files, &mut fs, 57, [executable, 0, 0, 0, 0, 0]),
        0
    );
    path(b"/sub/prog\0");
    HostUser::store(32, b"/tmp/jail/link\0").unwrap();
    assert_eq!(syscall(&mut files, &mut fs, 36, [0, cwd, 32, 0, 0, 0]), 0);
    path(b"/tmp/jail/sub/prog\0");
    assert_eq!(syscall(&mut files, &mut fs, 51, [0; 6]), -20);
    path(b"/missing\0");
    assert_eq!(syscall(&mut files, &mut fs, 51, [0; 6]), -2);
    path(b"/tmp\0");
    assert_eq!(syscall(&mut files, &mut fs, 49, [0; 6]), 0);
    path(b"jail\0");
    assert_eq!(syscall(&mut files, &mut fs, 51, [0; 6]), 0);
    let getcwd = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, expected: &[u8]| {
        assert_eq!(
            syscall(files, fs, 17, [128, 128, 0, 0, 0, 0]),
            expected.len() as isize
        );
        USER.with_borrow(|u| assert_eq!(&u[128..128 + expected.len()], expected));
    };
    getcwd(&mut files, &mut fs, b"(unreachable)/tmp\0");
    assert!(open(&mut files, &mut fs, cwd, b"jail/sub/prog\0", 0) >= 0);
    assert!(open(&mut files, &mut fs, outside, b"jail/sub/prog\0", 0) >= 0);
    assert!(open(&mut files, &mut fs, usize::MAX, b"/../../link\0", 0) >= 0);
    assert_eq!(
        open(&mut files, &mut fs, cwd, b"/tmp/jail/sub/prog\0", 0),
        -2
    );

    let how = |resolve: u64| {
        let mut bytes = [0; 24];
        bytes[16..].copy_from_slice(&resolve.to_le_bytes());
        HostUser::store(64, &bytes).unwrap();
    };
    path(b"/../prog\0");
    how(0x10);
    assert!(syscall(&mut files, &mut fs, 437, [sub, 0, 64, 24, 0, 0]) >= 0);
    how(0x01);
    path(b"/link\0");
    assert!(syscall(&mut files, &mut fs, 437, [usize::MAX, 0, 64, 24, 0, 0]) >= 0);
    let mut image = [0; 5];
    assert_eq!(files.read_exec(&mut fs, "/link", &mut image), Ok(5));
    assert_eq!(&image, b"guest");
    files.close_on_exec();

    path(b"self/root\0");
    assert_eq!(
        syscall(&mut files, &mut fs, 78, [procfd, 0, 128, 128, 0, 0]),
        1
    );
    USER.with_borrow(|u| assert_eq!(&u[128..129], b"/"));
    assert!(open(&mut files, &mut fs, procfd, b"10/root/sub/prog\0", 0) >= 0);
    assert_eq!(syscall(&mut files, &mut fs, 50, [sub, 0, 0, 0, 0, 0]), 0);
    getcwd(&mut files, &mut fs, b"/sub\0");
    files.fork_process(10, 11).unwrap();
    files.select_process(11).unwrap();
    getcwd(&mut files, &mut fs, b"/sub\0");
    assert!(open(&mut files, &mut fs, cwd, b"/link\0", 0) >= 0);
    path(b".\0");
    assert_eq!(syscall(&mut files, &mut fs, 51, [0; 6]), 0);
    files.select_process(10).unwrap();
    path(b"11/root\0");
    assert_eq!(
        syscall(&mut files, &mut fs, 78, [procfd, 0, 128, 128, 0, 0]),
        4
    );
    USER.with_borrow(|u| assert_eq!(&u[128..132], b"/sub"));
    files.exit_process(11);
    files.select_process(10).unwrap();
    assert_eq!(
        syscall(&mut files, &mut fs, 78, [procfd, 0, 128, 128, 0, 0]),
        -2
    );
}

#[test]
fn mountinfo_reports_live_ids_parent_paths_options_and_process_roots() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let mut call =
        |files: &mut vfs::FileState, id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    HostUser::store(0, b"/tmp/outer mount\0").unwrap();
    HostUser::store(32, b"/tmp/outer mount/inner\0").unwrap();
    HostUser::store(64, b"source name\0").unwrap();
    HostUser::store(80, b"tmpfs\0").unwrap();
    HostUser::store(96, b"mode=700,uid=12,gid=34\0").unwrap();
    assert_eq!(call(&mut files, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 40, [64, 0, 80, 0, 96, 0]), 0);
    assert_eq!(call(&mut files, 34, [cwd, 32, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 40, [0, 32, 80, 0, 0, 0]), 0);

    let read =
        |files: &mut vfs::FileState,
         fd: usize,
         call: &mut dyn FnMut(&mut vfs::FileState, usize, [usize; 6]) -> isize| {
            let first = call(files, 67, [fd, 256, 23, 0, 0, 0]);
            assert_eq!(first, 23);
            let rest = call(files, 67, [fd, 279, 700, 23, 0, 0]);
            assert!(rest > 0);
            USER.with_borrow(|u| String::from_utf8(u[256..279 + rest as usize].to_vec()).unwrap())
        };
    HostUser::store(128, b"/proc/self/mountinfo\0").unwrap();
    let info = call(&mut files, 56, [cwd, 128, 0, 0, 0, 0]) as usize;
    let full = read(&mut files, info, &mut call);
    let mut rows = full.lines();
    assert_eq!(rows.next(), Some("1 1 0:0 / / ro - ext4 /dev/vda ro"));
    assert_eq!(rows.next(), Some("2 1 0:0 / /proc ro - proc proc ro"));
    let outer = rows.next().unwrap();
    let id = outer.split_whitespace().next().unwrap();
    assert!(
        outer.ends_with(
            " / /tmp/outer\\040mount rw - tmpfs source\\040name rw,mode=700,uid=12,gid=34"
        )
    );
    let inner = rows.next().unwrap();
    let inner_id = inner.split_whitespace().next().unwrap();
    assert_ne!(inner_id, id);
    assert_eq!(inner.split_whitespace().nth(1), Some(id));
    assert!(
        inner.ends_with(" / /tmp/outer\\040mount/inner rw - tmpfs none rw,mode=1777,uid=0,gid=0")
    );
    assert!(rows.next().is_none());

    assert_eq!(call(&mut files, 40, [0, 32, 0, 33, 0, 0]), 0);
    let remounted = read(&mut files, info, &mut call);
    assert!(remounted.lines().last().unwrap().starts_with(inner_id));
    assert!(remounted.ends_with("inner ro - tmpfs none ro,mode=1777,uid=0,gid=0\n"));
    files.fork_process(10, 11).unwrap();
    files.select_process(11).unwrap();
    assert_eq!(call(&mut files, 51, [0; 6]), 0);
    files.select_process(10).unwrap();
    HostUser::store(128, b"/proc/11/mountinfo\0").unwrap();
    let child = call(&mut files, 56, [cwd, 128, 0, 0, 0, 0]) as usize;
    let rooted = read(&mut files, child, &mut call);
    let rooted: Vec<_> = rooted.lines().collect();
    assert_eq!(rooted.len(), 2);
    assert!(rooted[0].ends_with(" / / rw - tmpfs source\\040name rw,mode=700,uid=12,gid=34"));
    assert!(rooted[1].ends_with(" / /inner ro - tmpfs none ro,mode=1777,uid=0,gid=0"));
    assert_eq!(call(&mut files, 39, [32, 0, 0, 0, 0, 0]), 0);
    let after = read(&mut files, child, &mut call);
    assert_eq!(after.lines().collect::<Vec<_>>(), rooted[..1]);
    assert_eq!(call(&mut files, 39, [0; 6]), -16);
    files.exit_process(11);
    files.select_process(10).unwrap();
    assert_eq!(call(&mut files, 39, [0; 6]), 0);
}

#[test]
fn close_range_obeys_fd_flags_sharing_and_final_close() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let mut call =
        |files: &mut vfs::FileState, id, args| files.syscall::<HostUser, _>(&mut fs, id, args);
    let cwd = -100isize as usize;
    let max = u32::MAX as usize;
    let event = call(&mut files, 19, [1, 0, 0, 0, 0, 0]) as usize;
    let timer = call(&mut files, 85, [1, 0, 0, 0, 0, 0]) as usize;
    let notify = call(&mut files, 26, [0; 6]) as usize;
    let epoll = call(&mut files, 20, [0; 6]) as usize;
    let dup = call(&mut files, 23, [event, 0, 0, 0, 0, 0]) as usize;
    let mut registration = [0; 16];
    registration[0] = 1; // EPOLLIN
    HostUser::store(64, &registration).unwrap();
    assert_eq!(call(&mut files, 21, [epoll, 1, event, 64, 0, 0]), 0);
    assert_eq!(call(&mut files, 436, [notify, event, 0, 0, 0, 0]), -22);
    assert_eq!(call(&mut files, 436, [event, max, max, 0, 0, 0]), -22);
    assert_eq!(call(&mut files, 436, [max, max, 0, 0, 0, 0]), 0);

    files.clone_files(10, 10, 12, true, true, true).unwrap();
    files.select_task(10, 12).unwrap();
    assert_eq!(call(&mut files, 436, [event, notify, 6, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 25, [event, 1, 0, 0, 0, 0]), 1);
    assert_eq!(call(&mut files, 436, [event, notify, 2, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 25, [event, 1, 0, 0, 0, 0]), -9);
    files.exit_task(12);
    files.select_process(10).unwrap();
    assert_eq!(call(&mut files, 25, [event, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 436, [event, notify, 4, 0, 0, 0]), 0);
    for fd in [event, timer, notify] {
        assert_eq!(call(&mut files, 25, [fd, 1, 0, 0, 0, 0]), 1);
    }
    assert_eq!(call(&mut files, 25, [epoll, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 22, [epoll, 96, 1, 0, 0, 0]), 1);
    files.close_on_exec();
    for fd in [event, timer, notify] {
        assert_eq!(call(&mut files, 25, [fd, 1, 0, 0, 0, 0]), -9);
    }
    let link = format!("/proc/self/fd/{event}\0");
    HostUser::store(16, link.as_bytes()).unwrap();
    assert_eq!(call(&mut files, 78, [cwd, 16, 128, 64, 0, 0]), -2);
    assert_eq!(call(&mut files, 22, [epoll, 96, 1, 0, 0, 0]), 1);
    files.proc_task(0, (10, 1), (10, 10), (b'R', 1), 0, 0);
    assert_eq!(call(&mut files, 436, [dup, max, 2, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 22, [epoll, 96, 1, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/locked\0").unwrap();
    let owner = call(&mut files, 56, [cwd, 0, 0o102, 0o600, 0, 0]) as usize;
    let other = call(&mut files, 56, [cwd, 0, 0o2, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, 32, [owner, 2 | 4, 0, 0, 0, 0]), 0);
    files.fork_process(10, 11).unwrap();
    files.select_process(11).unwrap();
    assert_eq!(call(&mut files, 436, [owner, owner, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 32, [other, 2 | 4, 0, 0, 0, 0]), -11);
    files.select_process(10).unwrap();
    assert_eq!(call(&mut files, 25, [owner, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 436, [owner, owner, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, 32, [other, 2 | 4, 0, 0, 0, 0]), 0);
}

#[test]
fn config_workspace_lifecycle() {
    use vfs::User;
    let mut image = sample();
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = -100isize as usize;
    HostUser::store(16, b"/etc/demo\0").unwrap();
    for (ws, data, expected) in [
        ("config-a", b"abc", b"abc"),
        ("config-a", b"def", b"abc"),
        ("config-b", b"ghi", b"ghi"),
    ] {
        files
            .start_with_config(
                &mut fs,
                ext4::ROOT,
                Some(ws),
                &[(b"demo", data), (b"demo", b"duplicate")],
            )
            .unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0, 0, 0, 0]),
            3
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 80, [3, 256, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 63, [3, 64, 8, 0, 0, 0]),
            3
        );
        USER.with_borrow(|mem| {
            assert_eq!(&mem[64..67], expected);
            assert_eq!(&mem[272..276], &0o100644u32.to_le_bytes());
            assert_eq!(&mem[280..288], &[0; 8]);
        });
    }
    assert_eq!(
        files.start_with_config(
            &mut fs,
            ext4::ROOT,
            None,
            &[(b"demo", b"ok"), (b"../bad", b"x")]
        ),
        Err(Error::InvalidPath)
    );
    assert_eq!(image.0, original);
}

#[test]
fn inotify_unmount_scope_and_order() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/m\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    HostUser::store(48, b"/tmp/m/file\0").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(34, [cwd, 16, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(26, [0o4000, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call(27, [3, 16, 4, 0, 0, 0]), 1);
    assert_eq!(call(40, [0, 16, 32, 0, 0, 0]), 0);
    assert_eq!(call(27, [3, 16, 4, 0, 0, 0]), 2);
    assert_eq!(call(56, [cwd, 48, 66, 0o600, 0, 0]), 4);
    assert_eq!(call(27, [3, 48, 4, 0, 0, 0]), 3);
    assert_eq!(call(39, [16, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call(63, [3, 256, 128, 0, 0, 0]), -11);
    assert_eq!(call(57, [4, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(39, [16, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(63, [3, 256, 128, 0, 0, 0]), 64);
    USER.with_borrow(|m| {
        for (i, (wd, mask)) in [(2u32, 8192u32), (2, 32768), (3, 8192), (3, 32768)]
            .iter()
            .enumerate()
        {
            let pos = 256 + i * 16;
            assert_eq!(&m[pos..pos + 4], &wd.to_le_bytes());
            assert_eq!(&m[pos + 4..pos + 8], &mask.to_le_bytes());
        }
    });
    assert_eq!(call(28, [3, 2, 0, 0, 0, 0]), -22);
    assert_eq!(call(28, [3, 1, 0, 0, 0, 0]), 0);
}

#[test]
fn drop_dentries_keeps_watches() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/file\0").unwrap();
    HostUser::store(32, b"/proc/sys/vm/drop_caches\0").unwrap();
    HostUser::store(80, b"2\n").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(26, [0o4000, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call(27, [3, 16, 32, 0, 0, 0]), 1);
    assert_eq!(call(56, [cwd, 32, 1, 0, 0, 0]), 4);
    assert_eq!(call(64, [4, 80, 2, 0, 0, 0]), 2);
    assert_eq!(call(56, [cwd, 16, 0, 0, 0, 0]), 5);
    assert_eq!(call(63, [3, 256, 128, 0, 0, 0]), 16);
    USER.with_borrow(|m| assert_eq!(&m[256..264], &[1, 0, 0, 0, 32, 0, 0, 0]));
}

#[test]
fn config_keeps_lower_entries_and_rejects_invalid_parent() {
    use vfs::User;
    let mut image = sample();
    let table = 8192;
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let files: &[(&[u8], &[u8])] = &[(b"original", b"x"), (b"link", b"y"), (b"new", b"abc")];
    directory(&mut image.0, 3, &[(3, 1, b"etc")]);
    let mut fs = Ext4::open(&mut image).unwrap();
    assert_eq!(
        f.start_with_config(&mut fs, ext4::ROOT, None, files),
        Err(Error::NotDirectory)
    );
    image
        .0
        .copy_within(table + 256..table + 512, table + 3 * 256);
    put32(&mut image.0, table + 3 * 256 + 0x3c, 7);
    directory(&mut image.0, 3, &[(4, 2, b"etc")]);
    directory(&mut image.0, 7, &[(3, 1, b"original"), (5, 7, b"link")]);
    let link = table + 4 * 256;
    put16(&mut image.0, link, 0o120777);
    put32(&mut image.0, link + 4, 7);
    image.0[link + 40..link + 47].copy_from_slice(b"missing");
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    f.start_with_config(&mut fs, ext4::ROOT, None, files)
        .unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/etc/original\0").unwrap();
    HostUser::store(32, b"/etc/link\0").unwrap();
    HostUser::store(48, b"/etc/new\0").unwrap();
    HostUser::store(64, b"/etc\0").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 16, 0, 0, 0, 0]), 3);
    assert_eq!(call(67, [3, 256, 2, 1, 0, 0]), 2);
    USER.with_borrow(|m| assert_eq!(&m[256..258], &[1, 2]));
    assert_eq!(call(78, [cwd, 32, 256, 16, 0, 0]), 7);
    USER.with_borrow(|m| assert_eq!(&m[256..263], b"missing"));
    assert_eq!(call(56, [cwd, 48, 0, 0, 0, 0]), 4);
    assert_eq!(call(62, [4, 1, 0, 0, 0, 0]), 1);
    assert_eq!(call(63, [4, 256, 4, 0, 0, 0]), 2);
    USER.with_borrow(|m| assert_eq!(&m[256..258], b"bc"));
    assert_eq!(call(56, [cwd, 64, 0, 0, 0, 0]), 5);
    let n = call(61, [5, 256, 512, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|m| assert!(m[256..256 + n as usize].windows(4).any(|w| w == b"new\0")));
    assert_eq!(image.0, original);
}

#[test]
fn directory_search_identity() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/private\0").unwrap();
    HostUser::store(64, b"/tmp/private/absent\0").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 34, [cwd, 16, 0o700, 0, 0, 0]),
        0
    );
    files.credentials.uid.real = 100;
    files.credentials.uid.fs = 100;
    files.credentials.effective = 0;
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 48, [cwd, 64, 0, 0, 0, 0]),
        -13
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 439, [cwd, 64, 0, 512, 0, 0]),
        -2
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 64, 256, 0, 0, 0]),
        -13
    );
    files.credentials.effective = linux_credentials::CAP_DAC_READ_SEARCH;
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 79, [cwd, 64, 256, 0, 0, 0]),
        -2
    );
}

#[test]
fn creation_identity_and_open_dac() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_with_config(&mut fs, ext4::ROOT, None, &[(b"demo", b"abc")])
        .unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp\0").unwrap();
    HostUser::store(32, b"/tmp/private\0").unwrap();
    HostUser::store(64, b"/etc/demo\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(54, [cwd, 16, 0, 72, 0, 0]), 0);
    assert_eq!(call!(53, [cwd, 16, 0o3777, 0, 0, 0]), 0);
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    assert_eq!(call!(33, [cwd, 32, 0o60600, 0, 0, 0]), -1);
    assert_eq!(call!(56, [cwd, 32, 66, 0, 0, 0]), 3);
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(&m[280..284], &51u32.to_le_bytes());
        assert_eq!(&m[284..288], &72u32.to_le_bytes());
    });
    assert_eq!(call!(56, [cwd, 32, 0, 0, 0, 0]), -13);
    assert_eq!(call!(56, [cwd, 32, 0o10000000, 0, 0, 0]), 4);
    assert_eq!(call!(56, [cwd, 64, 0o1000000, 0, 0, 0]), -1);
    assert_eq!(call!(56, [cwd, 64, 512, 0, 0, 0]), -13);
    assert_eq!(call!(56, [cwd, 64, 0, 0, 0, 0]), 5);
    assert_eq!(call!(63, [5, 512, 8, 0, 0, 0]), 3);
}

#[test]
fn mknod_whiteout_char_zero_does_not_require_cap_mknod() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/chr\0").unwrap();
    HostUser::store(32, b"/tmp/blk\0").unwrap();
    HostUser::store(48, b"/tmp/blk0\0").unwrap();
    HostUser::store(64, b"/tmp/whiteout\0").unwrap();
    HostUser::store(80, b"/etc/whiteout\0").unwrap();
    HostUser::store(96, b"/tmp/pipe\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    // Ordinary char/block devices and block device 0:0 still require CAP_MKNOD.
    assert_eq!(call!(33, [cwd, 16, 0o020600, 0x103, 0, 0]), -1);
    assert_eq!(call!(33, [cwd, 32, 0o060600, 0x801, 0, 0]), -1);
    assert_eq!(call!(33, [cwd, 48, 0o060600, 0, 0, 0]), -1);
    // Character device 0:0 (whiteout) is exempt from CAP_MKNOD, while keeping
    // parent DAC, EEXIST, ownership, and device metadata intact.
    assert_eq!(call!(33, [cwd, 64, 0o020600, 0, 0, 0]), 0);
    assert_eq!(call!(33, [cwd, 64, 0o020600, 0, 0, 0]), -17);
    assert_eq!(call!(79, [cwd, 64, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(&m[272..276], &0o020600u32.to_le_bytes());
        assert_eq!(&m[280..284], &51u32.to_le_bytes());
        assert_eq!(&m[284..288], &61u32.to_le_bytes());
        assert_eq!(&m[288..296], &0u64.to_le_bytes());
    });
    assert_eq!(call!(33, [cwd, 80, 0o020600, 0, 0, 0]), -13);
    assert_eq!(call!(33, [cwd, 96, 0o010600, 0, 0, 0]), 0);
    // With CAP_MKNOD, ordinary char/block devices and block 0:0 succeed.
    f.credentials.effective = linux_credentials::CAP_MKNOD;
    assert_eq!(call!(33, [cwd, 16, 0o020600, 0x103, 0, 0]), 0);
    assert_eq!(call!(33, [cwd, 32, 0o060600, 0x801, 0, 0]), 0);
    assert_eq!(call!(33, [cwd, 48, 0o060600, 0, 0, 0]), 0);
}

#[test]
fn attribute_ownership() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/a\0").unwrap();
    HostUser::store(32, b"/tmp/b\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [cwd, 16, 66, 0o777, 0, 0]), 3);
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    assert_eq!(call!(52, [3, 0, 0, 0, 0, 0]), -1);
    assert_eq!(call!(55, [3, 51, 61, 0, 0, 0]), -1);
    f.credentials.effective = linux_credentials::CAP_CHOWN;
    assert_eq!(call!(55, [3, 51, 73, 0, 0, 0]), 0);
    f.credentials.effective = 0;
    assert_eq!(call!(52, [3, 0o6755, 0, 0, 0, 0]), 0);
    assert_eq!(call!(55, [3, usize::MAX, 88, 0, 0, 0]), -1);
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(&m[272..276], &0o104755u32.to_le_bytes()));
    assert_eq!(call!(55, [3, usize::MAX, 61, 0, 0, 0]), 0);
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(&m[272..276], &0o100755u32.to_le_bytes()));
}

// 用不同内容标记各个小文件。仅核对文件数量和长度，发现不了槽位复用
// 或跨 slab 分配后两个文件意外指向同一份数据的情况。
#[test]
fn ram_many_small_files_keep_contents_across_reuse_and_slab_boundaries() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    macro_rules! call {
        ($n:expr, $a:expr, $b:expr, $c:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $n, [$a, $b, $c, 0o600, 0, 0])
        };
    }
    let path = |i| {
        let prefix = if i % 257 == 0 {
            "x".repeat(245)
        } else {
            String::new()
        };
        HostUser::store(128, format!("/tmp/{prefix}{i}\0").as_bytes()).unwrap();
    };
    const TOTAL: usize = 4200;
    for i in 0..TOTAL {
        path(i);
        assert_eq!(call!(56, cwd, 128, 0o302), 3, "create {i}");
        HostUser::store(512, &i.to_le_bytes()).unwrap();
        assert_eq!(call!(64, 3, 512, 8), 8, "write {i}");
        assert_eq!(call!(57, 3, 0, 0), 0);
    }
    for i in (0..TOTAL).step_by(2) {
        path(i);
        assert_eq!(call!(35, cwd, 128, 0), 0, "unlink {i}");
    }
    for i in (0..TOTAL).rev() {
        path(i);
        if i % 2 == 0 {
            assert_eq!(call!(56, cwd, 128, 0), -2);
            assert_eq!(call!(56, cwd, 128, 0o302), 3);
            assert_eq!(call!(63, 3, 512, 8), 0);
        } else {
            assert_eq!(call!(56, cwd, 128, 0), 3);
            assert_eq!(call!(63, 3, 512, 8), 8);
            let mut value = [0; 8];
            HostUser::load(512, &mut value).unwrap();
            assert_eq!(usize::from_le_bytes(value), i);
        }
        assert_eq!(call!(57, 3, 0, 0), 0);
        assert_eq!(call!(35, cwd, 128, 0), 0);
    }
}

#[test]
fn long_ram_names_keep_unique_entries_across_exclusive_create_and_unlink() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    let path = format!("/tmp/{}", "a".repeat(220));
    HostUser::store(128, format!("{path}1 ").as_bytes()).unwrap();
    HostUser::store(512, format!("{path}2 ").as_bytes()).unwrap();
    macro_rules! call {
        ($id:expr, $ptr:expr, $flags:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, [cwd, $ptr, $flags, 0o600, 0, 0])
        };
    }
    let exclusive = 0o302;
    assert_eq!(call!(56, 128, exclusive), 3);
    assert_eq!(call!(56, 512, exclusive), 4);
    assert_eq!(call!(35, 128, 0), 0);
    assert_eq!(call!(35, 128, 0), -2);
    assert_eq!(call!(56, 512, exclusive), -17);
    assert_eq!(call!(56, 128, exclusive), 5);
    assert_eq!(call!(35, 512, 0), 0);
    assert_eq!(call!(35, 128, 0), 0);
}

#[test]
fn sticky_rename_and_unlink() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/a\0").unwrap();
    HostUser::store(32, b"/tmp/b\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [cwd, 16, 66, 0o777, 0, 0]), 3);
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    assert_eq!(call!(56, [cwd, 32, 66, 0o600, 0, 0]), 4);
    assert_eq!(call!(35, [cwd, 16, 0, 0, 0, 0]), -1);
    assert_eq!(call!(276, [cwd, 32, cwd, 16, 0, 0]), -1);
    assert_eq!(call!(276, [cwd, 16, cwd, 32, 2, 0]), -1);
    f.credentials.effective = linux_credentials::CAP_FOWNER;
    assert_eq!(call!(276, [cwd, 32, cwd, 16, 0, 0]), 0);
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    f.credentials.effective = 0;
    assert_eq!(call!(35, [cwd, 16, 0, 0, 0, 0]), 0);
}

#[test]
fn chroot_maps_dac() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/a\0").unwrap();
    HostUser::store(32, b"/tmp/b\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [cwd, 16, 66, 0o777, 0, 0]), 3);
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    HostUser::store(64, b"/tmp\0").unwrap();
    assert_eq!(call!(51, [64, 0, 0, 0, 0, 0]), -1);
    assert_eq!(call!(79, [cwd, 16, 256, 0, 0, 0]), 0);
    f.select_process(11).unwrap();
    f.fork_process(11, 17).unwrap();
    f.proc_task(0, (11, 1), (1, 1), (b'R', 1), 0, 0);
    f.proc_task(1, (17, 11), (1, 1), (b'R', 1), 0, 0);
    f.proc_credentials(1, linux_credentials::Credentials::ROOT, false);
    HostUser::store(96, b"/proc/17/maps\0").unwrap();
    HostUser::store(128, b"/proc/self/maps\0").unwrap();
    assert_eq!(call!(56, [cwd, 96, 0, 0, 0, 0]), -13);
    assert_eq!(call!(56, [cwd, 128, 0, 0, 0, 0]), 4);
    f.credentials = linux_credentials::Credentials::ROOT;
    assert_eq!(call!(56, [cwd, 96, 0, 0, 0, 0]), 5);
    f.credentials.effective = 0;
    assert_eq!(call!(63, [5, 256, 32, 0, 0, 0]), -13);
}

#[test]
fn mount_and_noatime_capabilities() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/a\0").unwrap();
    HostUser::store(32, b"/tmp/b\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [cwd, 16, 66, 0o777, 0, 0]), 3);
    f.credentials.uid.fs = 51;
    f.credentials.gid.fs = 61;
    f.credentials.effective = 0;
    HostUser::store(64, b"tmpfs\0").unwrap();
    assert_eq!(call!(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [0, 32, 64, 0, 0, 0]), -1);
    assert_eq!(call!(25, [3, 4, 0o1000000, 0, 0, 0]), -1);
    assert_eq!(call!(428, [cwd, 32, 1, 0, 0, 0]), -1);
    for id in [429, 430, 432, 442] {
        assert_eq!(call!(id, [0; 6]), -1);
    }
    let tree = call!(428, [cwd, 32, 0, 0, 0, 0]);
    assert!(tree >= 0);
    assert_eq!(call!(57, [tree as usize, 0, 0, 0, 0, 0]), 0);
    f.credentials.effective = linux_credentials::CAP_SYS_ADMIN;
    assert_eq!(call!(40, [0, 32, 64, 0, 0, 0]), 0);
    f.credentials.effective = linux_credentials::CAP_FOWNER;
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), -1);
    assert_eq!(call!(25, [3, 4, 0o1000000, 0, 0, 0]), 0);
    assert_ne!(call!(25, [3, 3, 0, 0, 0, 0]) & 0o1000000, 0);
    f.credentials.effective = linux_credentials::CAP_SYS_ADMIN;
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn boot_config_exposes_eventfd_without_changing_the_disk() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_case(&mut fs, ext4::ROOT, None).unwrap();
    f.credentials.uid.fs = 65534;
    f.credentials.effective = 0;
    let cwd = -100isize as usize;
    HostUser::store(16, b"/boot/config-4.15.0-nailong\0").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(56, [cwd, 16, 1, 0, 0, 0]), -13);
    assert_eq!(call(56, [cwd, 16, 0, 0, 0, 0]), 3);
    let n = call(63, [3, 512, 256, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|m| {
        let text = std::str::from_utf8(&m[512..512 + n as usize]).unwrap();
        assert!(text.lines().any(|l| l == "CONFIG_EVENTFD=y"));
    });
    assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(image.0, original);
}

#[test]
fn account_workspace_dac() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = -100isize as usize;
    let ws = Some("accounts");
    f.start_case(&mut fs, ext4::ROOT, ws).unwrap();
    f.credentials.uid.fs = 65534;
    f.credentials.gid.fs = 65534;
    f.credentials.effective = 0;
    for (name, fields) in [("passwd", 7), ("group", 4)] {
        HostUser::store(16, format!("/etc/{name}\0").as_bytes()).unwrap();
        let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
        assert_eq!(call(56, [cwd, 16, 513, 0, 0, 0]), -13);
        assert_eq!(call(35, [cwd, 16, 0, 0, 0, 0]), -13);
        assert_eq!(call(56, [cwd, 16, 0, 0, 0, 0]), 3);
        assert_eq!(call(80, [3, 256, 0, 0, 0, 0]), 0);
        let n = call(63, [3, 512, 256, 0, 0, 0]);
        assert!(n > 0);
        USER.with_borrow(|m| {
            assert_eq!(&m[272..276], &0o100644u32.to_le_bytes());
            assert_eq!(&m[280..288], &[0; 8]);
            let text = std::str::from_utf8(&m[512..512 + n as usize]).unwrap();
            for (user, id) in [("root", "0"), ("nobody", "65534")] {
                let row = text
                    .lines()
                    .find(|r| r.split(':').next() == Some(user))
                    .unwrap();
                let columns: Vec<_> = row.split(':').collect();
                assert_eq!(columns.len(), fields);
                assert_eq!(columns[2], id);
                if fields == 7 {
                    assert_eq!(columns[3], id);
                }
            }
        });
        assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
    }
    f.credentials = linux_credentials::Credentials::ROOT;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 35, [cwd, 16, 0, 0, 0, 0]),
        0
    );
    f.start_case(&mut fs, ext4::ROOT, ws).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0, 0, 0, 0]),
        -2
    );
    assert_eq!(image.0, original);
}

#[test]
fn fd_table_expands_sparsely_to_1024_and_reclaims_chunks() {
    use vfs::User;
    assert!(vfs::MAX_FDS >= 1024);
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    assert_eq!(files.active_high_fd_chunks(), 0);

    let cwd = -100isize as usize;
    HostUser::store(0, b"/tmp/hi_fd\0").unwrap();
    let fd = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]);
    assert_eq!(fd, 3);
    assert_eq!(files.active_high_fd_chunks(), 0);

    // Sparse dup3 to fd 1000 allocates only a single 64-entry high chunk.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 1000, 0, 0, 0, 0]),
        1000
    );
    assert_eq!(files.active_high_fd_chunks(), 1);
    HostUser::store(64, b"hello1000").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [1000, 64, 9, 0, 0, 0]),
        9
    );
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [3, 128, 9, 0, 0, 0]),
        9
    );
    USER.with_borrow(|m| assert_eq!(&m[128..137], b"hello1000"));

    // Boundary check: fd 1023 succeeds, fd 1024 is rejected with EBADF.
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 1023, 0, 0, 0, 0]),
        1023
    );
    assert_eq!(files.active_high_fd_chunks(), 1);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 1024, 0, 0, 0, 0]),
        -9
    );

    // Fork copies only allocated chunks and preserves independent lifetime.
    files.fork_process(10, 11).unwrap();
    files.select_process(11).unwrap();
    assert_eq!(files.active_high_fd_chunks(), 1);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [1000, 160, 9, 0, 0, 0]),
        9
    );
    USER.with_borrow(|m| assert_eq!(&m[160..169], b"hello1000"));
    files.exit_process(11);

    files.select_process(10).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [1000, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(files.active_high_fd_chunks(), 1);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [1023, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(files.active_high_fd_chunks(), 0);
}

#[test]
fn high_fd_operations_dup_fcntl_close_range_procfs_poll_select_epoll_and_rlimit() {
    use core::sync::atomic::{AtomicUsize, Ordering};
    use vfs::User;

    static TEST_NOFILE: AtomicUsize = AtomicUsize::new(vfs::MAX_FDS);
    struct LimitedUser;
    impl User for LimitedUser {
        fn check(address: usize, len: usize, write: bool) -> bool {
            HostUser::check(address, len, write)
        }
        fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
            HostUser::load(address, output)
        }
        fn store(address: usize, input: &[u8]) -> Result<(), isize> {
            HostUser::store(address, input)
        }
        fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
            HostUser::path(address, output)
        }
        fn console_write(bytes: &[u8]) {
            HostUser::console_write(bytes)
        }
        fn nofile_limit() -> usize {
            TEST_NOFILE.load(Ordering::Relaxed)
        }
    }

    TEST_NOFILE.store(vfs::MAX_FDS, Ordering::Relaxed);
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<LimitedUser, _>(fs, id, args)
    };

    // Create an eventfd and duplicate it sparsely to fd 42 and fd 1000.
    let efd = call(&mut files, &mut fs, 19, [1, 0, 0, 0, 0, 0]);
    assert_eq!(efd, 3);
    assert_eq!(
        call(&mut files, &mut fs, 24, [3, 42, 0o2000000, 0, 0, 0]),
        42
    );
    assert_eq!(call(&mut files, &mut fs, 25, [3, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 25, [42, 1, 0, 0, 0, 0]), 1);
    assert_eq!(
        call(&mut files, &mut fs, 25, [3, 1030, 1000, 0, 0, 0]),
        1000
    );
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), 1);
    // F_DUPFD at already-occupied 1000 allocates 1001 without CLOEXEC.
    assert_eq!(
        call(&mut files, &mut fs, 25, [1000, 0, 1000, 0, 0, 0]),
        1001
    );
    assert_eq!(call(&mut files, &mut fs, 25, [1001, 1, 0, 0, 0, 0]), 0);
    // dup(1000) clears CLOEXEC on the new descriptor.
    let duped = call(&mut files, &mut fs, 23, [1000, 0, 0, 0, 0, 0]);
    assert_eq!(duped, 4);
    assert_eq!(call(&mut files, &mut fs, 25, [4, 1, 0, 0, 0, 0]), 0);
    // dup3(1000, 1000, 0) returns EINVAL; replacing fd 1000 updates CLOEXEC cleanly.
    assert_eq!(call(&mut files, &mut fs, 24, [1000, 1000, 0, 0, 0, 0]), -22);
    assert_eq!(call(&mut files, &mut fs, 24, [3, 1000, 0, 0, 0, 0]), 1000);
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), 0);
    // F_SETFD toggles CLOEXEC on fd 1000; F_DUPFD >= RLIMIT_NOFILE returns EINVAL.
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 2, 1, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), 1);
    assert_eq!(
        call(&mut files, &mut fs, 25, [3, 0, vfs::MAX_FDS, 0, 0, 0]),
        -22
    );
    assert_eq!(
        call(&mut files, &mut fs, 25, [3, 0, usize::MAX, 0, 0, 0]),
        -22
    );

    // procfs /proc/self/fd and /proc/self/fdinfo see fd 42 and fd 1000.
    HostUser::store(0, b"/proc/self/fd/1000\0").unwrap();
    let link_len = call(&mut files, &mut fs, 78, [cwd, 0, 128, 64, 0, 0]);
    assert!(link_len > 0);
    USER.with_borrow(|m| assert_eq!(&m[128..128 + link_len as usize], b"anon_inode:[eventfd]"));
    HostUser::store(0, b"/proc/self/fdinfo/1000\0").unwrap();
    let info_fd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    let info_len = call(&mut files, &mut fs, 63, [info_fd, 128, 256, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let text = core::str::from_utf8(&m[128..128 + info_len]).unwrap();
        assert!(text.contains("eventfd-count:\t1\n"), "{text}");
        assert!(text.contains("flags:\t02000002\n"), "{text}");
    });
    assert_eq!(call(&mut files, &mut fs, 57, [info_fd, 0, 0, 0, 0, 0]), 0);

    // /proc/self/fd getdents64 lists sparse 42, 1000, 1001.
    HostUser::store(0, b"/proc/self/fd\0").unwrap();
    let dir_fd = call(&mut files, &mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let mut seen_42 = false;
    let mut seen_1000 = false;
    let mut seen_1001 = false;
    loop {
        let n = call(&mut files, &mut fs, 61, [dir_fd, 128, 96, 0, 0, 0]);
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        USER.with_borrow(|m| {
            let mut off = 0usize;
            while off < n as usize {
                let rec = u16::from_le_bytes(m[128 + off + 16..128 + off + 18].try_into().unwrap())
                    as usize;
                let name_bytes = &m[128 + off + 19..128 + off + rec];
                let end = name_bytes.iter().position(|&b| b == 0).unwrap();
                match &name_bytes[..end] {
                    b"42" => seen_42 = true,
                    b"1000" => seen_1000 = true,
                    b"1001" => seen_1001 = true,
                    _ => {}
                }
                off += rec;
            }
        });
    }
    assert!(seen_42 && seen_1000 && seen_1001);
    assert_eq!(call(&mut files, &mut fs, 57, [dir_fd, 0, 0, 0, 0, 0]), 0);

    // Multi-chunk poll (>64 entries) with fd 1000 at slot 69.
    let mut pfds = [0u8; 70 * 8];
    for i in 0..70 {
        let target_fd: i32 = if i == 69 { 1000 } else { -1 };
        pfds[i * 8..i * 8 + 4].copy_from_slice(&target_fd.to_le_bytes());
        pfds[i * 8 + 4..i * 8 + 6].copy_from_slice(&1u16.to_le_bytes()); // POLLIN
    }
    HostUser::store(0, &pfds).unwrap();
    HostUser::store(600, &[0u8; 16]).unwrap();
    assert_eq!(call(&mut files, &mut fs, 73, [0, 70, 600, 0, 0, 0]), 1);
    USER.with_borrow(|m| {
        let revents = u16::from_le_bytes(m[69 * 8 + 6..69 * 8 + 8].try_into().unwrap());
        assert_eq!(revents, 1);
    });

    // Select (pselect6) with nfds=1001 and bit 1000 set.
    let mut rset = [0u8; 128];
    rset[1000 / 8] |= 1 << (1000 % 8);
    HostUser::store(16, &rset).unwrap();
    let sel = vfs::select::Select::load::<LimitedUser>(1001, [16, 0, 0]).unwrap();
    assert_eq!(sel.ready::<LimitedUser>(&files, true), Ok((Some(1), false)));
    USER.with_borrow(|m| assert_ne!(m[16 + 1000 / 8] & (1 << (1000 % 8)), 0));

    // Epoll on high epfd 1002 watching high target fd 1000.
    let epfd = call(&mut files, &mut fs, 20, [0, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(
        call(&mut files, &mut fs, 24, [epfd, 1002, 0, 0, 0, 0]),
        1002
    );
    assert_eq!(call(&mut files, &mut fs, 57, [epfd, 0, 0, 0, 0, 0]), 0);
    let mut ev = [0u8; 16];
    ev[0..4].copy_from_slice(&1u32.to_le_bytes()); // EPOLLIN
    ev[8..16].copy_from_slice(&0x1000_cafe_u64.to_le_bytes());
    HostUser::store(0, &ev).unwrap();
    assert_eq!(call(&mut files, &mut fs, 21, [1002, 1, 1000, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 22, [1002, 64, 4, 0, 0, 0]), 1);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[64 + 8..64 + 16].try_into().unwrap()),
            0x1000_cafe
        );
    });

    // Lowering RLIMIT_NOFILE below 1000 still permits accessing already-open fd 1000,
    // while blocking new high allocations.
    TEST_NOFILE.store(500, Ordering::Relaxed);
    assert_eq!(call(&mut files, &mut fs, 24, [3, 1003, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [3, 0, 500, 0, 0, 0]), -22);
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), 1);
    assert_eq!(call(&mut files, &mut fs, 63, [1000, 128, 8, 0, 0, 0]), 8);
    USER.with_borrow(|m| assert_eq!(u64::from_le_bytes(m[128..136].try_into().unwrap()), 1));

    // close_range with CLOSE_RANGE_CLOEXEC + UINT_MAX marks 1000..=1002, then exec closes them.
    TEST_NOFILE.store(vfs::MAX_FDS, Ordering::Relaxed);
    assert_eq!(
        call(
            &mut files,
            &mut fs,
            436,
            [1001, u32::MAX as usize, 4, 0, 0, 0]
        ),
        0
    );
    assert_eq!(call(&mut files, &mut fs, 25, [1001, 1, 0, 0, 0, 0]), 1);
    assert_eq!(call(&mut files, &mut fs, 25, [1002, 1, 0, 0, 0, 0]), 1);
    files.close_on_exec();
    // fd 42, 1000, 1001, 1002 were CLOEXEC and must be closed; fd 3 and 4 remain open.
    assert_eq!(call(&mut files, &mut fs, 25, [42, 1, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [1001, 1, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [1002, 1, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [3, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 25, [4, 1, 0, 0, 0, 0]), 0);
    assert_eq!(files.active_high_fd_chunks(), 0);
    // Select on closed fd 1000 returns EBADF.
    assert_eq!(sel.ready::<LimitedUser>(&files, true), Err(-9));
    // Reusing fd 1000 works, and close_range(3, UINT_MAX, 0) closes all remaining fds cleanly.
    assert_eq!(call(&mut files, &mut fs, 24, [3, 1000, 0, 0, 0, 0]), 1000);
    assert_eq!(
        call(&mut files, &mut fs, 436, [3, u32::MAX as usize, 0, 0, 0, 0]),
        0
    );
    assert_eq!(call(&mut files, &mut fs, 25, [3, 1, 0, 0, 0, 0]), -9);
    assert_eq!(call(&mut files, &mut fs, 25, [1000, 1, 0, 0, 0, 0]), -9);
    assert_eq!(files.active_high_fd_chunks(), 0);
    HostUser::store(0, b"/proc/self/fd/1000\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 78, [cwd, 0, 128, 64, 0, 0]), -2);
}

#[test]
fn worker_fs_context_survives_its_creator_without_affecting_the_leader() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let mut mask = |f: &mut vfs::FileState, value| {
        f.syscall::<HostUser, _>(&mut fs, 166, [value, 0, 0, 0, 0, 0])
    };
    assert_eq!(mask(&mut f, 0o027), 0o022);
    // Share fds, but copy the directory state and creation mask.
    f.clone_files(10, 10, 11, true, true, false).unwrap();
    f.select_task(10, 11).unwrap();
    assert_eq!(mask(&mut f, 0o077), 0o027);
    f.clone_files(10, 11, 12, true, false, true).unwrap();
    f.clone_files(10, 11, 13, false, false, true).unwrap();
    f.exit_task(11);
    f.select_process(13).unwrap();
    assert_eq!(mask(&mut f, 0o037), 0o077);
    f.select_task(10, 12).unwrap();
    assert_eq!(mask(&mut f, 0o007), 0o037);
    f.select_process(10).unwrap();
    assert_eq!(mask(&mut f, 0o022), 0o027);
    f.exit_process(10);
    f.select_process(13).unwrap();
    assert_eq!(mask(&mut f, 0o002), 0o007);
    for _ in 0..1024 {
        f.clone_files(13, 13, 14, true, true, false).unwrap();
        f.exit_task(14);
    }
    f.exit_process(13);
}

#[test]
fn shared_files_release_only_the_last_holder_and_isolate_detached_waiters() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let mut call = |f: &mut vfs::FileState, id, a, b, c| {
        f.syscall::<HostUser, _>(&mut fs, id, [a, b, c, 0, 0, 0])
    };
    assert_eq!(call(&mut f, 59, 0, 0, 0), 0);
    f.clone_files(10, 10, 11, false, true, false).unwrap();
    let mut wait = f.local_fd_wait();
    f.select_process(11).unwrap();
    // Invalid ranges must not detach or change the table.
    assert_eq!(call(&mut f, 436, 9, 3, 2), -22);
    assert_eq!(call(&mut f, 24, 3, 1000, 0), 1000);
    assert_eq!(call(&mut f, 57, 3, 0, 0), 0);
    assert!(wait.changed(&f));
    f.select_process(10).unwrap();
    assert_eq!(call(&mut f, 25, 3, 1, 0), -9);
    assert_eq!(call(&mut f, 25, 1000, 1, 0), 0);
    let mut wait = f.local_fd_wait();
    f.select_process(11).unwrap();
    // Even a range beyond the current table must unshare.
    assert_eq!(
        call(&mut f, 436, u32::MAX as usize, u32::MAX as usize, 2),
        0
    );
    assert_eq!(call(&mut f, 57, 1000, 0, 0), 0);
    assert!(!wait.changed(&f));
    f.exit_process(11);
    f.select_process(10).unwrap();
    f.clone_files(10, 10, 12, true, true, true).unwrap();
    f.exit_task(10);
    f.select_task(10, 12).unwrap();
    // The process still owns its PID, even with the leader slot free.
    assert_eq!(f.clone_files(10, 12, 10, false, true, false), Err(-22));
    assert_eq!(f.clone_files(10, 12, 12, true, true, true), Err(-22));
    assert_eq!(call(&mut f, 25, 1000, 1, 0), 0);
    // Keep a separate reader while the last owner of the shared writer exits.
    f.clone_files(10, 12, 13, false, false, false).unwrap();
    f.select_process(13).unwrap();
    assert_eq!(call(&mut f, 57, 4, 0, 0), 0);
    HostUser::store(128, &[232, 3, 0, 0, 1, 0, 0, 0]).unwrap();
    assert_eq!(f.poll_ready::<HostUser>(128, 1, false), Ok((None, false)));
    f.exit_process(10);
    f.select_process(13).unwrap();
    assert_eq!(call(&mut f, 63, 1000, 64, 1), 0);
    // Reuse one process slot more times than the pool has slots.
    for _ in 0..150 {
        f.clone_files(13, 13, 10, false, true, false).unwrap();
        f.exit_process(10);
    }
    f.select_process(13).unwrap();
    assert_eq!(call(&mut f, 25, 1000, 1, 0), 0);
}

#[test]
fn posix_record_locks_follow_shared_and_detached_file_tables() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    HostUser::store(0, b"/tmp/locked\0").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 56, [(-100isize) as usize, 0, 0o102, 0o600, 0, 0]),
        3
    );
    let mut wrlock = [0u8; 32];
    wrlock[0] = 1;
    HostUser::store(128, &wrlock).unwrap();
    let lock = |f: &mut vfs::FileState, fs: &mut Ext4<'_, Image>| {
        f.syscall::<HostUser, _>(fs, 25, [3, 6, 128, 0, 0, 0])
    };
    assert_eq!(lock(&mut f, &mut fs), 0);
    f.clone_files(10, 10, 11, false, true, false).unwrap();
    f.select_process(11).unwrap();
    assert_eq!(lock(&mut f, &mut fs), 0);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 97, [0x400, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(lock(&mut f, &mut fs), -11);
    f.exit_process(10);
    f.select_process(11).unwrap();
    assert_eq!(lock(&mut f, &mut fs), 0);
}

struct BlockImage(Vec<u8>);
impl ReadAt for BlockImage {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let start = offset as usize;
        out.copy_from_slice(self.0.get(start..start + out.len()).ok_or(Error::Io)?);
        Ok(())
    }
    fn can_write(&self) -> bool {
        true
    }
    fn write_sector(&mut self, sector: u64, data: &[u8; 512]) -> Result<(), Error> {
        let start = sector as usize * 512;
        self.0
            .get_mut(start..start + 512)
            .ok_or(Error::Io)?
            .copy_from_slice(data);
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
#[test]
fn ltp_scratch_requires_writable_blank_media_and_complete_reads() {
    use ltp_device::blank_scratch;
    assert!(!blank_scratch(&mut Image(vec![0; 512])));
    assert!(!blank_scratch(&mut BlockImage(Vec::new())));
    assert!(!blank_scratch(&mut aux_image()));
    let mut disk = BlockImage(vec![0; 65536 + 512]);
    assert!(blank_scratch(&mut disk));
    *disk.0.last_mut().unwrap() = 1;
    assert!(!blank_scratch(&mut disk));

    struct Broken;
    impl ReadAt for Broken {
        fn can_write(&self) -> bool {
            true
        }
        fn size_bytes(&self) -> u64 {
            65536 + 512
        }
        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
            if offset != 0 {
                return Err(Error::Io);
            }
            out.fill(0);
            Ok(())
        }
    }
    assert!(!blank_scratch(&mut Broken));
}

fn aux_image() -> BlockImage {
    let mut bytes = vec![0; 4096];
    bytes[510..]
        .get_mut(..2)
        .unwrap()
        .copy_from_slice(&[85, 170]);
    bytes[450] = 0x83;
    put32(&mut bytes, 454, 2);
    put32(&mut bytes, 458, 4);
    bytes[1024..3072].fill(17);
    BlockImage(bytes)
}

#[test]
fn discovered_block_nodes() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/dev/vda\0").unwrap();
    HostUser::store(32, b"/dev/vdb1\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [cwd, 32, 0, 0, 0, 0]), -2);
    f.register_image(block::Unit::Primary, 0, aux_image())
        .unwrap();
    f.register_image(block::Unit::Auxiliary, 1, aux_image())
        .unwrap();
    assert_eq!(
        f.register_image(block::Unit::Auxiliary, 2, aux_image()),
        Err(Error::NotFound)
    );
    assert_eq!(call!(56, [cwd, 16, 2, 0, 0, 0]), -30);
    assert_eq!(call!(56, [cwd, 32, 2, 0, 0, 0]), 3);
    assert_eq!(call!(80, [3, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(&m[272..276], &0o060600u32.to_le_bytes());
        assert_eq!(&m[288..296], &((252u64 << 8) | 17).to_le_bytes());
    });
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn block_io_bounds() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    f.register_image(block::Unit::Auxiliary, 1, aux_image())
        .unwrap();
    HostUser::store(32, b"/dev/vdb1\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(56, [-100isize as usize, 32, 2, 0, 0, 0]), 3);
    for (cmd, expected) in [
        (0x1260, 4u64),
        (0x80081272, 2048),
        (0x1268, 512),
        (0x125e, 0),
    ] {
        HostUser::store(128, &[0; 8]).unwrap();
        assert_eq!(call!(29, [3, cmd, 128, 0, 0, 0]), 0);
        USER.with_borrow(|m| assert_eq!(&m[128..136], &expected.to_le_bytes()));
    }
    HostUser::store(64, b"abc").unwrap();
    assert_eq!(call!(68, [3, 64, 3, 511, 0, 0]), 3);
    assert_eq!(call!(62, [3, 510, 0, 0, 0, 0]), 510);
    assert_eq!(call!(63, [3, 256, 5, 0, 0, 0]), 5);
    USER.with_borrow(|m| assert_eq!(&m[256..261], b"\x11abc\x11"));
    assert_eq!(call!(62, [3, (-1isize) as usize, 2, 0, 0, 0]), 2047);
    assert_eq!(call!(64, [3, 64, 3, 0, 0, 0]), 1);
    assert_eq!(call!(64, [3, 64, 3, 0, 0, 0]), -28);
    assert_eq!(call!(67, [3, 256, 3, 2048, 0, 0]), 0);
    assert_eq!(call!(82, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(83, [3, 0, 0, 0, 0, 0]), 0);
}

fn fat_image() -> BlockImage {
    let sectors = 32 + 512 + 65525;
    let mut b = vec![0; sectors * 512];
    b[510..512].copy_from_slice(&[85, 170]);
    put16(&mut b, 11, 512);
    b[13] = 1;
    put16(&mut b, 14, 32);
    b[16] = 1;
    put32(&mut b, 32, sectors as u32);
    put32(&mut b, 36, 512);
    put32(&mut b, 44, 2);
    for i in 0..3 {
        put32(&mut b, 32 * 512 + i * 4, 0x0fffffff);
    }
    BlockImage(b)
}

#[test]
fn auxiliary_vfat_lifetime() {
    use vfs::User;
    let mut image = sample();
    let original = image.0.clone();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    f.register_image(block::Unit::Auxiliary, 0, fat_image())
        .unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/dev/vdb\0").unwrap();
    HostUser::store(32, b"/tmp/m\0").unwrap();
    HostUser::store(48, b"vfat\0").unwrap();
    HostUser::store(64, b"/tmp/m/data.txt\0").unwrap();
    HostUser::store(96, b"abc").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [16, 32, 48, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 16, 2, 0, 0, 0]), -16);
    assert_eq!(call!(56, [cwd, 64, 66, 0o644, 0, 0]), 3);
    assert_eq!(call!(64, [3, 96, 3, 0, 0, 0]), 3);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(40, [16, 32, 48, 1, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 64, 2, 0, 0, 0]), -30);
    assert_eq!(call!(56, [cwd, 64, 0, 0, 0, 0]), 3);
    assert_eq!(call!(63, [3, 256, 3, 0, 0, 0]), 3);
    USER.with_borrow(|m| assert_eq!(&m[256..259], b"abc"));
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    // A VFAT lower layer must use the mounted auxiliary volume for both
    // lookup and enumeration, even when the primary disk has no FAT sectors.
    for (addr, path) in [(112, "/tmp/u"), (128, "/tmp/w"), (144, "/tmp/o")] {
        HostUser::store(addr, format!("{path}\0").as_bytes()).unwrap();
        assert_eq!(call!(34, [cwd, addr, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(160, b"overlay\0").unwrap();
    HostUser::store(176, b"lowerdir=/tmp/m,upperdir=/tmp/u,workdir=/tmp/w\0").unwrap();
    HostUser::store(224, b"/tmp/o/data.txt\0").unwrap();
    assert_eq!(call!(40, [0, 144, 160, 0, 176, 0]), 0);
    assert_eq!(call!(56, [cwd, 144, 0, 0, 0, 0]), 3);
    let size = call!(61, [3, 256, 512, 0, 0, 0]);
    assert!(size > 0, "{size}");
    USER.with_borrow(|m| {
        assert!(
            m[256..256 + size as usize]
                .windows(8)
                .any(|entry| entry.eq_ignore_ascii_case(b"data.txt"))
        )
    });
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 224, 0, 0, 0, 0]), 3);
    assert_eq!(call!(63, [3, 256, 3, 0, 0, 0]), 3);
    USER.with_borrow(|m| assert_eq!(&m[256..259], b"abc"));
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call!(39, [144, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(image.0, original);
}

#[test]
fn mounted_device_identity() {
    use vfs::User;
    let mut image = sample();
    let primary = BlockImage(image.0.clone());
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    f.select_process(10).unwrap();
    f.register_image(block::Unit::Primary, 0, primary).unwrap();
    let fat = fat_image();
    let count = fat.size_bytes() as u32 / 512;
    let mut disk = vec![0; 1024];
    disk[510..512].copy_from_slice(&[85, 170]);
    disk[450] = 0x0c;
    put32(&mut disk, 454, 2);
    put32(&mut disk, 458, count);
    disk.extend(fat.0);
    f.register_image(block::Unit::Auxiliary, 1, BlockImage(disk))
        .unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/dev/vdb1\0").unwrap();
    HostUser::store(32, b"/tmp/m\0").unwrap();
    HostUser::store(48, b"vfat\0").unwrap();
    HostUser::store(64, b"/proc/self/mountinfo\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    assert_eq!(call!(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [16, 32, 48, 1, 0, 0]), 0);
    assert_eq!(call!(291, [cwd, 16, 0, 0x17ff, 256, 0]), 0);
    USER.with_borrow(|m| {
        for (offset, n) in [(128, 252u32), (132, 17), (136, 252), (140, 0), (144, 1)] {
            assert_eq!(&m[256 + offset..260 + offset], &n.to_le_bytes());
        }
    });
    assert_eq!(call!(291, [cwd, 32, 0, 0x17ff, 256, 0]), 0);
    let mount_id = USER.with_borrow(|m| u64::from_le_bytes(m[400..408].try_into().unwrap()));
    assert!(mount_id > 2);
    assert_eq!(call!(79, [cwd, 32, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(&m[256..264], &((252u64 << 8) | 17).to_le_bytes()));
    assert_eq!(call!(56, [cwd, 64, 0, 0, 0, 0]), 3);
    let n = call!(63, [3, 256, 600, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|m| {
        let text = std::str::from_utf8(&m[256..256 + n as usize]).unwrap();
        assert!(text.contains("1 1 252:0 / / ro - ext4 /dev/vda ro"));
        assert!(
            text.lines()
                .any(|line| line == format!("{mount_id} 1 252:17 / /tmp/m ro - vfat /dev/vdb1 ro")),
            "{text}"
        );
    });
}

#[test]
fn local_reads_follow_the_owners_pipe_and_stream_until_data_or_eof() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 59, [0; 6]), 0);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 199, [1, 1, 0, 16, 0, 0]),
        0
    );
    files.fork_process(2, 3).unwrap();
    let mut pipe = files.local_io_wait(65, 3).unwrap();
    let mut stream = files.local_io_wait(207, 5).unwrap();
    assert!(files.local_io_wait(206, 5).is_some());
    assert!(files.local_io_wait(64, 4).is_none());
    assert!(files.local_io_wait(63, 0).is_none());
    files.select_process(3).unwrap();
    HostUser::store(200, b"r").unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 64, [4, 200, 1, 0, 0, 0]),
        1
    );
    assert!(pipe.changed(&files));
    assert!(!stream.changed(&files));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [6, 0, 0, 0, 0, 0]),
        0
    );
    assert!(!stream.changed(&files));
    files.select_process(2).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [6, 0, 0, 0, 0, 0]),
        0
    );
    assert!(stream.changed(&files));
}

#[test]
fn tmpfs_writable_upper_layer_supports_upper_work_isolation_xattr_whiteout_and_enospc() {
    use core::sync::atomic::{AtomicI64, Ordering};
    use vfs::User;

    static TEST_SEC: AtomicI64 = AtomicI64::new(100);
    struct TimedUser;
    impl User for TimedUser {
        fn check(address: usize, len: usize, write: bool) -> bool {
            HostUser::check(address, len, write)
        }
        fn load(address: usize, output: &mut [u8]) -> Result<(), isize> {
            HostUser::load(address, output)
        }
        fn store(address: usize, input: &[u8]) -> Result<(), isize> {
            HostUser::store(address, input)
        }
        fn path(address: usize, output: &mut [u8]) -> Result<&str, isize> {
            HostUser::path(address, output)
        }
        fn console_write(bytes: &[u8]) {
            HostUser::console_write(bytes)
        }
        fn realtime() -> Option<(i64, u32)> {
            Some((TEST_SEC.load(Ordering::Relaxed), 500))
        }
    }

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<TimedUser, _>(fs, id, args)
    };

    // Mount a quota-bounded tmpfs (2 blocks = 8 KiB) hosting both upperdir and workdir.
    HostUser::store(0, b"/tmp/ovl_backing\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    HostUser::store(32, b"ovl-tmpfs\0").unwrap();
    HostUser::store(48, b"tmpfs\0").unwrap();
    HostUser::store(64, b"mode=755,uid=0,gid=0,size=8k\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [32, 0, 48, 0, 64, 0]), 0);

    // Create isolated upperdir and workdir inside the same tmpfs mount.
    HostUser::store(0, b"/tmp/ovl_backing/upper\0").unwrap();
    HostUser::store(32, b"/tmp/ovl_backing/work\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 34, [cwd, 32, 0o700, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    let (upper_dev, upper_ino) = USER.with_borrow(|m| {
        (
            u64::from_le_bytes(m[256..264].try_into().unwrap()),
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
        )
    });
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);
    let (work_dev, work_ino) = USER.with_borrow(|m| {
        (
            u64::from_le_bytes(m[256..264].try_into().unwrap()),
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
        )
    });
    assert_ne!(upper_dev, 0);
    assert_eq!(upper_dev, work_dev);
    assert_ne!(upper_ino, work_ino);

    // Stage a file in workdir, set mode/uid/gid/xattr, rename into upperdir.
    TEST_SEC.store(200, Ordering::Relaxed);
    HostUser::store(0, b"/tmp/ovl_backing/work/staged\0").unwrap();
    let fd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o640, 0, 0]) as usize;
    HostUser::store(64, b"upper-data").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [fd, 64, 10, 0, 0, 0]), 10);
    assert_eq!(call(&mut files, &mut fs, 55, [fd, 1000, 2000, 0, 0, 0]), 0);
    HostUser::store(96, b"trusted.overlay.opaque\0").unwrap();
    HostUser::store(128, b"y").unwrap();
    assert_eq!(call(&mut files, &mut fs, 7, [fd, 96, 128, 1, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 57, [fd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(32, b"/tmp/ovl_backing/upper/final\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 0, cwd, 32, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 8, [32, 96, 256, 16, 0, 0]), 1);
    USER.with_borrow(|m| assert_eq!(&m[256..257], b"y"));

    // Symlink gets real timestamps; whiteout char 0:0 node is creatable via mknod.
    TEST_SEC.store(300, Ordering::Relaxed);
    HostUser::store(0, b"final\0").unwrap();
    HostUser::store(32, b"/tmp/ovl_backing/upper/link\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 36, [0, cwd, 32, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut files, &mut fs, 79, [cwd, 32, 256, 0x100, 0, 0]),
        0
    );
    USER.with_borrow(|m| {
        let mtime = i64::from_le_bytes(m[256 + 88..256 + 96].try_into().unwrap());
        assert_eq!(mtime, 300);
    });
    HostUser::store(0, b"/tmp/ovl_backing/upper/wh\0").unwrap();
    assert_eq!(
        call(&mut files, &mut fs, 33, [cwd, 0, 0o020000, 0, 0, 0]),
        0
    );

    // Enforcing size=8k (2 pages): writing at offset 0 (page 0), 4096 (page 1) succeeds,
    // writing at offset 8192 (page 2) fails with ENOSPC (-28).
    HostUser::store(0, b"/tmp/ovl_backing/upper/quota\0").unwrap();
    let qfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(64, b"A").unwrap();
    // final already uses 1 page, link uses 1 page -> 2 pages already used!
    assert_eq!(call(&mut files, &mut fs, 68, [qfd, 64, 1, 0, 0, 0]), -28);
    // Unlink link frees 1 page -> now writing 1 page succeeds, 2nd page hits ENOSPC.
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 32, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 68, [qfd, 64, 1, 0, 0, 0]), 1);
    assert_eq!(call(&mut files, &mut fs, 68, [qfd, 64, 1, 4096, 0, 0]), -28);
    // Truncating to 0 releases page -> writing again succeeds.
    assert_eq!(call(&mut files, &mut fs, 46, [qfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 68, [qfd, 64, 1, 4096, 0, 0]), 1);
    assert_eq!(call(&mut files, &mut fs, 57, [qfd, 0, 0, 0, 0, 0]), 0);

    // statfs reports tmpfs magic and bounded blocks; umount cleans everything up.
    HostUser::store(0, b"/tmp/ovl_backing\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 43, [0, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        let magic = u64::from_le_bytes(m[256..264].try_into().unwrap());
        let blocks = u64::from_le_bytes(m[256 + 16..256 + 24].try_into().unwrap());
        assert_eq!(magic, 0x0102_1994);
        assert_eq!(blocks, 2);
    });
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_mount_validates_options_layers_overlap_and_unmount() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };

    // Prepare lower (on RAM), upper/work (on a dedicated tmpfs), and merged mountpoint.
    for dir in [
        b"/tmp/ovl_lower\0".as_slice(),
        b"/tmp/ovl_tmp\0",
        b"/tmp/ovl_other\0",
        b"/tmp/ovl_merged\0",
    ] {
        HostUser::store(0, dir).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"/tmp/ovl_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/ovl_other\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    for dir in [
        b"/tmp/ovl_tmp/upper\0".as_slice(),
        b"/tmp/ovl_tmp/upper/nested\0",
        b"/tmp/ovl_tmp/work\0",
        b"/tmp/ovl_other/work2\0",
    ] {
        HostUser::store(0, dir).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    // Create a regular file to test ENOTDIR validation.
    HostUser::store(0, b"/tmp/ovl_notdir\0").unwrap();
    let nf = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 57, [nf, 0, 0, 0, 0, 0]), 0);

    let try_mount = |files: &mut vfs::FileState,
                     fs: &mut Ext4<'_, _>,
                     target: &[u8],
                     opts: &[u8],
                     flags: usize| {
        HostUser::store(0, b"overlay\0").unwrap();
        HostUser::store(16, target).unwrap();
        HostUser::store(64, opts).unwrap();
        call(files, fs, 40, [0, 16, 0, flags, 64, 0])
    };

    // Validation failures: missing options, unknown options, multi-lowerdir, non-dir,
    // missing path, cross-fs upper/work, identical upper/work, overlapping upper/work.
    assert_eq!(
        try_mount(&mut files, &mut fs, b"/tmp/ovl_merged\0", b"\0", 0),
        -22
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work,bogus=1\0",
            0
        ),
        -22
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_lower:/tmp,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work\0",
            0
        ),
        -22
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_missing,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work\0",
            0
        ),
        -2
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_notdir,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work\0",
            0
        ),
        -20
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_other/work2\0",
            0
        ),
        -22
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/upper\0",
            0
        ),
        -22
    );
    assert_eq!(
        try_mount(
            &mut files,
            &mut fs,
            b"/tmp/ovl_merged\0",
            b"lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/upper/nested\0",
            0
        ),
        -22
    );

    // Valid mount succeeds and exposes real overlayfs identity + mountinfo + statfs.
    let valid_opts =
        b"lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work\0";
    assert_eq!(
        try_mount(&mut files, &mut fs, b"/tmp/ovl_merged\0", valid_opts, 0),
        0
    );
    // Double mount on occupied target returns EBUSY (-16).
    assert_eq!(
        try_mount(&mut files, &mut fs, b"/tmp/ovl_merged\0", valid_opts, 0),
        -16
    );
    // Backing tmpfs cannot be unmounted while overlay uses it (EBUSY).
    HostUser::store(0, b"/tmp/ovl_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);

    // statfs reports OVERLAYFS_SUPER_MAGIC (0x794c7630).
    HostUser::store(0, b"/tmp/ovl_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 43, [0, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[256..264].try_into().unwrap()),
            0x794c_7630
        );
    });
    // /proc/self/mountinfo contains the live overlay entry.
    HostUser::store(0, b"/proc/self/mountinfo\0").unwrap();
    let mfd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    let mlen = call(&mut files, &mut fs, 63, [mfd, 128, 768, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let text = core::str::from_utf8(&m[128..128 + mlen]).unwrap();
        assert!(text.contains("/tmp/ovl_merged rw - overlay overlay rw,lowerdir=/tmp/ovl_lower,upperdir=/tmp/ovl_tmp/upper,workdir=/tmp/ovl_tmp/work\n"), "{text}");
    });
    assert_eq!(call(&mut files, &mut fs, 57, [mfd, 0, 0, 0, 0, 0]), 0);

    // Unmount succeeds, cleans workdir/work, and allows re-mount and backing tmpfs unmount.
    HostUser::store(0, b"/tmp/ovl_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        try_mount(&mut files, &mut fs, b"/tmp/ovl_merged\0", valid_opts, 0),
        0
    );
    HostUser::store(0, b"/tmp/ovl_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/ovl_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_merged_directories_lookup_getdents_symlinks_and_chdir() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };
    let write_file = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8], data: &[u8]| {
        HostUser::store(0, p).unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
        HostUser::store(128, data).unwrap();
        assert_eq!(
            call(files, fs, 64, [fd, 128, data.len(), 0, 0, 0]),
            data.len() as isize
        );
        assert_eq!(call(files, fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/m_lower\0".as_slice(),
        b"/tmp/m_lower/sub\0",
        b"/tmp/m_lower/dir_vs_file\0",
        b"/tmp/m_tmp\0",
        b"/tmp/m_merged\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(0, b"/tmp/m_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/m_tmp/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/m_tmp/upper/sub\0");
    mkdir(&mut files, &mut fs, b"/tmp/m_tmp/upper/file_vs_dir\0");
    mkdir(&mut files, &mut fs, b"/tmp/m_tmp/work\0");

    // Populate lower and upper trees, including shadowed file, type conflicts, and symlink.
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_lower/sub/lower_only\0",
        b"LOW",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_lower/sub/shared\0",
        b"LOWER_OLD",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_lower/dir_vs_file/inner\0",
        b"HIDDEN",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_lower/file_vs_dir\0",
        b"REPLACED_BY_DIR",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_tmp/upper/sub/upper_only\0",
        b"UP",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_tmp/upper/sub/shared\0",
        b"UPPER_NEW",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/m_tmp/upper/dir_vs_file\0",
        b"NOW_A_FILE",
    );
    HostUser::store(0, b"lower_only\0").unwrap();
    HostUser::store(32, b"/tmp/m_lower/sub/sym\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 36, [0, cwd, 32, 0, 0, 0]), 0);

    // Mount overlay.
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/m_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/m_lower,upperdir=/tmp/m_tmp/upper,workdir=/tmp/m_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // Read upper-shadowed file, lower-only file, and symlink target + follow.
    let read_all = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| -> Vec<u8> {
        HostUser::store(0, p).unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 0, 0, 0, 0]);
        assert!(fd >= 0, "open failed: {fd}");
        let n = call(files, fs, 63, [fd as usize, 256, 64, 0, 0, 0]) as usize;
        assert_eq!(call(files, fs, 57, [fd as usize, 0, 0, 0, 0, 0]), 0);
        USER.with_borrow(|m| m[256..256 + n].to_vec())
    };
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_merged/sub/shared\0"),
        b"UPPER_NEW"
    );
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_merged/sub/lower_only\0"),
        b"LOW"
    );
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_merged/sub/upper_only\0"),
        b"UP"
    );
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_merged/sub/sym\0"),
        b"LOW"
    );
    HostUser::store(0, b"/tmp/m_merged/sub/sym\0").unwrap();
    let rl = call(&mut files, &mut fs, 78, [cwd, 0, 256, 64, 0, 0]) as usize;
    USER.with_borrow(|m| assert_eq!(&m[256..256 + rl], b"lower_only"));
    // Lower file remained completely untouched.
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_lower/sub/shared\0"),
        b"LOWER_OLD"
    );

    // Type conflict checks: upper file shadows lower dir; upper dir shadows lower file.
    assert_eq!(
        read_all(&mut files, &mut fs, b"/tmp/m_merged/dir_vs_file\0"),
        b"NOW_A_FILE"
    );
    HostUser::store(0, b"/tmp/m_merged/dir_vs_file/inner\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]), -20); // ENOTDIR
    HostUser::store(0, b"/tmp/m_merged/file_vs_dir\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        let mode = u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o040000);
    });
    // Missing entry returns ENOENT.
    HostUser::store(0, b"/tmp/m_merged/sub/nope\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]), -2);

    // Merged getdents64 enumerates deduplicated entries across short reads.
    HostUser::store(0, b"/tmp/m_merged/sub\0").unwrap();
    let dfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let mut names: Vec<Vec<u8>> = Vec::new();
    loop {
        let n = call(&mut files, &mut fs, 61, [dfd, 256, 64, 0, 0, 0]);
        assert!(n >= 0);
        if n == 0 {
            break;
        }
        USER.with_borrow(|m| {
            let mut off = 0usize;
            while off < n as usize {
                let rec = u16::from_le_bytes(m[256 + off + 16..256 + off + 18].try_into().unwrap())
                    as usize;
                let raw = &m[256 + off + 19..256 + off + rec];
                let end = raw.iter().position(|&b| b == 0).unwrap();
                names.push(raw[..end].to_vec());
                off += rec;
            }
        });
    }
    names.sort();
    assert_eq!(
        names,
        vec![
            b".".to_vec(),
            b"..".to_vec(),
            b"lower_only".to_vec(),
            b"shared".to_vec(),
            b"sym".to_vec(),
            b"upper_only".to_vec(),
        ]
    );

    // fchdir/chdir, getcwd, relative lookup, mount-root '..', and openat2 RESOLVE_NO_XDEV.
    assert_eq!(call(&mut files, &mut fs, 50, [dfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 57, [dfd, 0, 0, 0, 0, 0]), 0);
    let cwd_len = call(&mut files, &mut fs, 17, [256, 128, 0, 0, 0, 0]) as usize;
    USER.with_borrow(|m| assert_eq!(&m[256..256 + cwd_len], b"/tmp/m_merged/sub\0"));
    assert_eq!(read_all(&mut files, &mut fs, b"lower_only\0"), b"LOW");
    // Crossing '..' twice leaves overlay mount root into /tmp; RESOLVE_NO_XDEV rejects that.
    HostUser::store(0, b"../..\0").unwrap();
    let mut how = [0u8; 24];
    how[16..24].copy_from_slice(&0x01u64.to_le_bytes()); // RESOLVE_NO_XDEV
    HostUser::store(64, &how).unwrap();
    assert_eq!(call(&mut files, &mut fs, 437, [cwd, 0, 64, 24, 0, 0]), -18); // EXDEV
    assert_eq!(call(&mut files, &mut fs, 49, [0; 6]), 0);
    let cwd_len2 = call(&mut files, &mut fs, 17, [256, 128, 0, 0, 0, 0]) as usize;
    USER.with_borrow(|m| assert_eq!(&m[256..256 + cwd_len2], b"/tmp\0"));

    // Clean unmount.
    HostUser::store(0, b"/tmp/m_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

// 分开观察合并路径、原下层文件与复制前打开的只读描述符。修改必须
// 在合并视图可见，同时保留下层原件和合并视图中的逻辑 inode。
#[test]
fn overlayfs_regular_file_copy_up_preserves_lower_and_handles_enospc() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/cu_lower\0".as_slice(),
        b"/tmp/cu_lower/nested\0",
        b"/tmp/cu_tmp\0",
        b"/tmp/cu_merged\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(0, b"/tmp/cu_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/cu_tmp/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/cu_tmp/work\0");

    // Create lower nested file with mode/uid/gid/xattr, a 5000-byte file, and an empty file.
    HostUser::store(0, b"/tmp/cu_lower/nested/doc\0").unwrap();
    let lfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o640, 0, 0]) as usize;
    HostUser::store(128, b"hello lower world").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [lfd, 128, 17, 0, 0, 0]), 17);
    assert_eq!(call(&mut files, &mut fs, 55, [lfd, 100, 200, 0, 0, 0]), 0);
    HostUser::store(64, b"user.tag\0").unwrap();
    HostUser::store(96, b"orig").unwrap();
    assert_eq!(call(&mut files, &mut fs, 7, [lfd, 64, 96, 4, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 57, [lfd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/cu_lower/empty\0").unwrap();
    let efd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o600, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 57, [efd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/cu_lower/big\0").unwrap();
    let bfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(128, &[b'Z'; 500]).unwrap();
    for i in 0..10 {
        assert_eq!(
            call(&mut files, &mut fs, 68, [bfd, 128, 500, i * 500, 0, 0]),
            500
        );
    }
    assert_eq!(call(&mut files, &mut fs, 57, [bfd, 0, 0, 0, 0, 0]), 0);

    // Mount overlay.
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/cu_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/cu_lower,upperdir=/tmp/cu_tmp/upper,workdir=/tmp/cu_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // Stat before copy-up and open read-only fd first.
    HostUser::store(0, b"/tmp/cu_merged/nested/doc\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    let ino_before = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));
    let ro_fd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;

    // Upper nested dir does not exist before copy-up.
    HostUser::store(32, b"/tmp/cu_tmp/upper/nested/doc\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), -2);

    // Open O_RDWR and overwrite prefix via pwrite -> triggers copy-up of parent + file.
    let rw_fd = call(&mut files, &mut fs, 56, [cwd, 0, 2, 0, 0, 0]) as usize;
    HostUser::store(128, b"UPPER").unwrap();
    assert_eq!(call(&mut files, &mut fs, 68, [rw_fd, 128, 5, 6, 0, 0]), 5);
    assert_eq!(call(&mut files, &mut fs, 57, [rw_fd, 0, 0, 0, 0, 0]), 0);

    // Logical inode is preserved; already-opened ro_fd sees the updated bytes!
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
            ino_before
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap()) & 0o777,
            0o640
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 24..256 + 28].try_into().unwrap()),
            100
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 28..256 + 32].try_into().unwrap()),
            200
        );
    });
    assert_eq!(call(&mut files, &mut fs, 67, [ro_fd, 256, 17, 0, 0, 0]), 17);
    USER.with_borrow(|m| assert_eq!(&m[256..273], b"hello UPPER world"));
    assert_eq!(call(&mut files, &mut fs, 57, [ro_fd, 0, 0, 0, 0, 0]), 0);

    // xattr was preserved during copy-up; upperdir has the modified copy; lowerdir is untouched!
    HostUser::store(64, b"user.tag\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 8, [0, 64, 256, 16, 0, 0]), 4);
    USER.with_borrow(|m| assert_eq!(&m[256..260], b"orig"));
    HostUser::store(32, b"/tmp/cu_tmp/upper/nested/doc\0").unwrap();
    let ufd = call(&mut files, &mut fs, 56, [cwd, 32, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 63, [ufd, 256, 17, 0, 0, 0]), 17);
    USER.with_borrow(|m| assert_eq!(&m[256..273], b"hello UPPER world"));
    assert_eq!(call(&mut files, &mut fs, 80, [ufd, 256, 0, 0, 0, 0]), 0);
    let upper_ino_1 = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));
    assert_eq!(call(&mut files, &mut fs, 57, [ufd, 0, 0, 0, 0, 0]), 0);
    // Subsequent chmod/xattr does NOT re-copy-up (same upper inode).
    HostUser::store(8, b"/tmp/cu_merged/nested/doc\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 8, 0o600, 0, 0, 0]), 0);
    HostUser::store(64, b"/tmp/cu_tmp/upper/nested/doc\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 64, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
            upper_ino_1
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap()) & 0o777,
            0o600
        );
    });
    // Lower file stayed completely unchanged.
    HostUser::store(32, b"/tmp/cu_lower/nested/doc\0").unwrap();
    let orig_fd = call(&mut files, &mut fs, 56, [cwd, 32, 0, 0, 0, 0]) as usize;
    assert_eq!(
        call(&mut files, &mut fs, 63, [orig_fd, 256, 17, 0, 0, 0]),
        17
    );
    USER.with_borrow(|m| assert_eq!(&m[256..273], b"hello lower world"));
    assert_eq!(call(&mut files, &mut fs, 57, [orig_fd, 0, 0, 0, 0, 0]), 0);

    // Empty file copy-up via setxattr + truncate on big file.
    HostUser::store(0, b"/tmp/cu_merged/empty\0").unwrap();
    HostUser::store(64, b"user.k\0").unwrap();
    HostUser::store(96, b"v").unwrap();
    assert_eq!(call(&mut files, &mut fs, 5, [0, 64, 96, 1, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 8, [0, 64, 256, 16, 0, 0]), 1);
    HostUser::store(0, b"/tmp/cu_merged/big\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 45, [0, 12, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[256 + 48..256 + 56].try_into().unwrap()),
            12
        )
    });
    // Lower big file still has 5000 bytes!
    HostUser::store(32, b"/tmp/cu_lower/big\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[256 + 48..256 + 56].try_into().unwrap()),
            5000
        )
    });

    // Unmount first overlay, then test partial copy-up rollback on ENOSPC (size=4k tmpfs).
    HostUser::store(0, b"/tmp/cu_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/cu_small\0");
    HostUser::store(0, b"/tmp/cu_small\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    HostUser::store(48, b"size=4k\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 48, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/cu_small/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/cu_small/work\0");
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/cu_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/cu_lower,upperdir=/tmp/cu_small/upper,workdir=/tmp/cu_small/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);
    // Copying up 5000-byte file (needs 2 pages) into 4k (1-page) tmpfs fails with ENOSPC (-28).
    HostUser::store(0, b"/tmp/cu_merged/big\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 56, [cwd, 0, 2, 0, 0, 0]), -28);
    // Neither upper/big nor any stray workdir file was left behind.
    HostUser::store(32, b"/tmp/cu_small/upper/big\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), -2);
    HostUser::store(0, b"/tmp/cu_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/cu_small\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_directory_copy_up_preserves_lower_children_and_identity() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/dcu_lower\0".as_slice(),
        b"/tmp/dcu_lower/parent\0",
        b"/tmp/dcu_lower/parent/child\0",
        b"/tmp/dcu_tmp\0",
        b"/tmp/dcu_merged\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(0, b"/tmp/dcu_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/dcu_tmp/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/dcu_tmp/work\0");

    // Populate lower nested directory with an existing file.
    HostUser::store(0, b"/tmp/dcu_lower/parent/child/keep\0").unwrap();
    let lfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(128, b"KEEP").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [lfd, 128, 4, 0, 0, 0]), 4);
    assert_eq!(call(&mut files, &mut fs, 57, [lfd, 0, 0, 0, 0, 0]), 0);

    // Mount overlay.
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/dcu_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/dcu_lower,upperdir=/tmp/dcu_tmp/upper,workdir=/tmp/dcu_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // Record logical inode of lower-only directory before chmod/chown copy-up.
    HostUser::store(8, b"/tmp/dcu_merged/parent/child\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 8, 256, 0, 0, 0]), 0);
    let dir_ino_before = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));

    // chmod + chown on nested lower directory copies up parent & child dirs ONLY (NOT 'keep'!).
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 8, 0o700, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 54, [cwd, 8, 42, 84, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 8, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
            dir_ino_before
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap()) & 0o777,
            0o700
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 24..256 + 28].try_into().unwrap()),
            42
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 28..256 + 32].try_into().unwrap()),
            84
        );
    });
    // Lower directory metadata remained completely untouched; upperdir does NOT contain 'keep'.
    HostUser::store(64, b"/tmp/dcu_lower/parent/child\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 64, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap()) & 0o777,
            0o755
        );
        assert_eq!(
            u32::from_le_bytes(m[256 + 24..256 + 28].try_into().unwrap()),
            0
        );
    });
    HostUser::store(64, b"/tmp/dcu_tmp/upper/parent/child/keep\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 64, 256, 0, 0, 0]), -2);

    // Create a new file and a new subdir inside the copied-up merged directory.
    HostUser::store(0, b"/tmp/dcu_merged/parent/child/added\0").unwrap();
    let afd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(128, b"NEW").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [afd, 128, 3, 0, 0, 0]), 3);
    assert_eq!(call(&mut files, &mut fs, 57, [afd, 0, 0, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/dcu_merged/parent/child/sub\0");

    // Existing lower child 'keep' AND newly created 'added'/'sub' are ALL visible in merged dir.
    HostUser::store(0, b"/tmp/dcu_merged/parent/child/keep\0").unwrap();
    let kfd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 63, [kfd, 256, 4, 0, 0, 0]), 4);
    USER.with_borrow(|m| assert_eq!(&m[256..260], b"KEEP"));
    assert_eq!(call(&mut files, &mut fs, 57, [kfd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/dcu_merged/parent/child\0").unwrap();
    let dfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let mut names: Vec<Vec<u8>> = Vec::new();
    let n = call(&mut files, &mut fs, 61, [dfd, 256, 512, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let mut off = 0;
        while off < n {
            let rec =
                u16::from_le_bytes(m[256 + off + 16..256 + off + 18].try_into().unwrap()) as usize;
            let raw = &m[256 + off + 19..256 + off + rec];
            let end = raw.iter().position(|&b| b == 0).unwrap();
            names.push(raw[..end].to_vec());
            off += rec;
        }
    });
    names.sort();
    assert_eq!(
        names,
        vec![
            b".".to_vec(),
            b"..".to_vec(),
            b"added".to_vec(),
            b"keep".to_vec(),
            b"sub".to_vec()
        ]
    );
    assert_eq!(call(&mut files, &mut fs, 57, [dfd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/dcu_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_whiteout_deletion_hides_lower_and_handles_recreate_and_open_fd() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };
    let write_file = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8], data: &[u8]| {
        HostUser::store(0, p).unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
        HostUser::store(128, data).unwrap();
        assert_eq!(
            call(files, fs, 64, [fd, 128, data.len(), 0, 0, 0]),
            data.len() as isize
        );
        assert_eq!(call(files, fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/wh_lower\0".as_slice(),
        b"/tmp/wh_lower/sub\0",
        b"/tmp/wh_tmp\0",
        b"/tmp/wh_merged\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(0, b"/tmp/wh_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/wh_tmp/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/wh_tmp/work\0");

    write_file(&mut files, &mut fs, b"/tmp/wh_lower/lower_only\0", b"L1");
    write_file(&mut files, &mut fs, b"/tmp/wh_lower/both\0", b"L2");
    write_file(&mut files, &mut fs, b"/tmp/wh_lower/sub/child\0", b"SUB");

    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/wh_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/wh_lower,upperdir=/tmp/wh_tmp/upper,workdir=/tmp/wh_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // 1. Delete lower-only file while keeping an open fd -> whiteout char 0:0 in upper,
    //    overlay lookup returns ENOENT, open fd still reads old bytes, lower untouched!
    HostUser::store(0, b"/tmp/wh_merged/lower_only\0").unwrap();
    let held_fd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);
    assert_eq!(call(&mut files, &mut fs, 67, [held_fd, 256, 2, 0, 0, 0]), 2);
    USER.with_borrow(|m| assert_eq!(&m[256..258], b"L1"));
    assert_eq!(call(&mut files, &mut fs, 57, [held_fd, 0, 0, 0, 0, 0]), 0);
    // Real char 0:0 whiteout exists in upperdir; lowerdir still has original file!
    HostUser::store(32, b"/tmp/wh_tmp/upper/lower_only\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        let mode = u32::from_le_bytes(m[256 + 16..256 + 20].try_into().unwrap());
        let rdev = u64::from_le_bytes(m[256 + 32..256 + 40].try_into().unwrap());
        assert_eq!(mode & 0o170000, 0o020000);
        assert_eq!(rdev, 0);
    });
    HostUser::store(32, b"/tmp/wh_lower/lower_only\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);

    // 2. Copy-up 'both', then delete it -> MUST NOT expose lower 'both'!
    HostUser::store(0, b"/tmp/wh_merged/both\0").unwrap();
    let bfd = call(&mut files, &mut fs, 56, [cwd, 0, 2, 0, 0, 0]) as usize;
    HostUser::store(128, b"U2").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [bfd, 128, 2, 0, 0, 0]), 2);
    assert_eq!(call(&mut files, &mut fs, 57, [bfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);

    // 3. Recreate 'lower_only' -> replaces whiteout cleanly with new data.
    write_file(&mut files, &mut fs, b"/tmp/wh_merged/lower_only\0", b"NEW");
    HostUser::store(0, b"/tmp/wh_merged/lower_only\0").unwrap();
    let rfd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 63, [rfd, 256, 8, 0, 0, 0]), 3);
    USER.with_borrow(|m| assert_eq!(&m[256..259], b"NEW"));
    assert_eq!(call(&mut files, &mut fs, 57, [rfd, 0, 0, 0, 0, 0]), 0);

    // 4. rmdir on non-empty lower dir returns ENOTEMPTY; after unlinking its child, rmdir succeeds!
    HostUser::store(0, b"/tmp/wh_merged/sub\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0x200, 0, 0, 0]), -39); // ENOTEMPTY
    HostUser::store(32, b"/tmp/wh_merged/sub/child\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 32, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0x200, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);

    // 5. getdents64 on overlay root MUST NOT expose whiteouts ('both', 'sub' hidden; 'lower_only' visible).
    HostUser::store(0, b"/tmp/wh_merged\0").unwrap();
    let dfd = call(&mut files, &mut fs, 56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let n = call(&mut files, &mut fs, 61, [dfd, 256, 512, 0, 0, 0]) as usize;
    let mut names: Vec<Vec<u8>> = Vec::new();
    USER.with_borrow(|m| {
        let mut off = 0;
        while off < n {
            let rec =
                u16::from_le_bytes(m[256 + off + 16..256 + off + 18].try_into().unwrap()) as usize;
            let raw = &m[256 + off + 19..256 + off + rec];
            let end = raw.iter().position(|&b| b == 0).unwrap();
            names.push(raw[..end].to_vec());
            off += rec;
        }
    });
    names.sort();
    assert_eq!(
        names,
        vec![b".".to_vec(), b"..".to_vec(), b"lower_only".to_vec()]
    );
    assert_eq!(call(&mut files, &mut fs, 57, [dfd, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/wh_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_opaque_dirs_and_basic_rename_semantics() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };
    let write_file = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8], data: &[u8]| {
        HostUser::store(0, p).unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
        HostUser::store(128, data).unwrap();
        assert_eq!(
            call(files, fs, 64, [fd, 128, data.len(), 0, 0, 0]),
            data.len() as isize
        );
        assert_eq!(call(files, fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/rn_lower\0".as_slice(),
        b"/tmp/rn_lower/dir\0",
        b"/tmp/rn_lower/merged_dir\0",
        b"/tmp/rn_tmp\0",
        b"/tmp/rn_merged\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(0, b"/tmp/rn_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/rn_tmp/upper\0");
    mkdir(&mut files, &mut fs, b"/tmp/rn_tmp/work\0");

    write_file(&mut files, &mut fs, b"/tmp/rn_lower/dir/old_item\0", b"OLD");
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/rn_lower/src_file\0",
        b"LOWER_SRC",
    );
    write_file(
        &mut files,
        &mut fs,
        b"/tmp/rn_lower/dst_file\0",
        b"LOWER_DST",
    );

    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/rn_merged\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/rn_lower,upperdir=/tmp/rn_tmp/upper,workdir=/tmp/rn_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // 1. Delete lower dir + recreate same name -> opaque directory hides old lower children!
    HostUser::store(0, b"/tmp/rn_merged/dir/old_item\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/rn_merged/dir\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0x200, 0, 0, 0]), 0);
    mkdir(&mut files, &mut fs, b"/tmp/rn_merged/dir\0");
    // trusted.overlay.opaque="y" is persisted on upper/dir (hidden from overlay getxattr!).
    HostUser::store(0, b"/tmp/rn_tmp/upper/dir\0").unwrap();
    HostUser::store(64, b"trusted.overlay.opaque\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 8, [0, 64, 256, 16, 0, 0]), 1);
    USER.with_borrow(|m| assert_eq!(&m[256..257], b"y"));
    // old_item must NOT reappear inside the newly created opaque dir!
    HostUser::store(0, b"/tmp/rn_merged/dir/old_item\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);

    // 2. Rename lower regular file (triggers copy-up + whiteout at old name) overwriting lower dst!
    HostUser::store(0, b"/tmp/rn_merged/src_file\0").unwrap();
    let held_fd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 80, [held_fd, 256, 0, 0, 0, 0]), 0);
    let src_ino = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));
    HostUser::store(32, b"/tmp/rn_merged/dst_file\0").unwrap();
    // RENAME_NOREPLACE rejects existing target with EEXIST (-17).
    assert_eq!(call(&mut files, &mut fs, 276, [cwd, 0, cwd, 32, 1, 0]), -17);
    // Plain rename succeeds, preserves logical inode, hides old name via whiteout, replaces dst!
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 0, cwd, 32, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(u64::from_le_bytes(m[264..272].try_into().unwrap()), src_ino));
    let dfd = call(&mut files, &mut fs, 56, [cwd, 32, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 63, [dfd, 256, 16, 0, 0, 0]), 9);
    USER.with_borrow(|m| assert_eq!(&m[256..265], b"LOWER_SRC"));
    assert_eq!(call(&mut files, &mut fs, 57, [dfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 57, [held_fd, 0, 0, 0, 0, 0]), 0);

    // 3. Lower/merged directory rename returns EXDEV (-18); pure upper dir rename succeeds!
    HostUser::store(0, b"/tmp/rn_merged/merged_dir\0").unwrap();
    HostUser::store(32, b"/tmp/rn_merged/moved_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 0, cwd, 32, 0, 0]), -18);
    mkdir(&mut files, &mut fs, b"/tmp/rn_merged/upper_dir\0");
    HostUser::store(0, b"/tmp/rn_merged/upper_dir\0").unwrap();
    HostUser::store(32, b"/tmp/rn_merged/moved_upper\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 0, cwd, 32, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);

    HostUser::store(0, b"/tmp/rn_merged\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_inode_identity_survives_copy_up_drop_caches_and_isolates_mounts() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let mkdir = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &[u8]| {
        HostUser::store(0, p).unwrap();
        assert_eq!(call(files, fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    };
    let drop_caches = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>| {
        HostUser::store(0, b"/proc/sys/vm/drop_caches\0").unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 1, 0, 0, 0]) as usize;
        HostUser::store(64, b"2\n").unwrap();
        assert_eq!(call(files, fs, 64, [fd, 64, 2, 0, 0, 0]), 2);
        assert_eq!(call(files, fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    };

    for dir in [
        b"/tmp/id_lower\0".as_slice(),
        b"/tmp/id_lower/sub\0",
        b"/tmp/id_tmp1\0",
        b"/tmp/id_tmp2\0",
        b"/tmp/id_ovl1\0",
        b"/tmp/id_ovl2\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    HostUser::store(32, b"tmpfs\0").unwrap();
    for t in [b"/tmp/id_tmp1\0".as_slice(), b"/tmp/id_tmp2\0"] {
        HostUser::store(0, t).unwrap();
        assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    }
    for dir in [
        b"/tmp/id_tmp1/upper\0".as_slice(),
        b"/tmp/id_tmp1/work\0",
        b"/tmp/id_tmp2/upper\0",
        b"/tmp/id_tmp2/work\0",
    ] {
        mkdir(&mut files, &mut fs, dir);
    }
    // Create lower files: one to watch, one unwatched to verify real cache eviction.
    for path in [
        b"/tmp/id_lower/sub/watched\0".as_slice(),
        b"/tmp/id_lower/sub/unwatched\0",
    ] {
        HostUser::store(0, path).unwrap();
        let fd = call(&mut files, &mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
        HostUser::store(64, b"abc").unwrap();
        assert_eq!(call(&mut files, &mut fs, 64, [fd, 64, 3, 0, 0, 0]), 3);
        assert_eq!(call(&mut files, &mut fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    }

    // Mount two independent overlays over the same lowerdir.
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/id_ovl1\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/id_lower,upperdir=/tmp/id_tmp1/upper,workdir=/tmp/id_tmp1/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);
    HostUser::store(16, b"/tmp/id_ovl2\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/id_lower,upperdir=/tmp/id_tmp2/upper,workdir=/tmp/id_tmp2/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // Distinct overlay mounts produce distinct logical inodes.
    HostUser::store(128, b"/tmp/id_ovl1/sub/watched\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 128, 256, 0, 0, 0]), 0);
    let ino1 = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));
    HostUser::store(64, b"/tmp/id_ovl2/sub/watched\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 64, 256, 0, 0, 0]), 0);
    let ino2 = USER.with_borrow(|m| u64::from_le_bytes(m[264..272].try_into().unwrap()));
    assert_ne!(ino1, ino2);

    // Populate unwatched entry into overlay cache, add watch on ovl1/sub/watched.
    HostUser::store(64, b"/tmp/id_ovl1/sub/unwatched\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 64, 256, 0, 0, 0]), 0);
    let ifd = call(&mut files, &mut fs, 26, [0o4000, 0, 0, 0, 0, 0]) as usize; // IN_NONBLOCK
    let wd = call(&mut files, &mut fs, 27, [ifd, 128, 0xfff, 0, 0, 0]);
    assert!(wd > 0);
    let cached_before = files.overlay_cached_nodes();
    assert!(cached_before >= 6);

    // drop_caches=2 genuinely evicts unreferenced overlay nodes (keeping only 2 roots + 1 watched).
    drop_caches(&mut files, &mut fs);
    assert_eq!(files.overlay_cached_nodes(), 3);

    // Direct touch on lowerdir or second overlay mount MUST NOT trigger ovl1 watch.
    HostUser::store(64, b"/tmp/id_lower/sub/watched\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 64, 0o640, 0, 0, 0]), 0);
    HostUser::store(64, b"/tmp/id_ovl2/sub/watched\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 64, 0o600, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 63, [ifd, 256, 256, 0, 0, 0]), -11); // EAGAIN

    // chmod on ovl1/sub/watched after drop_caches triggers copy-up and keeps same logical inode + watch!
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 128, 0o600, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 128, 256, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(u64::from_le_bytes(m[264..272].try_into().unwrap()), ino1));
    let n = call(&mut files, &mut fs, 63, [ifd, 256, 256, 0, 0, 0]);
    assert!(n >= 16);
    USER.with_borrow(|m| {
        assert_eq!(
            i32::from_le_bytes(m[256..260].try_into().unwrap()),
            wd as i32
        );
        assert_eq!(u32::from_le_bytes(m[260..264].try_into().unwrap()), 0x0004); // IN_ATTRIB
    });

    // Another drop_caches + re-open still finds the exact same logical inode and notifies watch!
    drop_caches(&mut files, &mut fs);
    assert_eq!(files.overlay_cached_nodes(), 3);
    let rfd = call(&mut files, &mut fs, 56, [cwd, 128, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 80, [rfd, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| assert_eq!(u64::from_le_bytes(m[264..272].try_into().unwrap()), ino1));
    assert_eq!(call(&mut files, &mut fs, 57, [rfd, 0, 0, 0, 0, 0]), 0);
    let n2 = call(&mut files, &mut fs, 63, [ifd, 256, 256, 0, 0, 0]);
    assert!(n2 >= 32); // IN_OPEN + IN_CLOSE_NOWRITE

    // Removing watch and unmounting cleans up all overlay nodes without leak.
    assert_eq!(
        call(&mut files, &mut fs, 28, [ifd, wd as usize, 0, 0, 0, 0]),
        0
    );
    assert_eq!(call(&mut files, &mut fs, 57, [ifd, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/id_ovl1\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/id_ovl2\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    assert_eq!(files.overlay_cached_nodes(), 0);
}

#[test]
fn overlayfs_inotify07_and_inotify08_semantics_on_ext4_and_ram_lowers() {
    use vfs::User;
    // Build a synthetic EXT4 image containing /lower/dir/file directly on EXT4.
    let mut image = sample();
    let table = 8192;
    // Inode 4 = /lower (dir, block 7), Inode 5 = /lower/dir (dir, block 8),
    // Inode 6 = /lower/dir/file (reg, 5 bytes in block 9).
    for (num, block, is_dir, size) in [(4, 7, true, 4096u32), (5, 8, true, 4096), (6, 9, false, 5)]
    {
        let off = table + (num - 1) * 256;
        image.0.copy_within(table + 256..table + 512, off);
        put16(&mut image.0, off, if is_dir { 0o040755 } else { 0o100644 });
        put32(&mut image.0, off + 4, size);
        put16(&mut image.0, off + 0x38, 1);
        put32(&mut image.0, off + 0x3c, block);
    }
    directory(&mut image.0, 3, &[(4, 2, b"lower")]);
    directory(&mut image.0, 7, &[(5, 2, b"dir"), (6, 1, b"topfile")]);
    directory(&mut image.0, 8, &[(6, 1, b"file")]);
    image.0[9 * 4096..9 * 4096 + 5].copy_from_slice(b"HELLO");

    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };
    let drop_caches = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>| {
        HostUser::store(0, b"/proc/sys/vm/drop_caches\0").unwrap();
        let fd = call(files, fs, 56, [cwd, 0, 1, 0, 0, 0]) as usize;
        HostUser::store(32, b"2\n").unwrap();
        assert_eq!(call(files, fs, 64, [fd, 32, 2, 0, 0, 0]), 2);
        assert_eq!(call(files, fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    };
    let read_events = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, ifd: usize| {
        let mut out: Vec<(i32, u32, Vec<u8>)> = Vec::new();
        let n = call(files, fs, 63, [ifd, 512, 512, 0, 0, 0]);
        if n <= 0 {
            return out;
        }
        USER.with_borrow(|m| {
            let mut slice = &m[512..512 + n as usize];
            while slice.len() >= 16 {
                let wd = i32::from_le_bytes(slice[0..4].try_into().unwrap());
                let mask = u32::from_le_bytes(slice[4..8].try_into().unwrap());
                let name_len = u32::from_le_bytes(slice[12..16].try_into().unwrap()) as usize;
                let name = if name_len > 0 {
                    let raw = &slice[16..16 + name_len];
                    let end = raw.iter().position(|&b| b == 0).unwrap_or(name_len);
                    raw[..end].to_vec()
                } else {
                    Vec::new()
                };
                out.push((wd, mask, name));
                slice = &slice[16 + name_len..];
            }
        });
        out
    };

    // Mount tmpfs upper/work and OverlayFS over real EXT4 /lower.
    for dir in [b"/tmp/i78_tmp\0".as_slice(), b"/tmp/i78_ovl\0"] {
        HostUser::store(0, dir).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"/tmp/i78_tmp\0").unwrap();
    HostUser::store(32, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 32, 0, 0, 0]), 0);
    for dir in [b"/tmp/i78_tmp/upper\0".as_slice(), b"/tmp/i78_tmp/work\0"] {
        HostUser::store(0, dir).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/i78_ovl\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/lower,upperdir=/tmp/i78_tmp/upper,workdir=/tmp/i78_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // --- inotify07 flow: file watch -> drop_caches=2 -> chmod copy-up -> open/close + coalescing ---
    let ifd7 = call(&mut files, &mut fs, 26, [0o4000, 0, 0, 0, 0, 0]) as usize;
    HostUser::store(160, b"/tmp/i78_ovl/topfile\0").unwrap();
    let wd7 = call(&mut files, &mut fs, 27, [ifd7, 160, 0x002c, 0, 0, 0]) as i32; // IN_ATTRIB|IN_OPEN|IN_CLOSE_WRITE
    assert!(wd7 > 0);
    drop_caches(&mut files, &mut fs);
    // Two consecutive chmods coalesce into one IN_ATTRIB; first triggers file copy-up.
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 160, 0o600, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 160, 0o600, 0, 0, 0]), 0);
    // Open O_RDWR and close -> IN_OPEN + IN_CLOSE_WRITE.
    let f7 = call(&mut files, &mut fs, 56, [cwd, 160, 2, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 57, [f7, 0, 0, 0, 0, 0]), 0);
    // Direct access to upperdir/topfile MUST NOT pollute overlay watch.
    HostUser::store(200, b"/tmp/i78_tmp/upper/topfile\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 200, 0o644, 0, 0, 0]), 0);
    // Re-adding watch returns the exact same wd.
    assert_eq!(
        call(&mut files, &mut fs, 27, [ifd7, 160, 0x002c, 0, 0, 0]) as i32,
        wd7
    );
    assert_eq!(
        read_events(&mut files, &mut fs, ifd7),
        vec![
            (wd7, 0x0004, Vec::new()), // IN_ATTRIB (coalesced)
            (wd7, 0x0020, Vec::new()), // IN_OPEN
            (wd7, 0x0008, Vec::new()), // IN_CLOSE_WRITE
        ]
    );
    assert_eq!(
        call(&mut files, &mut fs, 28, [ifd7, wd7 as usize, 0, 0, 0, 0]),
        0
    );
    assert_eq!(call(&mut files, &mut fs, 57, [ifd7, 0, 0, 0, 0, 0]), 0);

    // --- inotify08 flow: dir watch -> drop_caches=2 -> chmod dir copy-up -> modify child file ---
    let ifd8 = call(&mut files, &mut fs, 26, [0o4000, 0, 0, 0, 0, 0]) as usize;
    HostUser::store(160, b"/tmp/i78_ovl/dir\0").unwrap();
    HostUser::store(200, b"/tmp/i78_ovl/dir/file\0").unwrap();
    let wd8 = call(&mut files, &mut fs, 27, [ifd8, 160, 0x002c, 0, 0, 0]) as i32;
    assert!(wd8 > 0);
    drop_caches(&mut files, &mut fs);
    // chmod dir triggers directory copy-up -> IN_ISDIR | IN_ATTRIB with empty name.
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 160, 0o700, 0, 0, 0]), 0);
    // Modify child file inside copied-up dir: chmod + open(O_RDWR) + close.
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 200, 0o600, 0, 0, 0]), 0);
    let f8 = call(&mut files, &mut fs, 56, [cwd, 200, 2, 0, 0, 0]) as usize;
    HostUser::store(240, b"WORLD").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [f8, 240, 5, 0, 0, 0]), 5);
    assert_eq!(call(&mut files, &mut fs, 57, [f8, 0, 0, 0, 0, 0]), 0);
    // Direct upper/dir mutation MUST NOT pollute overlay dir watch.
    HostUser::store(260, b"/tmp/i78_tmp/upper/dir\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 260, 0o755, 0, 0, 0]), 0);
    // Re-adding watch on ovl/dir returns exact same wd8.
    assert_eq!(
        call(&mut files, &mut fs, 27, [ifd8, 160, 0x002c, 0, 0, 0]) as i32,
        wd8
    );
    assert_eq!(
        read_events(&mut files, &mut fs, ifd8),
        vec![
            (wd8, 0x4000_0004, Vec::new()),  // IN_ISDIR | IN_ATTRIB
            (wd8, 0x0004, b"file".to_vec()), // child IN_ATTRIB
            (wd8, 0x0020, b"file".to_vec()), // child IN_OPEN
            (wd8, 0x0008, b"file".to_vec()), // child IN_CLOSE_WRITE
        ]
    );
    assert_eq!(call(&mut files, &mut fs, 57, [ifd8, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/i78_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/i78_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn overlayfs_metadata_procfs_remount_busy_unmount_and_lifecycle() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files
        .start_case(&mut fs, ext4::ROOT, Some("s36_ws"))
        .unwrap();
    files.select_process(2).unwrap();
    let cwd = (-100isize) as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };

    let read_text = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, path: &[u8]| {
        HostUser::store(400, path).unwrap();
        let fd = call(files, fs, 56, [cwd, 400, 0, 0, 0, 0]);
        assert!(
            fd >= 3,
            "open {:?} failed: {fd}",
            core::str::from_utf8(path)
        );
        let mut out = Vec::new();
        loop {
            let n = call(files, fs, 63, [fd as usize, 512, 512, 0, 0, 0]);
            assert!(n >= 0, "read failed: {n}");
            if n == 0 {
                break;
            }
            let mut chunk = vec![0u8; n as usize];
            HostUser::load(512, &mut chunk).unwrap();
            out.extend_from_slice(&chunk);
        }
        assert_eq!(call(files, fs, 57, [fd as usize, 0, 0, 0, 0, 0]), 0);
        String::from_utf8(out).unwrap()
    };
    let read_events = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, ifd: usize| {
        let mut events = Vec::new();
        let n = call(files, fs, 63, [ifd, 512, 512, 0, 0, 0]);
        assert!(n == -11 || n >= 0, "inotify read failed: {n}");
        if n <= 0 {
            return events;
        }
        let mut buf = vec![0u8; n as usize];
        HostUser::load(512, &mut buf).unwrap();
        let mut pos = 0;
        while pos + 16 <= buf.len() {
            let wd = i32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
            let mask = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            let len = u32::from_le_bytes(buf[pos + 12..pos + 16].try_into().unwrap()) as usize;
            let raw = &buf[pos + 16..pos + 16 + len];
            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            events.push((wd, mask, raw[..end].to_vec()));
            pos += 16 + len;
        }
        events
    };

    // Prepare backing tmpfs (upper/work/lower) and mountpoints.
    for path in [
        b"/tmp/s36_tmp\0".as_slice(),
        b"/tmp/s36_ovl\0".as_slice(),
        b"/tmp/s36_other_tmp\0".as_slice(),
    ] {
        HostUser::store(0, path).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"tmpfs\0").unwrap();
    HostUser::store(16, b"/tmp/s36_tmp\0").unwrap();
    HostUser::store(48, b"size=128k\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 48, 0]), 0);
    HostUser::store(16, b"/tmp/s36_other_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 0, 0]), 0);
    for path in [
        b"/tmp/s36_tmp/lower\0".as_slice(),
        b"/tmp/s36_tmp/lower/sub\0".as_slice(),
        b"/tmp/s36_tmp/upper\0".as_slice(),
        b"/tmp/s36_tmp/work\0".as_slice(),
        b"/tmp/s36_tmp/nested_u\0".as_slice(),
        b"/tmp/s36_tmp/nested_w\0".as_slice(),
    ] {
        HostUser::store(0, path).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"/tmp/s36_tmp/lower/base.txt\0").unwrap();
    let lfd = call(&mut files, &mut fs, 56, [cwd, 0, 0x40 | 2, 0o644, 0, 0]) as usize;
    HostUser::store(64, b"lower-data").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [lfd, 64, 10, 0, 0, 0]), 10);
    assert_eq!(call(&mut files, &mut fs, 57, [lfd, 0, 0, 0, 0, 0]), 0);

    // Mount OverlayFS with custom source name (use non-zero address so source != NULL).
    HostUser::store(8, b"ovl-s36\0").unwrap();
    HostUser::store(24, b"/tmp/s36_ovl\0").unwrap();
    HostUser::store(48, b"overlay\0").unwrap();
    HostUser::store(
        80,
        b"lowerdir=/tmp/s36_tmp/lower,upperdir=/tmp/s36_tmp/upper,workdir=/tmp/s36_tmp/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [8, 24, 48, 0, 80, 0]), 0);
    assert_eq!(files.overlay_mount_count(), 1);

    // 1. stat / fstat / statx & statfs / fstatfs metadata identity.
    HostUser::store(0, b"/tmp/s36_ovl/base.txt\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), 0);
    let mut st_buf = [0u8; 128];
    HostUser::load(256, &mut st_buf).unwrap();
    let st_dev = u64::from_le_bytes(st_buf[0..8].try_into().unwrap());
    let st_ino = u64::from_le_bytes(st_buf[8..16].try_into().unwrap());
    let st_minor = (st_dev & 0xff) | ((st_dev >> 12) & !0xff);
    assert!(st_minor > 1024, "overlay minor must be disjoint from tmpfs");

    let ofd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 80, [ofd, 512, 0, 0, 0, 0]), 0);
    let mut fst_buf = [0u8; 128];
    HostUser::load(512, &mut fst_buf).unwrap();
    assert_eq!(st_buf[..16], fst_buf[..16]);

    assert_eq!(
        call(&mut files, &mut fs, 291, [cwd, 0, 0, 0x07ff, 512, 0]),
        0
    );
    let mut stx_buf = [0u8; 256];
    HostUser::load(512, &mut stx_buf).unwrap();
    let stx_ino = u64::from_le_bytes(stx_buf[32..40].try_into().unwrap());
    let stx_dev_minor = u32::from_le_bytes(stx_buf[140..144].try_into().unwrap());
    assert_eq!(stx_ino, st_ino);
    assert_eq!(u64::from(stx_dev_minor), st_minor);

    // statfs & fstatfs report OVERLAYFS_SUPER_MAGIC and distinct f_fsid from backing tmpfs.
    HostUser::store(0, b"/tmp/s36_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 43, [0, 512, 0, 0, 0, 0]), 0);
    let mut sfs_ovl = [0u8; 120];
    HostUser::load(512, &mut sfs_ovl).unwrap();
    assert_eq!(
        u64::from_le_bytes(sfs_ovl[0..8].try_into().unwrap()),
        0x794c_7630
    );
    let ovl_fsid = u64::from_le_bytes(sfs_ovl[56..64].try_into().unwrap());
    assert_eq!(
        u64::from_le_bytes(sfs_ovl[80..88].try_into().unwrap()),
        0x20 // ST_VALID, rw
    );
    assert_eq!(call(&mut files, &mut fs, 44, [ofd, 512, 0, 0, 0, 0]), 0);
    let mut fsfs_ovl = [0u8; 120];
    HostUser::load(512, &mut fsfs_ovl).unwrap();
    assert_eq!(sfs_ovl, fsfs_ovl);

    HostUser::store(0, b"/tmp/s36_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 43, [0, 512, 0, 0, 0, 0]), 0);
    let mut sfs_tmp = [0u8; 120];
    HostUser::load(512, &mut sfs_tmp).unwrap();
    let tmp_fsid = u64::from_le_bytes(sfs_tmp[56..64].try_into().unwrap());
    assert_ne!(ovl_fsid, tmp_fsid);

    // 2. /proc/self/mountinfo, /proc/<pid>/mountinfo, /proc/self/mounts, /proc/self/fd & fdinfo.
    let mountinfo = read_text(&mut files, &mut fs, b"/proc/self/mountinfo\0");
    let pid_mountinfo = read_text(&mut files, &mut fs, b"/proc/2/mountinfo\0");
    assert_eq!(mountinfo, pid_mountinfo);
    let ovl_line = mountinfo
        .lines()
        .find(|line| line.contains(" /tmp/s36_ovl "))
        .expect("overlay line in mountinfo");
    let fields: Vec<&str> = ovl_line.split_whitespace().collect();
    let mnt_id_1: u32 = fields[0].parse().unwrap();
    let parent_mnt_id: u32 = fields[1].parse().unwrap();
    assert!(mnt_id_1 >= 1028);
    assert_eq!(parent_mnt_id, 1);
    assert_eq!(fields[2], format!("0:{st_minor}"));
    assert!(ovl_line.contains("rw - overlay ovl-s36 rw,lowerdir=/tmp/s36_tmp/lower,upperdir=/tmp/s36_tmp/upper,workdir=/tmp/s36_tmp/work"));

    let mounts = read_text(&mut files, &mut fs, b"/proc/self/mounts\0");
    assert!(mounts.contains("ovl-s36 /tmp/s36_ovl overlay rw,lowerdir=/tmp/s36_tmp/lower,upperdir=/tmp/s36_tmp/upper,workdir=/tmp/s36_tmp/work 0 0"));

    let fdinfo_path = format!("/proc/self/fdinfo/{ofd}\0");
    let fdinfo = read_text(&mut files, &mut fs, fdinfo_path.as_bytes());
    assert!(fdinfo.contains(&format!("mnt_id:\t{mnt_id_1}\n")));
    assert!(fdinfo.contains(&format!("ino:\t{st_ino}\n")));

    let fdlink_path = format!("/proc/self/fd/{ofd}\0");
    HostUser::store(0, fdlink_path.as_bytes()).unwrap();
    let n = call(&mut files, &mut fs, 78, [cwd, 0, 512, 256, 0, 0]);
    assert!(n > 0);
    let mut link_buf = vec![0u8; n as usize];
    HostUser::load(512, &mut link_buf).unwrap();
    assert_eq!(&link_buf, b"/tmp/s36_ovl/base.txt");

    // Unlink while open + drop_caches=2 -> /proc/self/fd/<fd> reports " (deleted)".
    HostUser::store(0, b"/tmp/s36_ovl/ephemeral.txt\0").unwrap();
    let efd = call(&mut files, &mut fs, 56, [cwd, 0, 0x40 | 2, 0o644, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/proc/sys/vm/drop_caches\0").unwrap();
    let dc = call(&mut files, &mut fs, 56, [cwd, 0, 1, 0, 0, 0]) as usize;
    HostUser::store(64, b"2\n").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [dc, 64, 2, 0, 0, 0]), 2);
    assert_eq!(call(&mut files, &mut fs, 57, [dc, 0, 0, 0, 0, 0]), 0);
    let efdlink = format!("/proc/self/fd/{efd}\0");
    HostUser::store(0, efdlink.as_bytes()).unwrap();
    let n = call(&mut files, &mut fs, 78, [cwd, 0, 512, 256, 0, 0]);
    assert!(n > 0);
    let mut elink = vec![0u8; n as usize];
    HostUser::load(512, &mut elink).unwrap();
    assert_eq!(&elink, b"/tmp/s36_ovl/ephemeral.txt (deleted)");

    // 3. MS_REMOUNT rw -> ro rejected with EBUSY while writable fd open; succeeds after close.
    HostUser::store(0, b"/tmp/s36_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 0, 32 | 1, 0, 0]), -16);
    assert_eq!(call(&mut files, &mut fs, 57, [efd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 0, 32 | 1, 0, 0]), 0);
    // Read-only overlay reports ST_RDONLY and rejects mutations with EROFS (-30).
    assert_eq!(call(&mut files, &mut fs, 43, [0, 512, 0, 0, 0, 0]), 0);
    HostUser::load(512, &mut sfs_ovl).unwrap();
    assert_eq!(
        u64::from_le_bytes(sfs_ovl[80..88].try_into().unwrap()),
        0x21
    );
    HostUser::store(0, b"/tmp/s36_ovl/blocked\0").unwrap();
    assert_eq!(
        call(&mut files, &mut fs, 56, [cwd, 0, 0x40 | 1, 0o644, 0, 0]),
        -30
    );
    // Remount back to rw.
    HostUser::store(0, b"/tmp/s36_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 0, 0, 32, 0, 0]), 0);

    // 4. Busy unmount checks (open file, open dir, cwd, chroot, nested tmpfs, nested overlay)
    //    must fail EBUSY (-16) and MUST NOT emit spurious IN_UNMOUNT events!
    let ifd = call(&mut files, &mut fs, 26, [0o4000, 0, 0, 0, 0, 0]) as usize;
    HostUser::store(0, b"/tmp/s36_ovl\0").unwrap();
    let wd_root = call(&mut files, &mut fs, 27, [ifd, 0, 0x0004, 0, 0, 0]) as i32;
    assert!(wd_root > 0);
    // (a) open regular file fd (ofd still open)
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call(&mut files, &mut fs, 57, [ofd, 0, 0, 0, 0, 0]), 0);
    // (b) open directory fd
    HostUser::store(64, b"/tmp/s36_ovl/sub\0").unwrap();
    let dfd = call(&mut files, &mut fs, 56, [cwd, 64, 0x10000, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call(&mut files, &mut fs, 57, [dfd, 0, 0, 0, 0, 0]), 0);
    // (c) process cwd inside overlay
    assert_eq!(call(&mut files, &mut fs, 49, [64, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    HostUser::store(64, b"/\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 49, [64, 0, 0, 0, 0, 0]), 0);
    // (d) child process chroot inside overlay + mountinfo chroot visibility
    files.fork_process(2, 3).unwrap();
    files.select_process(3).unwrap();
    HostUser::store(64, b"/tmp/s36_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 51, [64, 0, 0, 0, 0, 0]), 0);
    files.select_process(2).unwrap();
    // Parent cannot unmount while child's root is inside overlay.
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    // /proc/3/mountinfo is formatted relative to child pid 3's chroot (/tmp/s36_ovl -> "/"),
    // hiding external mounts outside the chroot.
    let child_mi = read_text(&mut files, &mut fs, b"/proc/3/mountinfo\0");
    assert!(child_mi.contains(" / rw - overlay ovl-s36 "));
    assert!(!child_mi.contains(" /tmp/s36_tmp "));
    files.exit_process(3);
    files.select_process(2).unwrap();
    // (e) nested tmpfs inside overlay
    HostUser::store(64, b"/tmp/s36_ovl/sub\0").unwrap();
    HostUser::store(96, b"tmpfs\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [96, 64, 96, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call(&mut files, &mut fs, 39, [64, 0, 0, 0, 0, 0]), 0);
    // (f) nested overlay inside overlay
    HostUser::store(96, b"overlay\0").unwrap();
    HostUser::store(
        128,
        b"lowerdir=/tmp/s36_tmp/lower,upperdir=/tmp/s36_tmp/nested_u,workdir=/tmp/s36_tmp/nested_w\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [96, 64, 96, 0, 128, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call(&mut files, &mut fs, 39, [64, 0, 0, 0, 0, 0]), 0);
    // No spurious IN_UNMOUNT from any of the failed busy unmounts!
    assert!(read_events(&mut files, &mut fs, ifd).is_empty());

    // Backing tmpfs cannot be unmounted while overlay uses it.
    HostUser::store(64, b"/tmp/s36_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [64, 0, 0, 0, 0, 0]), -16);

    // 5. Clean unmount: emits [IN_UNMOUNT, IN_IGNORED], frees all nodes, removes empty work/work.
    HostUser::store(0, b"/tmp/s36_ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    assert_eq!(files.overlay_mount_count(), 0);
    assert_eq!(files.overlay_cached_nodes(), 0);
    assert_eq!(
        read_events(&mut files, &mut fs, ifd),
        vec![
            (wd_root, 0x2000, Vec::new()), // IN_UNMOUNT
            (wd_root, 0x8000, Vec::new()), // IN_IGNORED
        ]
    );
    assert_eq!(call(&mut files, &mut fs, 57, [ifd, 0, 0, 0, 0, 0]), 0);
    // Internal work/work staging dir removed after clean unmount.
    HostUser::store(0, b"/tmp/s36_tmp/work/work\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);

    // 6. Repeated mount/unmount loop (16 cycles > MAX_MOUNTS=8): monotonic mnt_id, zero leaks.
    let mut prev_mnt_id = mnt_id_1;
    for _ in 0..16 {
        HostUser::store(0, b"overlay\0").unwrap();
        HostUser::store(16, b"/tmp/s36_ovl\0").unwrap();
        HostUser::store(
            80,
            b"lowerdir=/tmp/s36_tmp/lower,upperdir=/tmp/s36_tmp/upper,workdir=/tmp/s36_tmp/work\0",
        )
        .unwrap();
        assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 80, 0]), 0);
        let mi = read_text(&mut files, &mut fs, b"/proc/self/mountinfo\0");
        let line = mi
            .lines()
            .find(|l| l.contains(" /tmp/s36_ovl "))
            .expect("loop overlay mountinfo");
        let mid: u32 = line.split_whitespace().next().unwrap().parse().unwrap();
        assert!(mid > prev_mnt_id);
        prev_mnt_id = mid;
        // Touch a file inside overlay each cycle.
        HostUser::store(32, b"/tmp/s36_ovl/base.txt\0").unwrap();
        assert_eq!(call(&mut files, &mut fs, 79, [cwd, 32, 256, 0, 0, 0]), 0);
        assert_eq!(call(&mut files, &mut fs, 39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(files.overlay_mount_count(), 0);
        assert_eq!(files.overlay_cached_nodes(), 0);
    }
    // Coexisting unrelated tmpfs remains mounted and intact; backing tmpfs now unmounts cleanly.
    let mi_after = read_text(&mut files, &mut fs, b"/proc/self/mountinfo\0");
    assert!(mi_after.contains(" /tmp/s36_other_tmp "));
    HostUser::store(0, b"/tmp/s36_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/s36_other_tmp\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);

    // 7. Workspace reset (both same-workspace and fresh-workspace) cleans active OverlayFS mounts.
    for path in [
        b"/tmp/s36_ram_l\0".as_slice(),
        b"/tmp/s36_ram_u\0".as_slice(),
        b"/tmp/s36_ram_w\0".as_slice(),
        b"/tmp/s36_ram_m\0".as_slice(),
    ] {
        HostUser::store(0, path).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/s36_ram_m\0").unwrap();
    HostUser::store(
        80,
        b"lowerdir=/tmp/s36_ram_l,upperdir=/tmp/s36_ram_u,workdir=/tmp/s36_ram_w\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 80, 0]), 0);
    assert_eq!(files.overlay_mount_count(), 1);
    // Same-workspace reset clears mounts, nodes, and empty work/work.
    files.start_case(&mut fs, 2, Some("s36_ws")).unwrap();
    assert_eq!(files.overlay_mount_count(), 0);
    assert_eq!(files.overlay_cached_nodes(), 0);
    HostUser::store(0, b"/tmp/s36_ram_w/work\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2);
    // Fresh-workspace reset clears everything cleanly.
    files.reset(&mut fs, 2);
    assert_eq!(files.overlay_mount_count(), 0);
    assert_eq!(files.overlay_cached_nodes(), 0);
}

fn stage4_case(label: &'static str, run: impl FnOnce(&mut dyn FnMut(usize, [usize; 6]) -> isize)) {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.start_case(&mut fs, ext4::ROOT, Some(label)).unwrap();
    files.select_process(2).unwrap();
    run(&mut |id, args| files.syscall::<HostUser, _>(&mut fs, id, args));
}

fn user_word(address: usize) -> u64 {
    use vfs::User;
    let mut word = [0; 8];
    HostUser::load(address, &mut word).unwrap();
    u64::from_le_bytes(word)
}

#[test]
fn stage37_nosymfollow() {
    use vfs::User;
    stage4_case("nosym", |call| {
        let cwd = (-100isize) as usize;
        HostUser::store(32, b"/tmp/ns\0").unwrap();
        HostUser::store(64, b"tmpfs\0").unwrap();
        HostUser::store(96, b"/tmp/ns/link\0").unwrap();
        HostUser::store(128, b"/tmp\0").unwrap();
        assert_eq!(call(34, [cwd, 32, 0o777, 0, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 64, 256, 0, 0]), 0);
        assert_eq!(call(36, [128, cwd, 96, 0, 0, 0]), 0);
        assert_eq!(call(56, [cwd, 96, 0, 0, 0, 0]), -40);
        assert_eq!(call(78, [cwd, 96, 256, 64, 0, 0]), 4);
        assert_eq!(call(79, [cwd, 96, 256, 256, 0, 0]), 0);
        let fd = call(56, [cwd, 96, 0o10400000, 0, 0, 0]);
        assert!(fd >= 3);
        for (nr, arg) in [(43, 32), (44, fd as usize)] {
            assert_eq!(call(nr, [arg, 256, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(336) & 8192, 8192);
        }
        assert_eq!(call(40, [0, 32, 0, 32, 0, 0]), 0);
        assert!(call(56, [cwd, 96, 0, 0, 0, 0]) >= 3);
    });
}

fn stage4_text(call: &mut dyn FnMut(usize, [usize; 6]) -> isize, path: &[u8]) -> String {
    use vfs::User;
    HostUser::store(440, path).unwrap();
    let fd = call(56, [(-100isize) as usize, 440, 0, 0, 0, 0]);
    assert!(fd >= 3, "open: {fd}");
    let mut text = Vec::new();
    loop {
        let n = call(63, [fd as usize, 512, 512, 0, 0, 0]);
        assert!(n >= 0, "read: {n}");
        if n == 0 {
            break;
        }
        USER.with_borrow(|buf| text.extend_from_slice(&buf[512..512 + n as usize]));
    }
    assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
    String::from_utf8(text).unwrap()
}

#[test]
fn stage38_mount_identity() {
    use vfs::User;
    stage4_case("views", |call| {
        let cwd = (-100isize) as usize;
        HostUser::store(32, b"/tmp/view x\0").unwrap();
        HostUser::store(64, b"tmpfs\0").unwrap();
        assert_eq!(call(34, [cwd, 32, 0o777, 0, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 64, 256, 0, 0]), 0);
        let fd = call(56, [cwd, 32, 0, 0, 0, 0]);
        assert!(fd >= 3);
        assert_eq!(call(291, [cwd, 32, 0, 4096, 128, 0]), 0);
        let id = user_word(272);
        assert!(id >= 1028);
        let info = stage4_text(call, b"/proc/2/mountinfo\0");
        assert!(
            info.lines()
                .any(|line| line.starts_with(&format!("{id} 1 "))
                    && line.contains(" / /tmp/view\\040x rw,nosymfollow - tmpfs")),
            "{info}"
        );
        let text = stage4_text(call, format!("/proc/self/fdinfo/{fd}\0").as_bytes());
        assert!(text.contains(&format!("mnt_id:\t{id}\n")));
    });
}

#[test]
fn stage39_bind() {
    use vfs::User;
    stage4_case("bind", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, "/tmp/a/f"),
            (128, "/tmp/b/f"),
            (160, "/file"),
            (192, "tmpfs"),
            (224, "/tmp/b/sub"),
            (256, "/tmp/a/sub"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        assert_eq!(call(40, [0, 32, 192, 0, 0, 0]), 0);
        assert_eq!(call(40, [32, 64, 0, 4096, 0, 0]), 0);
        let fd = call(56, [cwd, 128, 66, 0o666, 0, 0]);
        assert!(fd >= 3, "{fd}");
        assert_eq!(call(64, [fd as usize, 192, 5, 0, 0, 0]), 5);
        assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
        assert_eq!(stage4_text(call, b"/tmp/a/f\0"), "tmpfs");
        assert_eq!(call(34, [cwd, 256, 0o777, 0, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 224, 512, 0, 0, 0]), 0);
        assert_eq!(call(291, [cwd, 96, 0, 4096, 512, 0]), 0);
        assert_eq!(call(291, [cwd, 128, 0, 4096, 768, 0]), 0);
        assert_eq!(user_word(544), user_word(800));
        assert_ne!(user_word(656), user_word(912));
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 128, 512, 0, 0, 0]), -2);
        assert_eq!(call(40, [160, 96, 0, 4096, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 96, 512, 0, 0, 0]), 0);
        assert_eq!(user_word(520), 3);
        let info = stage4_text(call, b"/proc/self/mountinfo\0");
        assert!(info.contains(" /file /tmp/a/f ro "), "{info}");
        assert_eq!(call(39, [96, 0, 0, 0, 0, 0]), 0);
        assert_eq!(stage4_text(call, b"/tmp/a/f\0"), "tmpfs");
        assert_eq!(call(40, [64, 64, 0, 4096, 0, 0]), 0);
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn stage39_ro() {
    use vfs::User;
    stage4_case("bind_ro", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, "/tmp/a/f"),
            (128, "/tmp/b/f"),
            (160, "/tmp/b/new"),
            (192, "user.x"),
            (224, "/tmp/b/l"),
            (256, "f"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        assert!(call(56, [cwd, 96, 66, 0o666, 0, 0]) >= 3);
        assert_eq!(call(40, [32, 64, 0, 4096, 0, 0]), 0);
        assert_eq!(call(36, [256, cwd, 224, 0, 0, 0]), 0);
        let dir = call(56, [cwd, 64, 0, 0, 0, 0]) as usize;
        assert_eq!(call(40, [0, 64, 0, 4096 | 32 | 1 | 256, 0, 0]), 0);
        for (nr, args) in [
            (56, [dir, 256, 2, 0, 0, 0]),
            (45, [128, 0, 0, 0, 0, 0]),
            (34, [cwd, 160, 0o755, 0, 0, 0]),
            (56, [cwd, 160, 66, 0o600, 0, 0]),
            (53, [cwd, 128, 0o777, 0, 0, 0]),
            (54, [cwd, 128, 1, 1, 0, 0]),
            (5, [128, 192, 256, 1, 0, 0]),
            (38, [cwd, 128, cwd, 160, 0, 0]),
            (35, [cwd, 128, 0, 0, 0, 0]),
        ] {
            assert_eq!(call(nr, args), -30, "nr={nr}");
        }
        assert_eq!(call(56, [cwd, 224, 0, 0, 0, 0]), -40);
        assert_eq!(call(44, [dir, 512, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(592) & 8193, 8193);
        assert!(call(56, [cwd, 96, 2, 0, 0, 0]) >= 3);
        assert!(stage4_text(call, b"/proc/self/mounts\0").contains("/tmp/b ext4 ro,nosymfollow"));
        assert_eq!(call(40, [0, 64, 0, 4096 | 32, 0, 0]), 0);
        assert!(call(56, [dir, 256, 2, 0, 0, 0]) >= 3);
    });
}

#[test]
fn stage40_private() {
    use vfs::User;
    stage4_case("private", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, "/tmp/a/sub"),
            (128, "/tmp/b/sub"),
            (160, "tmpfs"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64, 96] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        let private = 1 << 18;
        assert_eq!(call(40, [0, 32, 0, private, 0, 0]), -22);
        assert_eq!(call(40, [32, 64, 0, 4096, 0, 0]), 0);
        assert_eq!(call(40, [0, 64, 0, private, 0, 0]), 0);
        let shared = 1 << 20;
        let slave = 1 << 19;
        let unbindable = 1 << 17;
        for flag in [
            private | 4096,
            private | 1,
            private | shared,
            private | slave,
            private | unbindable,
        ] {
            assert_eq!(call(40, [0, 64, 0, flag, 0, 0]), -22);
        }
        assert_eq!(call(40, [0, 128, 160, 0, 0, 0]), 0);
        assert_eq!(call(43, [96, 512, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(512), 0xef53);
        assert_eq!(call(43, [128, 512, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(512), 0x01021994);
    });
}

#[test]
fn stage40_move() {
    use vfs::User;
    stage4_case("move", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/p"),
            (64, "/tmp/p/src"),
            (96, "/tmp/p/dst"),
            (128, "/tmp/p/src/sub"),
            (160, "tmpfs"),
            (192, "/tmp/p/src/f"),
            (224, "/tmp/p/dst/f"),
            (256, "/tmp/p/dst/sub"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64, 96] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        assert_eq!(call(40, [32, 32, 0, 4096, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 0, 1 << 18, 0, 0]), 0);
        assert_eq!(call(40, [0, 64, 160, 0, 0, 0]), 0);
        assert_eq!(call(34, [cwd, 128, 0o777, 0, 0, 0]), 0);
        let fd = call(56, [cwd, 192, 66, 0o666, 0, 0]);
        assert!(fd >= 3);
        assert_eq!(call(291, [cwd, 192, 0, 4096, 512, 0]), 0);
        let id = user_word(656);
        assert_eq!(call(40, [64, 128, 0, 8192, 0, 0]), -22);
        assert_eq!(call(79, [cwd, 192, 512, 0, 0, 0]), 0);
        assert_eq!(call(40, [64, 96, 0, 8192, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 192, 512, 0, 0, 0]), -2);
        assert_eq!(call(79, [cwd, 256, 512, 0, 0, 0]), 0);
        assert_eq!(call(64, [fd as usize, 160, 5, 0, 0, 0]), 5);
        assert_eq!(stage4_text(call, b"/tmp/p/dst/f\0"), "tmpfs");
        let info = stage4_text(call, b"/proc/self/mountinfo\0");
        assert!(info.lines().any(|line|line.starts_with(&format!("{id} "))&&line.contains(" /tmp/p/dst rw ")), "{info}");
        assert_eq!(call(39, [96, 0, 0, 0, 0, 0]), -16);
        assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [96, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn stage41_refs() {
    use vfs::User;
    stage4_case("refs", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, "/tmp/a/sub"),
            (128, "/tmp/b/f"),
            (160, "tmpfs"),
            (192, ".."),
            (224, "/tmp"),
            (256, "/tmp/b/.."),
            (288, "/"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        assert_eq!(call(40, [0, 32, 160, 0, 0, 0]), 0);
        assert_eq!(call(34, [cwd, 96, 0o777, 0, 0, 0]), 0);
        assert_eq!(call(40, [96, 64, 0, 4096, 0, 0]), 0);
        let dir = call(56, [cwd, 64, 0, 0, 0, 0]) as usize;
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), -16);
        assert_eq!(call(50, [dir, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(57, [dir, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), -16);
        assert_eq!(call(17, [512, 128, 0, 0, 0, 0]), 7);
        USER.with_borrow(|b| assert_eq!(&b[512..519], b"/tmp/b\0"));
        HostUser::store(320, &[0; 24]).unwrap();
        HostUser::store(336, &1u64.to_le_bytes()).unwrap();
        assert_eq!(call(437, [cwd, 192, 320, 24, 0, 0]), -18);
        assert_eq!(call(49, [192, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(17, [512, 128, 0, 0, 0, 0]), 5);
        USER.with_borrow(|b| assert_eq!(&b[512..517], b"/tmp\0"));
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(40, [64, 64, 0, 4096, 0, 0]), 0);
        assert_eq!(call(51, [64, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 288, 512, 0, 0, 0]), 0);
        let root = user_word(520);
        HostUser::store(352, b"/..\0").unwrap();
        assert_eq!(call(79, [cwd, 352, 512, 0, 0, 0]), 0);
        assert_eq!(user_word(520), root);
        assert_eq!(call(39, [288, 0, 0, 0, 0, 0]), -16);
    });
}

fn stage4_overlay(call: &mut dyn FnMut(usize, [usize; 6]) -> isize) {
    use vfs::User;
    let cwd = (-100isize) as usize;
    for (addr, text) in [
        (32, "/tmp/l"),
        (64, "/tmp/u"),
        (96, "/tmp/w"),
        (128, "/tmp/o"),
        (160, "/tmp/l/f"),
        (192, "/tmp/o/f"),
        (224, "/tmp/o/g"),
        (256, "overlay"),
        (288, "lowerdir=/tmp/l,upperdir=/tmp/u,workdir=/tmp/w"),
        (352, "abcdef"),
        (368, ""),
        (384, "/tmp/o/h"),
        (400, "/tmp/o/s"),
        (416, "f"),
    ] {
        HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
    }
    for addr in [32, 64, 96, 128] {
        assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
    }
    let fd = call(56, [cwd, 160, 66, 0o666, 0, 0]);
    assert!(fd >= 3);
    assert_eq!(call(64, [fd as usize, 352, 6, 0, 0, 0]), 6);
    assert_eq!(call(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(40, [0, 128, 256, 0, 288, 0]), 0);
}

#[test]
fn stage42_links() {
    stage4_case("links", |call| {
        stage4_overlay(call);
        let cwd = (-100isize) as usize;
        assert_eq!(call(36, [416, cwd, 400, 0, 0, 0]), 0);
        assert_eq!(call(37, [cwd, 128, cwd, 224, 0, 0]), -1);
        assert_eq!(call(37, [cwd, 160, cwd, 224, 0, 0]), -18);
        assert_eq!(call(37, [cwd, 400, cwd, 224, 1024, 0]), 0);
        let fd = call(56, [cwd, 224, 2, 0, 0, 0]) as usize;
        assert_eq!(call(64, [fd, 353, 3, 0, 0, 0]), 3);
        assert_eq!(stage4_text(call, b"/tmp/o/f\0"), "bcddef");
        assert_eq!(stage4_text(call, b"/tmp/l/f\0"), "abcdef");
        assert_eq!(call(79, [cwd, 192, 512, 0, 0, 0]), 0);
        assert_eq!(call(80, [fd, 768, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(520), user_word(776));
        assert_eq!(user_word(528) >> 32, 2);
        assert_eq!(call(35, [cwd, 192, 0, 0, 0, 0]), 0);
        assert_eq!(call(79, [cwd, 192, 512, 0, 0, 0]), -2);
        assert_eq!(call(79, [cwd, 224, 512, 0, 0, 0]), 0);
        assert_eq!(user_word(528) >> 32, 1);
        assert_eq!(call(37, [fd, 368, cwd, 192, 4096, 0]), 0);
        assert_eq!(call(35, [cwd, 224, 0, 0, 0, 0]), 0);
        assert_eq!(call(35, [cwd, 192, 0, 0, 0, 0]), 0);
        assert_eq!(call(80, [fd, 512, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(528) >> 32, 0);
        assert_eq!(call(67, [fd, 512, 6, 0, 0, 0]), 6);
        assert_eq!(call(57, [fd, 0, 0, 0, 0, 0]), 0);
        let tmp = call(56, [cwd, 128, 0o20200002, 0o600, 0, 0]);
        assert!(tmp >= 3, "{tmp}");
        assert_eq!(call(37, [tmp as usize, 368, cwd, 384, 4096, 0]), 0);
        assert_eq!(call(79, [cwd, 384, 512, 0, 0, 0]), 0);
        assert_eq!(user_word(528) >> 32, 1);
    });
}

#[test]
fn stage43_copy() {
    use vfs::User;
    stage4_case("copy", |call| {
        stage4_overlay(call);
        let cwd = (-100isize) as usize;
        let src = call(56, [cwd, 192, 0, 0, 0, 0]) as usize;
        let dst = call(56, [cwd, 224, 66, 0o666, 0, 0]) as usize;
        HostUser::store(512, &2u64.to_le_bytes()).unwrap();
        HostUser::store(520, &0u64.to_le_bytes()).unwrap();
        assert_eq!(call(285, [src, 512, dst, 520, 99, 0]), 4);
        assert_eq!((user_word(512), user_word(520)), (6, 4));
        assert_eq!(call(285, [src, 512, dst, 520, 1, 0]), 0);
        assert_eq!(call(62, [src, 0, 1, 0, 0, 0]), 0);
        assert_eq!(call(62, [dst, 0, 1, 0, 0, 0]), 0);
        assert_eq!(stage4_text(call, b"/tmp/o/g\0"), "cdef");
        assert_eq!(call(285, [dst, 0, dst, 0, 2, 0]), -22);
        assert_eq!(call(285, [src, 0, dst, 0, 2, 0]), 2);
        assert_eq!(stage4_text(call, b"/tmp/o/g\0"), "abef");
        let lower = call(56, [cwd, 160, 0, 0, 0, 0]) as usize;
        assert_eq!(call(285, [lower, 0, dst, 0, 2, 0]), -18);
        assert_eq!(call(62, [dst, 0, 1, 0, 0, 0]), 2);
        let writable = call(56, [cwd, 192, 2, 0, 0, 0]) as usize;
        assert_eq!(call(285, [dst, 0, writable, 0, 4, 0]), 2);
        assert_eq!(stage4_text(call, b"/tmp/o/f\0"), "efcdef");
        assert_eq!(stage4_text(call, b"/tmp/l/f\0"), "abcdef");
    });
}

#[test]
fn stage43_stream() {
    use vfs::User;
    stage4_case("stream", |call| {
        stage4_overlay(call);
        let cwd = (-100isize) as usize;
        let src = call(56, [cwd, 192, 0, 0, 0, 0]) as usize;
        let dst = call(56, [cwd, 224, 66, 0o666, 0, 0]) as usize;
        let plain = call(56, [cwd, 160, 2, 0, 0, 0]) as usize;
        assert_eq!(call(59, [512, 2048, 0, 0, 0, 0]), 0);
        let (r, w) = (
            user_word(512) as u32 as usize,
            (user_word(512) >> 32) as usize,
        );
        assert_eq!(call(76, [r, 0, dst, 0, 10, 2]), -11);
        HostUser::store(544, &1u64.to_le_bytes()).unwrap();
        assert_eq!(call(71, [w, src, 544, 3, 0, 0]), 3);
        assert_eq!(user_word(544), 4);
        assert_eq!(call(76, [r, 0, dst, 0, 10, 2]), 3);
        assert_eq!(call(76, [src, 0, w, 0, 32, 2]), 6);
        assert_eq!(call(76, [src, 0, w, 0, 1, 2]), 0);
        assert_eq!(call(76, [r, 0, dst, 0, 6, 2]), 6);
        assert_eq!(call(71, [dst, plain, 0, 2, 0, 0]), 2);
        assert_eq!(stage4_text(call, b"/tmp/o/g\0"), "bcdabcdefab");
        assert_eq!(call(71, [plain, dst, 0, 2, 0, 0]), 0);
        assert_eq!(call(71, [plain, src, 544, 2, 0, 0]), 2);
        assert_eq!(stage4_text(call, b"/tmp/l/f\0"), "abefef");
    });
}

#[test]
fn stage44_backing() {
    use vfs::User;
    let mut image = sample();
    let dir = 8192 + 3 * 256;
    image.0.copy_within(8192 + 256..8192 + 512, dir);
    put32(&mut image.0, dir + 0x3c, 6);
    directory(&mut image.0, 3, &[(4, 2, b"lower")]);
    directory(
        &mut image.0,
        6,
        &[(4, 2, b"."), (2, 2, b".."), (3, 1, b"file")],
    );
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.start_case(&mut fs, ext4::ROOT, Some("vm")).unwrap();
    files.select_process(2).unwrap();
    let cwd = (-100isize) as usize;
    for (addr, text) in [
        (32, "/tmp/u"),
        (64, "/tmp/w"),
        (96, "/tmp/o"),
        (128, "overlay"),
        (160, "lowerdir=/lower,upperdir=/tmp/u,workdir=/tmp/w"),
        (256, "/tmp/o/file"),
    ] {
        HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
    }
    for addr in [32, 64, 96] {
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 34, [cwd, addr, 0o777, 0, 0, 0]),
            0
        );
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 40, [0, 96, 128, 0, 160, 0]),
        0
    );
    let fd = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 256, 0, 0, 0, 0]) as usize;
    assert!(matches!(
        files.map_source(&mut fs, fd, true, true),
        Err(-13)
    ));
    let private = files.map_source(&mut fs, fd, false, true).unwrap();
    let ro = files.map_source(&mut fs, fd, true, false).unwrap();
    assert!(private.may_write && !ro.may_write);
    assert_eq!(private.identity(), vfs::FileIdentity::Disk(3));
    let mut page = [255; 4096];
    private
        .read_page(4096, &mut page, |file, pos, out| {
            file.read_page(fs.storage(), pos, out)
        })
        .unwrap();
    assert_eq!(page[903], (4999 % 251) as u8);
    assert!(page[904..].iter().all(|b| *b == 0));
    assert_eq!(
        ro.read_page(8192, &mut page, |_, _, _| unreachable!()),
        Err(-6)
    );
    let wr = files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 256, 2, 0, 0, 0]) as usize;
    let shared = files.map_source(&mut fs, wr, true, true).unwrap();
    assert!(shared.is_ram() && shared.may_write);
    assert_eq!(shared.inode(), private.inode());
    let pin = shared.pin_page(0, |_, _, _| unreachable!()).unwrap();
    // SAFETY: FILES owns the page and the pin lasts through the direct store.
    unsafe {
        (pin.address() as *mut u8).write(77);
    }
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 67, [wr, 512, 1, 0, 0, 0]),
        1
    );
    USER.with_borrow(|buf| assert_eq!(buf[512], 77));
    ro.read_page(0, &mut page, |file, pos, out| {
        file.read_page(fs.storage(), pos, out)
    })
    .unwrap();
    assert_eq!(page[0], 0);
    shared.release_page(pin);
    for source in [private, ro, shared] {
        files.release_mapping(&source);
    }
}

#[test]
fn madvise_remove_retires_only_punched_pins_after_close() {
    use vfs::{FileInvalidation, User};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, $args)
        };
    }
    HostUser::store(32, b"/tmp/adv\0").unwrap();
    let fd = call!(56, [cwd, 32, 0o102, 0o600, 0, 0]) as usize;
    HostUser::store(64, b"x").unwrap();
    for offset in [0, 4096, 8192] {
        assert_eq!(call!(68, [fd, 64, 1, offset, 0, 0]), 1);
    }
    let ro = call!(56, [cwd, 32, 0, 0, 0, 0]) as usize;
    let read_only = files.map_source(&mut fs, ro, true, false).unwrap();
    let shared = files.map_source(&mut fs, fd, true, true).unwrap();
    let private = files.map_source(&mut fs, fd, false, true).unwrap();
    let first = shared.pin_page(0, |_, _, _| unreachable!()).unwrap();
    let middle = shared.pin_page(4096, |_, _, _| unreachable!()).unwrap();
    let alias = read_only.pin_page(4096, |_, _, _| unreachable!()).unwrap();
    for offset in [1, 8192, 12288, usize::MAX] {
        assert!(private.pin_cached_block(offset).is_none());
    }
    let neighbor = private.pin_cached_block(4096).unwrap();
    assert_eq!(neighbor.address(), middle.address());
    private.release_page(neighbor);
    let last = shared.pin_page(8192, |_, _, _| unreachable!()).unwrap();
    assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);
    for bad in [&private, &read_only] {
        assert_eq!(files.remove_mapped::<HostUser>(bad, 4096, 4096), Err(-13));
    }
    let removed = FileInvalidation::Removed;
    assert!(!removed.matches(&shared, 4096, Some(middle)));
    files
        .remove_mapped::<HostUser>(&shared, 4096, 4096)
        .unwrap();
    assert!(removed.matches(&shared, 4096, Some(middle)));
    assert!(removed.matches(&read_only, 4096, Some(alias)));
    // A hole must stay a hole even if an older page is still pinned.
    assert!(read_only.pin_cached_block(4096).is_none());
    assert!(!removed.matches(&private, 4096, None)); // private COW frame
    assert!(!removed.matches(&shared, 0, Some(first)));
    assert!(!removed.matches(&shared, 8192, Some(last)));
    assert_eq!(shared.size(), 8193);
    assert_eq!(call!(62, [ro, 0, 4, 0, 0, 0]), 4096); // SEEK_HOLE
    for (offset, expected) in [(0, b'x'), (4096, 0), (8192, b'x')] {
        assert_eq!(call!(67, [ro, 96, 1, offset, 0, 0]), 1);
        USER.with_borrow(|buf| assert_eq!(buf[96], expected));
    }
    for page in [first, middle, last] {
        shared.release_page(page);
    }
    read_only.release_page(alias);
    for source in [shared, read_only, private] {
        files.release_mapping(&source);
    }
    assert_eq!(call!(57, [ro, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn stage44_lifetime() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.start_case(&mut fs, ext4::ROOT, Some("life")).unwrap();
    files.proc_task(0, (2, 1), (2, 2), (b'R', 1), 0, 0);
    files.select_process(2).unwrap();
    stage4_overlay(&mut |nr, args| files.syscall::<HostUser, _>(&mut fs, nr, args));
    let cwd = (-100isize) as usize;
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }
    HostUser::store(480, b"/tmp/b\0").unwrap();
    HostUser::store(496, b"/tmp/b/f\0").unwrap();
    assert_eq!(call!(34, [cwd, 480, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [128, 480, 0, 4096, 0, 0]), 0);
    let fd = call!(56, [cwd, 496, 2, 0, 0, 0]) as usize;
    let a = files.map_source(&mut fs, fd, true, true).unwrap();
    let b = files.map_source(&mut fs, fd, true, true).unwrap();
    let page = a.pin_page(0, |_, _, _| unreachable!()).unwrap();
    assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(40, [0, 480, 0, 4096 | 32 | 1, 0, 0]), -16);
    assert_eq!(call!(39, [480, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call!(38, [cwd, 192, cwd, 224, 0, 0]), 0);
    HostUser::store(432, b"/proc/self/maps\0").unwrap();
    for deleted in [false, true] {
        if deleted {
            assert_eq!(call!(35, [cwd, 224, 0, 0, 0, 0]), 0);
        }
        let maps_fd = call!(56, [cwd, 432, 0, 0, 0, 0]) as usize;
        let mut rows = vfs::ProcMaps::default();
        let obj = rows.mapped_file(&a).unwrap();
        rows.push(0x1000, 0x2000, 3, true, 0, obj).unwrap();
        files.set_proc_maps(2, Ok(rows));
        let n = call!(63, [maps_fd, 512, 512, 0, 0, 0]);
        assert!(n > 0, "{n}");
        let text =
            USER.with_borrow(|buf| String::from_utf8(buf[512..512 + n as usize].to_vec()).unwrap());
        assert!(text.contains(&format!(" {} /tmp/b/g", a.inode())), "{text}");
        assert_eq!(text.contains(" (deleted)"), deleted);
        assert_eq!(call!(57, [maps_fd, 0, 0, 0, 0, 0]), 0);
    }
    // SAFETY: the first mapping still owns a live pinned page.
    unsafe {
        (page.address() as *mut u8).write(42);
    }
    a.release_page(page);
    files.release_mapping(&a);
    let mut bytes = [0; 4096];
    b.read_page(0, &mut bytes, |_, _, _| unreachable!())
        .unwrap();
    assert_eq!(&bytes[..6], b"*bcdef");
    let before = files.overlay_cached_nodes();
    files.release_mapping(&b);
    assert_eq!(files.overlay_cached_nodes() + 1, before);
    assert_eq!(call!(39, [480, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [128, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn wait_does_not_follow_reused_process_slot() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(2).unwrap();
    assert_eq!(f.syscall::<HostUser, _>(&mut fs, 59, [0; 6]), 0);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 24, [3, 1023, 0, 0, 0, 0]),
        1023
    );
    HostUser::store(128, &[255, 3, 0, 0, 1, 0, 0, 0]).unwrap();
    f.fork_process(2, 3).unwrap();
    f.select_process(3).unwrap();
    let mut old = f.local_poll_wait::<HostUser>(128);
    f.exit_process(3);
    f.fork_process(2, 4).unwrap();
    assert!(old.changed(&f));
    f.select_process(4).unwrap();
    let mut live = f.local_poll_wait::<HostUser>(128);
    f.exit_process(2);
    assert!(!live.changed(&f));
    f.select_process(4).unwrap();
    // Another task still shares this table and must retry on fd invalidation.
    f.clone_files(4, 4, 5, true, true, true).unwrap();
    let before = f.pipe_generation();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [1023, 0, 0, 0, 0, 0]),
        0
    );
    assert_ne!(f.pipe_generation(), before);
    assert!(live.changed(&f));
}

#[test]
fn stage45_fsopen() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    HostUser::store(16, b"tmpfs\0").unwrap();
    HostUser::store(32, b"unknown\0").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(430, [32, 0, 0, 0, 0, 0]), -19);
    assert_eq!(call(430, [16, 2, 0, 0, 0, 0]), -22);
    assert_eq!(call(430, [16, 1, 0, 0, 0, 0]), 3);
    assert_eq!(call(430, [16, 0, 0, 0, 0, 0]), 4);
    assert_eq!(call(25, [3, 1, 0, 0, 0, 0]), 1);
    assert_eq!(call(23, [3, 0, 0, 0, 0, 0]), 5);
    assert_eq!(call(436, [3, 4, 0, 0, 0, 0]), 0);
    assert_eq!(call(25, [5, 1, 0, 0, 0, 0]), 0);
    assert_eq!(call(63, [5, 128, 10, 0, 0, 0]), -61);
}

#[test]
fn stage46_fsconfig() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    HostUser::store(16, b"tmpfs\0").unwrap();
    HostUser::store(32, b"size\0").unwrap();
    HostUser::store(48, b"1844674407370955161G\0").unwrap();
    HostUser::store(80, b"4K\0").unwrap();
    let mut call = |id, args| f.syscall::<HostUser, _>(&mut fs, id, args);
    assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), -9);
    assert_eq!(call(431, [1, 6, 0, 0, 0, 0]), -22);
    for _ in 0..10 {
        assert_eq!(call(430, [16, 0, 0, 0, 0, 0]), 3);
        assert_eq!(call(431, [3, 1, 32, 48, 0, 0]), -22);
        assert_eq!(call(431, [3, 1, 32, 80, 0, 0]), 0);
        assert_eq!(call(431, [3, 6, 32, 0, 0, 0]), -22);
        assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), 0);
        assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), -16);
        assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
    }
}

#[test]
fn stage47_fsmount() {
    use vfs::User;
    stage4_case("detached", |call| {
        HostUser::store(16, b"tmpfs\0").unwrap();
        let table = stage4_text(call, b"/proc/self/mountinfo\0");
        for _ in 0..10 {
            assert_eq!(call(430, [16, 0, 0, 0, 0, 0]), 3);
            assert_eq!(call(432, [3, 0, 0, 0, 0, 0]), -22);
            assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), 0);
            assert_eq!(call(432, [3, 0, 0x30, 0, 0, 0]), -22);
            assert_eq!(call(432, [3, 1, 1, 0, 0, 0]), 4);
            assert_eq!(call(432, [3, 0, 0, 0, 0, 0]), -22);
            assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
            assert_eq!(call(25, [4, 1, 0, 0, 0, 0]), 1);
            assert_eq!(call(44, [4, 256, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(256), 0x01021994);
            assert_eq!(user_word(336) & 1, 1);
            assert_eq!(stage4_text(call, b"/proc/self/mountinfo\0"), table);
            assert_eq!(call(57, [4, 0, 0, 0, 0, 0]), 0);
        }
    });
}

#[test]
fn stage48_move_mount_chain() {
    use vfs::User;
    stage4_case("move-api", |call| {
        let cwd = (-100isize) as usize;
        HostUser::store(16, b"tmpfs\0").unwrap();
        HostUser::store(32, b"/tmp/first\0").unwrap();
        HostUser::store(64, b"/tmp/second\0").unwrap();
        HostUser::store(96, b"\0").unwrap();
        HostUser::store(112, b"file\0").unwrap();
        HostUser::store(128, b"/tmp/first/file\0").unwrap();
        HostUser::store(160, b"hello\0").unwrap();
        for ptr in [32, 64] {
            assert_eq!(call(34, [cwd, ptr, 0o755, 0, 0, 0]), 0);
        }
        assert_eq!(call(430, [16, 0, 0, 0, 0, 0]), 3);
        for (key, value) in [
            ("uid", "123"),
            ("gid", "456"),
            ("mode", "0751"),
            ("size", "4K"),
            ("source", "memory"),
        ] {
            HostUser::store(192, format!("{key}\0").as_bytes()).unwrap();
            HostUser::store(224, format!("{value}\0").as_bytes()).unwrap();
            assert_eq!(call(431, [3, 1, 192, 224, 0, 0]), 0);
        }
        assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), 0);
        assert_eq!(call(432, [3, 0, 0, 0, 0, 0]), 4);
        assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(429, [4, 96, cwd, 32, 0, 0]), -2);
        assert_eq!(call(429, [4, 96, cwd, 32, 4, 0]), 0);
        assert_eq!(call(79, [cwd, 32, 256, 0, 0, 0]), 0);
        assert_eq!(user_word(272) as u32, 0o40751);
        assert_eq!(user_word(280), 123 | (456 << 32));
        assert_eq!(call(56, [4, 112, 66, 0o644, 0, 0]), 3);
        assert_eq!(call(64, [3, 160, 5, 0, 0, 0]), 5);
        assert_eq!(call(68, [3, 160, 1, 4096, 0, 0]), -28);
        assert_eq!(stage4_text(call, b"/tmp/first/file\0"), "hello");
        assert_eq!(call(57, [4, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(56, [cwd, 64, 0o10000000, 0, 0, 0]), 4);
        assert_eq!(call(429, [cwd, 32, 4, 96, 0x40, 0]), 0);
        assert_eq!(call(56, [cwd, 128, 0, 0, 0, 0]), -2);
        assert_eq!(stage4_text(call, b"/tmp/second/file\0"), "hello");
        assert!(stage4_text(call, b"/proc/self/mounts\0").contains("memory /tmp/second tmpfs"));
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), -16);
        assert_eq!(call(436, [3, 4, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn stage49_open_tree() {
    use vfs::User;
    stage4_case("tree", |call| {
        let cwd = (-100isize) as usize;
        for (addr, name) in [
            (16, "tmpfs"),
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, ""),
            (112, "f"),
            (128, "/tmp/b/f"),
        ] {
            HostUser::store(addr, format!("{name}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64] {
            assert_eq!(call(34, [cwd, addr, 0o755, 0, 0, 0]), 0);
        }
        assert_eq!(call(40, [0, 32, 16, 0, 0, 0]), 0);
        assert_eq!(call(428, [cwd, 32, 2, 0, 0, 0]), -22);
        assert_eq!(call(428, [cwd, 32, 0, 0, 0, 0]), 3);
        assert_eq!(call(428, [3, 96, 0x1001 | 0o2000000, 0, 0, 0]), 4);
        assert_eq!(call(25, [4, 1, 0, 0, 0, 0]), 1);
        assert_eq!(call(291, [3, 96, 4096, 4096, 512, 0]), 0);
        assert_eq!(call(291, [4, 96, 4096, 4096, 768, 0]), 0);
        assert_eq!(user_word(544), user_word(800));
        assert_ne!(user_word(656), user_word(912));
        assert_eq!(call(56, [3, 112, 66, 0o644, 0, 0]), 5);
        assert_eq!(call(64, [5, 16, 5, 0, 0, 0]), 5);
        assert_eq!(call(429, [4, 96, cwd, 64, 4, 0]), 0);
        assert_eq!(call(436, [3, 5, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
        assert_eq!(stage4_text(call, b"/tmp/b/f\0"), "tmpfs");
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
    });
}

fn store_mount_attr(set: u64, clear: u64, propagation: u64) {
    use vfs::User;
    for (i, word) in [set, clear, propagation, 0].into_iter().enumerate() {
        HostUser::store(256 + 8 * i, &word.to_le_bytes()).unwrap();
    }
}

#[test]
fn stage50_mount_setattr_chain() {
    use vfs::User;
    stage4_case("attr", |call| {
        let cwd = (-100isize) as usize;
        for (addr, name) in [
            (16, "tmpfs"),
            (32, "/tmp/a"),
            (64, "/tmp/b"),
            (96, ""),
            (112, "/tmp/a/f"),
            (128, "/tmp/b/f"),
        ] {
            HostUser::store(addr, format!("{name}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64] {
            assert_eq!(call(34, [cwd, addr, 0o755, 0, 0, 0]), 0);
        }
        assert_eq!(call(40, [0, 32, 16, 0, 0, 0]), 0);
        assert_eq!(call(428, [cwd, 32, 1, 0, 0, 0]), 3);
        store_mount_attr(1, 0, 1 << 18);
        assert_eq!(call(442, [3, 96, 4096, 256, 31, 0]), -22);
        HostUser::store(288, &[1]).unwrap();
        assert_eq!(call(442, [3, 96, 4096, 256, 33, 0]), -7);
        HostUser::store(288, &[0]).unwrap();
        assert_eq!(call(442, [3, 96, 4096, 256, 33, 0]), 0);
        store_mount_attr(0x30, 0x71, 0);
        assert_eq!(call(442, [3, 96, 4096, 256, 32, 0]), -22);
        assert_eq!(call(429, [3, 96, cwd, 64, 4, 0]), 0);
        assert_eq!(call(57, [3, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(56, [cwd, 128, 66, 0o644, 0, 0]), -30);
        assert_eq!(call(56, [cwd, 112, 66, 0o644, 0, 0]), 3);
        assert_eq!(call(64, [3, 16, 5, 0, 0, 0]), 5);
        assert_eq!(stage4_text(call, b"/tmp/b/f\0"), "tmpfs");
        store_mount_attr(1, 0, 0);
        assert_eq!(call(442, [cwd, 32, 0, 256, 32, 0]), -16);
        store_mount_attr(0, 1, 0);
        assert_eq!(call(442, [cwd, 64, 0, 256, 32, 0]), 0);
        assert_eq!(call(56, [cwd, 128, 1, 0, 0, 0]), 4);
        assert_eq!(call(436, [3, 4, 0, 0, 0, 0]), 0);
        for addr in [64, 32] {
            assert_eq!(call(39, [addr, 0, 0, 0, 0, 0]), 0);
        }
    });
}

#[test]
fn stage51_nodev_readonly() {
    use vfs::User;
    stage4_case("nodev", |call| {
        let cwd = (-100isize) as usize;
        for (addr, name) in [
            (16, "tmpfs"),
            (32, "/tmp/m"),
            (64, "/tmp/m/zero"),
            (96, "/tmp/m/f"),
            (128, "/tmp/m/g"),
            (160, "/tmp/m/link"),
        ] {
            HostUser::store(addr, format!("{name}\0").as_bytes()).unwrap();
        }
        assert_eq!(call(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 16, 0, 0, 0]), 0);
        assert_eq!(call(33, [cwd, 64, 0o020666, 0x105, 0, 0]), 0);
        assert_eq!(call(36, [96, cwd, 160, 0, 0, 0]), 0);
        store_mount_attr(4 | 0x200000, 0, 0);
        assert_eq!(call(442, [cwd, 32, 0, 256, 32, 0]), 0);
        assert_eq!(call(56, [cwd, 64, 0, 0, 0, 0]), -13);
        assert_eq!(call(56, [cwd, 64, 0o10000000, 0, 0, 0]), 3);
        assert_eq!(call(56, [cwd, 96, 66, 0o644, 0, 0]), 4);
        assert_eq!(call(64, [4, 16, 5, 0, 0, 0]), 5);
        assert_eq!(call(436, [3, 4, 0, 0, 0, 0]), 0);
        assert_eq!(call(56, [cwd, 160, 0, 0, 0, 0]), -40);
        store_mount_attr(1, 0x200000, 0);
        assert_eq!(call(442, [cwd, 32, 0, 256, 32, 0]), 0);
        assert_eq!(call(45, [96, 0, 0, 0, 0, 0]), -30);
        assert_eq!(call(35, [cwd, 96, 0, 0, 0, 0]), -30);
        assert_eq!(call(38, [cwd, 96, cwd, 128, 0, 0]), -30);
        assert_eq!(call(53, [cwd, 96, 0o600, 0, 0, 0]), -30);
        assert_eq!(stage4_text(call, b"/tmp/m/link\0"), "tmpfs");
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn stage51_noexec() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = (-100isize) as usize;
    for (addr, name) in [(16, "tmpfs"), (32, "/tmp/m"), (64, "/tmp/m/run")] {
        HostUser::store(addr, format!("{name}\0").as_bytes()).unwrap();
    }
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }
    assert_eq!(call!(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [0, 32, 16, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 64, 66, 0o755, 0, 0]), 3);
    assert_eq!(call!(64, [3, 16, 5, 0, 0, 0]), 5);
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert!(f.exec_identity(&mut fs, "/tmp/m/run").is_ok());
    assert_eq!(call!(56, [cwd, 64, 2, 0, 0, 0]), 3);
    store_mount_attr(8 | 2, 0, 0);
    assert_eq!(call!(442, [cwd, 32, 0, 256, 32, 0]), 0);
    assert_eq!(call!(48, [cwd, 64, 1, 0, 0, 0]), -13);
    assert!(matches!(f.exec_identity(&mut fs, "/tmp/m/run"), Err(-13)));
    assert_eq!(f.read_exec(&mut fs, "/tmp/m/run", &mut [0; 16]), Err(-13));
    assert!(matches!(f.map_source_prot(&mut fs, 3, false, 5), Err(-1)));
    let private = f.map_source_prot(&mut fs, 3, false, 3).unwrap();
    assert!(private.may_write && !private.may_exec);
    store_mount_attr(0, 8, 0);
    assert_eq!(call!(442, [cwd, 32, 0, 256, 32, 0]), 0);
    let executable = f.map_source_prot(&mut fs, 3, false, 5).unwrap();
    assert!(executable.may_exec && !private.may_exec);
    f.release_mapping(&private);
    f.release_mapping(&executable);
    assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn stage51_atime() {
    use vfs::User;
    stage4_case("atime-api", |call| {
        let cwd = (-100isize) as usize;
        HostUser::store(16, b"tmpfs\0").unwrap();
        HostUser::store(32, b"/tmp/m\0").unwrap();
        HostUser::store(64, b"/tmp/m/f\0").unwrap();
        REALTIME.set(Some((10, 0)));
        assert_eq!(call(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 16, 0, 0, 0]), 0);
        assert_eq!(call(56, [cwd, 64, 66, 0o644, 0, 0]), 3);
        assert_eq!(call(64, [3, 16, 5, 0, 0, 0]), 5);
        assert_eq!(call(56, [cwd, 32, 0, 0, 0, 0]), 4);
        assert_eq!(call(56, [cwd, 64, 0o1000000, 0, 0, 0]), 5);
        for (now, set, fd, expected) in [
            (20, 0x10, 3, 10),
            (30, 0, 3, 30),
            (40, 0, 3, 30),
            (50, 0x20, 3, 50),
            (60, 0x20, 5, 50),
            (86500, 0, 3, 86500),
        ] {
            REALTIME.set(Some((now, 0)));
            store_mount_attr(set, 0x70, 0);
            assert_eq!(call(442, [cwd, 32, 0, 256, 32, 0]), 0);
            assert_eq!(call(67, [fd, 128, 1, 0, 0, 0]), 1);
            assert_eq!(call(80, [3, 512, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(584), expected);
            assert_eq!(user_word(616), 10);
        }
        for (set, expected) in [(0xa0, 10), (0x20, 86500)] {
            store_mount_attr(set, 0xf0, 0);
            assert_eq!(call(442, [cwd, 32, 0, 256, 32, 0]), 0);
            assert_eq!(call(62, [4, 0, 0, 0, 0, 0]), 0);
            assert!(call(61, [4, 512, 256, 0, 0, 0]) > 0);
            assert_eq!(call(80, [4, 512, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(584), expected);
        }
        REALTIME.set(None);
    });
}

#[test]
fn stage51_mount_views() {
    use vfs::User;
    stage4_case("mount-views", |call| {
        let cwd = (-100isize) as usize;
        for (addr, name) in [
            (16, "tmpfs"),
            (32, "/tmp/m"),
            (64, "/proc/self/fd/3"),
            (96, ""),
            (128, "/proc/self/fd/4"),
        ] {
            HostUser::store(addr, format!("{name}\0").as_bytes()).unwrap();
        }
        assert_eq!(call(34, [cwd, 32, 0o755, 0, 0, 0]), 0);
        assert_eq!(call(430, [16, 0, 0, 0, 0, 0]), 3);
        assert_eq!(call(44, [3, 256, 0, 0, 0, 0]), 0);
        assert_eq!(user_word(256), 0x09041934);
        let n = call(78, [cwd, 64, 256, 128, 0, 0]);
        assert!(n > 0);
        USER.with_borrow(|mem| assert_eq!(&mem[256..256 + n as usize], b"anon_inode:[fscontext]"));
        assert_eq!(call(431, [3, 6, 0, 0, 0, 0]), 0);
        assert_eq!(call(432, [3, 0, 0x20008e, 0, 0, 0]), 4);
        assert_eq!(call(291, [4, 96, 4096, 4096, 512, 0]), 0);
        let id = user_word(656);
        assert!(id >= 1028);
        assert_ne!(user_word(520) & 0x2000, 0);
        assert_eq!(call(78, [cwd, 128, 256, 128, 0, 0]), 1);
        USER.with_borrow(|mem| assert_eq!(mem[256], b'/'));
        assert!(stage4_text(call, b"/proc/self/fdinfo/4\0").contains(&format!("mnt_id:\t{id}\n")));
        assert_eq!(call(429, [4, 96, cwd, 32, 4, 0]), 0);
        assert_eq!(call(78, [cwd, 128, 256, 128, 0, 0]), 6);
        USER.with_borrow(|mem| assert_eq!(&mem[256..262], b"/tmp/m"));
        for (nr, arg) in [(43, 32), (44, 4)] {
            assert_eq!(call(nr, [arg, 256, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(336), 0x20 | 14 | 2048 | 4096 | 8192);
        }
        let info = stage4_text(call, b"/proc/2/mountinfo\0");
        assert!(info.contains(&format!("{id} 1 ")));
        assert!(info.contains("rw,nosuid,nodev,noexec,nodiratime,relatime,nosymfollow"));
        assert_eq!(call(436, [3, 4, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
    });
}

// 逐步撤销父子进程、描述符和映射持有的引用。每一步都读资源计数，
// 这样能区分过早释放和最后一个引用消失后仍未回收。
#[test]
fn stage52_mount_lifetime() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_case(&mut fs, ext4::ROOT, Some("mount-life"))
        .unwrap();
    f.select_process(2).unwrap();
    HostUser::store(16, b"tmpfs\0").unwrap();
    HostUser::store(32, b"held\0").unwrap();
    HostUser::store(48, b"/\0").unwrap();
    HostUser::store(64, b"\0").unwrap();
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }
    for id in [428, 429, 430, 431, 432, 442] {
        assert!(vfs::FileState::handles(id));
    }
    assert_eq!(call!(430, [16, 1, 0, 0, 0, 0]), 3);
    assert_eq!(call!(23, [3, 0, 0, 0, 0, 0]), 4);
    f.fork_process(2, 3).unwrap();
    // This second context belongs to the parent alone.
    assert_eq!(call!(430, [16, 0, 0, 0, 0, 0]), 5);
    assert_eq!(call!(431, [5, 6, 0, 0, 0, 0]), 0);
    f.exit_process(2);
    assert_eq!(f.mount_resources(), (1, 0, 0));
    f.select_process(3).unwrap();
    f.close_on_exec();
    assert_eq!(call!(431, [3, 6, 0, 0, 0, 0]), -9);
    assert_eq!(call!(431, [4, 6, 0, 0, 0, 0]), 0);
    assert_eq!(call!(432, [4, 1, 0, 0, 0, 0]), 3);
    assert_eq!(call!(23, [3, 0, 0, 0, 0, 0]), 5);
    assert_eq!(call!(428, [5, 64, 4097, 0, 0, 0]), 6);
    assert_eq!(call!(436, [4, 4, 0, 0, 0, 0]), 0);
    f.close_on_exec();
    assert_eq!(f.mount_resources(), (0, 2, 1));
    assert_eq!(call!(56, [5, 32, 66, 0o700, 0, 0]), 3);
    assert_eq!(call!(64, [3, 16, 5, 0, 0, 0]), 5);
    let source = f.map_source(&mut fs, 3, true, true).unwrap();
    assert_eq!(call!(50, [6, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(436, [3, 6, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 2, 1));
    assert_eq!(call!(49, [48, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 1, 1));
    f.release_mapping(&source);
    assert_eq!(f.mount_resources(), (0, 0, 0));
    assert_eq!(call!(430, [16, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call!(431, [3, 6, 0, 0, 0, 0]), 0);
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), 4);
    assert_eq!(call!(50, [4, 0, 0, 0, 0, 0]), 0);
    f.exit_process(3);
    assert_eq!(f.mount_resources(), (0, 0, 0));
    f.start_case(&mut fs, ext4::ROOT, Some("mount-life"))
        .unwrap();
    assert_eq!(call!(430, [16, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call!(431, [3, 6, 0, 0, 0, 0]), 0);
    f.start_case(&mut fs, ext4::ROOT, Some("mount-life"))
        .unwrap();
    assert_eq!(f.mount_resources(), (0, 0, 0));
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), -9);
}

#[test]
fn stage52_descriptor_failures() {
    use vfs::User;
    struct Four;
    impl User for Four {
        fn nofile_limit() -> usize {
            4
        }
        fn check(a: usize, n: usize, w: bool) -> bool {
            HostUser::check(a, n, w)
        }
        fn load(a: usize, b: &mut [u8]) -> Result<(), isize> {
            HostUser::load(a, b)
        }
        fn store(a: usize, b: &[u8]) -> Result<(), isize> {
            HostUser::store(a, b)
        }
        fn path(a: usize, b: &mut [u8]) -> Result<&str, isize> {
            HostUser::path(a, b)
        }
        fn console_write(_: &[u8]) {}
    }
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    HostUser::store(16, b"tmpfs\0").unwrap();
    HostUser::store(32, b"/tmp\0").unwrap();
    HostUser::store(48, b"\0").unwrap();
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            f.syscall::<Four, _>(&mut fs, $nr, $args)
        };
    }
    assert_eq!(call!(431, [usize::MAX, 6, 0, 0, 0, 0]), -22);
    assert_eq!(call!(430, [16, 0, 0, 0, 0, 0]), 3);
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), -22);
    assert_eq!(call!(431, [3, 6, 0, 0, 0, 0]), 0);
    assert_eq!(call!(430, [16, 0, 0, 0, 0, 0]), -24);
    assert_eq!(call!(428, [0, 32, 1, 0, 0, 0]), -24);
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), -24);
    assert_eq!(f.mount_resources(), (1, 0, 1));
    assert_eq!(call!(57, [0; 6]), 0);
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(432, [3, 0, 0, 0, 0, 0]), -22);
    assert_eq!(call!(61, [0, 256, 128, 0, 0, 0]), -9);
    assert_eq!(call!(62, [0; 6]), -9);
    assert_eq!(call!(82, [0; 6]), -9);
    assert_eq!(call!(442, [0, 48, 4096, usize::MAX, 32, 0]), -14);
    assert_eq!(call!(24, [1, 3, 0, 0, 0, 0]), 3);
    assert_eq!(call!(431, [3, 6, 0, 0, 0, 0]), -22);
    assert_eq!(f.mount_resources(), (0, 1, 1));
    assert_eq!(call!(24, [1, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 0, 0));
}

#[test]
fn netns_keeps_device_tags_with_processes_and_open_files() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let mut call = |f: &mut vfs::FileState, id, a, b, c| {
        f.syscall::<HostUser, _>(&mut fs, id, [a, b, c, 0, 0, 0])
    };
    let cwd = -100isize as usize;
    HostUser::store(0, b"/proc/sys/net/ipv4/conf/lo/tag\0").unwrap();
    HostUser::store(128, b"-23\n").unwrap();
    HostUser::store(160, b"42\n").unwrap();
    assert_eq!(call(&mut f, 56, cwd, 0, 2), 3);
    assert_eq!(call(&mut f, 64, 3, 128, 4), 4);
    f.clone_process_files(10, 10, 11, false, false, true, false)
        .unwrap();
    f.select_process(11).unwrap();
    // The inherited fd still holds the initial namespace. A new open uses the child's.
    assert_eq!(call(&mut f, 62, 3, 0, 0), 0);
    assert_eq!(call(&mut f, 63, 3, 64, 16), 4);
    USER.with_borrow(|u| assert_eq!(&u[64..68], b"-23\n"));
    assert_eq!(call(&mut f, 56, cwd, 0, 2), 4);
    assert_eq!(call(&mut f, 63, 4, 64, 16), 2);
    USER.with_borrow(|u| assert_eq!(&u[64..66], b"0\n"));
    assert_eq!(call(&mut f, 62, 4, 0, 0), 0);
    assert_eq!(call(&mut f, 64, 4, 160, 3), 3);
    f.clone_files(11, 11, 12, false, false, false).unwrap();
    f.exit_process(11);
    f.select_process(12).unwrap();
    assert_eq!(call(&mut f, 56, cwd, 0, 2), 5);
    assert_eq!(call(&mut f, 63, 5, 64, 16), 3);
    USER.with_borrow(|u| assert_eq!(&u[64..67], b"42\n"));
    // Sharing descriptors must not merge network state. Keep the old fd
    // open across teardown and reuse of the process slot.
    f.clone_process_files(12, 12, 13, true, false, true, false)
        .unwrap();
    f.exit_process(12);
    f.select_process(13).unwrap();
    f.clone_process_files(13, 13, 14, false, false, true, false)
        .unwrap();
    f.select_process(14).unwrap();
    assert_eq!(call(&mut f, 56, cwd, 0, 2), 6);
    assert_eq!(call(&mut f, 63, 6, 64, 16), 2);
    USER.with_borrow(|u| assert_eq!(&u[64..66], b"0\n"));
    assert_eq!(call(&mut f, 62, 4, 0, 0), 0);
    assert_eq!(call(&mut f, 63, 4, 64, 16), 3);
    USER.with_borrow(|u| assert_eq!(&u[64..67], b"42\n"));
    f.exit_process(14);
    f.exit_process(13);
    f.select_process(10).unwrap();
    assert_eq!(call(&mut f, 62, 3, 0, 0), 0);
    assert_eq!(call(&mut f, 63, 3, 64, 16), 4);
    USER.with_borrow(|u| assert_eq!(&u[64..68], b"-23\n"));
}

#[test]
fn stage3_file_handles_roundtrip_and_errors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    assert!(vfs::FileState::handles(264));
    assert!(vfs::FileState::handles(265));

    // Create /tmp/hfile with content and symlink /tmp/hsym -> hfile.
    HostUser::store(0, b"/tmp/hfile\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]);
    assert!(fd >= 0);
    HostUser::store(32, b"handle-ok").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [fd as usize, 32, 9, 0, 0, 0]),
        9
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );
    HostUser::store(48, b"/tmp/hsym\0").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 36, [0, cwd, 48, 0, 0, 0]),
        0
    );

    // 1. EOVERFLOW when handle_bytes == 0, updates handle_bytes to 16.
    HostUser::store(128, &[0u8; 32]).unwrap();
    HostUser::store(160, &[0u8; 8]).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 264, [cwd, 0, 128, 160, 0, 0]),
        -75
    );
    let needed = USER.with_borrow(|m| u32::from_le_bytes(m[128..132].try_into().unwrap()));
    assert_eq!(needed, 16);

    // 2. Invalid mount_id_ptr checked before EOVERFLOW -> EFAULT (-14).
    HostUser::store(128, &[0u8; 32]).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 264, [cwd, 0, 128, usize::MAX, 0, 0]),
        -14
    );

    // 3. Successful name_to_handle_at + open_by_handle_at roundtrip.
    HostUser::store(128, &16u32.to_le_bytes()).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 264, [cwd, 0, 128, 160, 0, 0]),
        0
    );
    HostUser::store(64, b"/tmp\0").unwrap();
    let mfd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 64, 0, 0, 0, 0]) as usize;
    let hfd = f.syscall::<HostUser, _>(&mut fs, 265, [mfd, 128, 0, 0, 0, 0]);
    assert!(hfd >= 0);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 63, [hfd as usize, 256, 16, 0, 0, 0]),
        9
    );
    USER.with_borrow(|m| assert_eq!(&m[256..265], b"handle-ok"));
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [hfd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // 4. Unprivileged caller lacks CAP_DAC_READ_SEARCH -> EPERM (-1).
    let mut unpriv = linux_credentials::Credentials::ROOT;
    unpriv.uid = linux_credentials::Ids {
        real: 1000,
        effective: 1000,
        saved: 1000,
        fs: 1000,
    };
    unpriv.gid = linux_credentials::Ids {
        real: 1000,
        effective: 1000,
        saved: 1000,
        fs: 1000,
    };
    unpriv.effective = 0;
    unpriv.permitted = 0;
    f.credentials = unpriv;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 265, [mfd, 128, 0, 0, 0, 0]),
        -1
    );
    f.credentials = linux_credentials::Credentials::ROOT;

    // 5. Unlinking target makes handle stale (ESTALE -116), even after creating a new file.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 35, [cwd, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 265, [mfd, 128, 0, 0, 0, 0]),
        -116
    );
    let fd2 = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]);
    assert!(fd2 >= 0);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd2 as usize, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 265, [mfd, 128, 0, 0, 0, 0]),
        -116
    );

    // 6. Symlink handle rejected with ELOOP (-40) unless O_PATH is set.
    HostUser::store(128, &16u32.to_le_bytes()).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 264, [cwd, 48, 128, 160, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 265, [mfd, 128, 0, 0, 0, 0]),
        -40
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [mfd, 0, 0, 0, 0, 0]),
        0
    );
}

#[test]
fn stage3_utimensat_permissions_and_pipe_soft_limit() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o040755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    REALTIME.set(Some((1_700_000_000, 0)));

    // Root creates /tmp/ut_ro (0644) and /tmp/ut_rw (0666).
    HostUser::store(8, b"/tmp/ut_ro\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd, 0, 0, 0, 0, 0]),
        0
    );
    HostUser::store(24, b"/tmp/ut_rw\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 24, 0o102, 0o666, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 52, [fd, 0o666, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd, 0, 0, 0, 0, 0]),
        0
    );

    // Lower /proc/sys/fs/pipe-user-pages-soft to 16 pages (64 KiB) as root.
    HostUser::store(128, b"/proc/sys/fs/pipe-user-pages-soft\0").unwrap();
    let pfd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 128, 1, 0, 0, 0]) as usize;
    HostUser::store(176, b"16\n").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [pfd, 176, 3, 0, 0, 0]),
        3
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [pfd, 0, 0, 0, 0, 0]),
        0
    );

    // Switch to unprivileged nobody (65534:65534).
    let mut nobody = linux_credentials::Credentials::ROOT;
    nobody.uid = linux_credentials::Ids {
        real: 65534,
        effective: 65534,
        saved: 65534,
        fs: 65534,
    };
    nobody.gid = linux_credentials::Ids {
        real: 65534,
        effective: 65534,
        saved: 65534,
        fs: 65534,
    };
    nobody.effective = 0;
    nobody.permitted = 0;
    f.credentials = nobody;

    // Non-owner setting NULL times: EACCES (-13) on 0644, 0 on 0666.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 88, [cwd, 8, 0, 0, 0, 0]),
        -13
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 88, [cwd, 24, 0, 0, 0, 0]),
        0
    );
    // Non-owner setting explicit times: EPERM (-1) even on 0666.
    let mut ts = [0u8; 32];
    ts[0..8].copy_from_slice(&1000i64.to_le_bytes());
    ts[16..24].copy_from_slice(&1000i64.to_le_bytes());
    HostUser::store(64, &ts).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 88, [cwd, 24, 64, 0, 0, 0]),
        -1
    );

    // Unprivileged user creates first pipe (64 KiB == soft limit) and second pipe (capped to 4 KiB).
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 59, [200, 0, 0, 0, 0, 0]),
        0
    );
    let (r1, w1) = USER.with_borrow(|m| {
        (
            i32::from_le_bytes(m[200..204].try_into().unwrap()) as usize,
            i32::from_le_bytes(m[204..208].try_into().unwrap()) as usize,
        )
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 25, [r1, 1032, 0, 0, 0, 0]),
        65536
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 59, [208, 0, 0, 0, 0, 0]),
        0
    );
    let (r2, w2) = USER.with_borrow(|m| {
        (
            i32::from_le_bytes(m[208..212].try_into().unwrap()) as usize,
            i32::from_le_bytes(m[212..216].try_into().unwrap()) as usize,
        )
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 25, [r2, 1032, 0, 0, 0, 0]),
        4096
    );
    for close_fd in [r1, w1, r2, w2] {
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 57, [close_fd, 0, 0, 0, 0, 0]),
            0
        );
    }
    f.credentials = linux_credentials::Credentials::ROOT;
    REALTIME.set(None);
}

#[test]
fn stage3_proc_config_filesystems_and_loop_device() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    let cwd = -100isize as usize;

    // 1. /proc/filesystems reports real supported filesystems.
    HostUser::store(0, b"/proc/filesystems\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    let n = f.syscall::<HostUser, _>(&mut fs, 63, [fd, 256, 256, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let text = core::str::from_utf8(&m[256..256 + n]).unwrap();
        assert!(text.contains("nodev\ttmpfs\n"));
        assert!(text.contains("\text4\n"));
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd, 0, 0, 0, 0, 0]),
        0
    );

    // 2. LOOP_SET_STATUS (legacy 160-byte struct loop_info) + LOOP_GET_STATUS roundtrip.
    HostUser::store(0, b"/tmp/loop.img\0").unwrap();
    let img_fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o600, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [img_fd, 65536, 0, 0, 0, 0]),
        0
    );
    HostUser::store(32, b"/dev/loop-control\0").unwrap();
    let ctl_fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 32, 2, 0, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [ctl_fd, 0x4c82, 0, 0, 0, 0]),
        0
    );
    HostUser::store(64, b"/dev/loop0\0").unwrap();
    let loop_fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 64, 2, 0, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [loop_fd, 0x4c00, img_fd, 0, 0, 0]),
        0
    );
    let mut info = [0u8; 160];
    info[36..48].copy_from_slice(b"test_dev.img");
    HostUser::store(512, &info).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [loop_fd, 0x4c02, 512, 0, 0, 0]),
        0
    );
    HostUser::store(768, &[0u8; 160]).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [loop_fd, 0x4c03, 768, 0, 0, 0]),
        0
    );
    USER.with_borrow(|m| {
        assert_eq!(
            u32::from_le_bytes(m[768 + 32..768 + 36].try_into().unwrap()),
            0
        );
        assert_eq!(&m[768 + 36..768 + 48], b"test_dev.img");
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [ctl_fd, 0x4c82, 0, 0, 0, 0]),
        1
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [loop_fd, 0x8008_1272, 256, 0, 0, 0]),
        0
    );
    USER.with_borrow(|m| {
        assert_eq!(u64::from_le_bytes(m[256..264].try_into().unwrap()), 65536);
    });
    // Write through /dev/loop0 and read back from the backing file.
    HostUser::store(300, b"loop-data!").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 68, [loop_fd, 300, 10, 512, 0, 0]),
        10
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 67, [img_fd, 320, 10, 512, 0, 0]),
        10
    );
    USER.with_borrow(|m| assert_eq!(&m[320..330], b"loop-data!"));
    // Detach frees slot 0 again and clears write stats.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [loop_fd, 0x4c01, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 29, [ctl_fd, 0x4c82, 0, 0, 0, 0]),
        0
    );
    for close_fd in [loop_fd, ctl_fd, img_fd] {
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 57, [close_fd, 0, 0, 0, 0, 0]),
            0
        );
    }
}

#[test]
fn stage3_vfat_lfn_dir_ops_fspick_and_pipe_fstatfs() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    f.select_process(10).unwrap();
    f.register_image(block::Unit::Auxiliary, 0, fat_image())
        .unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }

    // 1. fstatfs on pipe returns PIPEFS_MAGIC (0x50495045).
    assert_eq!(call!(59, [16, 0, 0, 0, 0, 0]), 0);
    let (pr, pw) = USER.with_borrow(|m| {
        (
            i32::from_le_bytes(m[16..20].try_into().unwrap()) as usize,
            i32::from_le_bytes(m[20..24].try_into().unwrap()) as usize,
        )
    });
    assert_eq!(call!(44, [pr, 256, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[256..264].try_into().unwrap()),
            0x5049_5045
        );
    });
    assert_eq!(call!(57, [pr, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(57, [pw, 0, 0, 0, 0, 0]), 0);

    // 2. Mount writable VFAT on /tmp/vfat and test LFN create, mkdir, rename, chmod, unlink, rmdir, fspick.
    HostUser::store(8, b"/tmp/vfat\0").unwrap();
    HostUser::store(24, b"/dev/vdb\0").unwrap();
    HostUser::store(40, b"vfat\0").unwrap();
    assert_eq!(call!(34, [cwd, 8, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [24, 8, 40, 0, 0, 0]), 0);

    HostUser::store(48, b"/tmp/vfat/long_directory_name\0").unwrap();
    assert_eq!(call!(34, [cwd, 48, 0o755, 0, 0, 0]), 0);
    HostUser::store(96, b"/tmp/vfat/long_directory_name/LongFileName_Test.txt\0").unwrap();
    let fd = call!(56, [cwd, 96, 0o102, 0o644, 0, 0]);
    assert!(fd >= 0);
    HostUser::store(200, b"vfat-lfn-ok").unwrap();
    assert_eq!(call!(64, [fd as usize, 200, 11, 0, 0, 0]), 11);
    assert_eq!(call!(57, [fd as usize, 0, 0, 0, 0, 0]), 0);

    // chmod succeeds on writable VFAT; rename across LFN preserves content; unlink + rmdir succeed.
    assert_eq!(call!(53, [cwd, 96, 0o644, 0, 0, 0]), 0);
    HostUser::store(160, b"/tmp/vfat/renamed_long_file.txt\0").unwrap();
    assert_eq!(call!(38, [cwd, 96, cwd, 160, 0, 0]), 0);
    let rfd = call!(56, [cwd, 160, 0, 0, 0, 0]);
    assert!(rfd >= 0);
    assert_eq!(call!(63, [rfd as usize, 256, 16, 0, 0, 0]), 11);
    USER.with_borrow(|m| assert_eq!(&m[256..267], b"vfat-lfn-ok"));
    assert_eq!(call!(57, [rfd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 160, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 48, 0x200, 0, 0, 0]), 0);

    // mknod(S_IFREG) succeeds on writable VFAT; special files return EPERM (-1).
    HostUser::store(240, b"/tmp/vfat/mknod_reg.txt\0").unwrap();
    HostUser::store(280, b"/tmp/vfat/mknod_fifo\0").unwrap();
    assert_eq!(call!(33, [cwd, 240, 0o100644, 0, 0, 0]), 0);
    assert_eq!(call!(33, [cwd, 280, 0o010644, 0, 0, 0]), -1);
    assert_eq!(call!(35, [cwd, 240, 0, 0, 0, 0]), 0);

    // 3. fspick + FSCONFIG_SET_FLAG("ro") + FSCONFIG_CMD_RECONFIGURE succeeds.
    assert!(vfs::FileState::handles(433));
    let pfd = call!(433, [cwd, 8, 0, 0, 0, 0]);
    assert!(pfd >= 0);
    HostUser::store(64, b"ro\0").unwrap();
    assert_eq!(call!(431, [pfd as usize, 0, 64, 0, 0, 0]), 0);
    assert_eq!(call!(431, [pfd as usize, 7, 0, 0, 0, 0]), 0);
    assert_eq!(call!(57, [pfd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [8, 0, 0, 0, 0, 0]), 0);

    // 4. fsconfig(FSCONFIG_SET_PATH / SET_PATH_EMPTY / SET_FD) on unsupported key returns EOPNOTSUPP (-95).
    HostUser::store(200, b"tmpfs\0").unwrap();
    HostUser::store(216, b"sync\0").unwrap();
    HostUser::store(224, b"/tmp\0").unwrap();
    HostUser::store(232, b"\0").unwrap();
    let tfd = call!(430, [200, 0, 0, 0, 0, 0]);
    assert!(tfd >= 0);
    assert_eq!(call!(431, [tfd as usize, 3, 216, 224, cwd, 0]), -95);
    assert_eq!(call!(431, [tfd as usize, 4, 216, 232, cwd, 0]), -95);
    assert_eq!(call!(431, [tfd as usize, 5, 216, 0, 0, 0]), -95);
    assert_eq!(call!(57, [tfd as usize, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn issue80_running_executable_write_protection() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }

    // Create two executable files in /tmp/src: /tmp/src/prog and /tmp/src/other.
    let payload = b"#!/bin/sh\necho ok\n";
    HostUser::store(0, b"/tmp/src\0").unwrap();
    HostUser::store(16, b"/tmp/src/prog\0").unwrap();
    HostUser::store(32, b"/tmp/src/other\0").unwrap();
    HostUser::store(64, b"/tmp/src/prog_hard\0").unwrap();
    HostUser::store(96, b"/tmp/src/prog_sym\0").unwrap();
    HostUser::store(128, b"/tmp/bind_dir\0").unwrap();
    HostUser::store(160, b"/tmp/bind_dir/prog\0").unwrap();
    HostUser::store(208, b"/tmp/mnt2\0").unwrap();
    HostUser::store(224, b"tmpfs\0").unwrap();
    HostUser::store(240, b"/tmp/mnt2/unrelated\0").unwrap();
    HostUser::store(280, payload).unwrap();

    assert_eq!(call!(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    let wfd = call!(56, [cwd, 16, 0o102, 0o755, 0, 0]);
    assert!(wfd >= 0);
    assert_eq!(
        call!(64, [wfd as usize, 280, payload.len(), 0, 0, 0]),
        payload.len() as isize
    );

    // Reverse check: while writable fd is open, read_exec and exec_identity return ETXTBSY (-26).
    let mut exec_buf = [0u8; 64];
    assert_eq!(
        f.read_exec(&mut fs, "/tmp/src/prog", &mut exec_buf),
        Err(-26)
    );
    assert!(matches!(
        f.exec_identity(&mut fs, "/tmp/src/prog"),
        Err(-26)
    ));

    // Hard link & symlink aliases also fail exec while writable fd is open.
    assert_eq!(call!(37, [cwd, 16, cwd, 64, 0, 0]), 0); // linkat
    assert_eq!(call!(36, [16, cwd, 96, 0, 0, 0]), 0); // symlinkat
    assert_eq!(
        f.read_exec(&mut fs, "/tmp/src/prog_hard", &mut exec_buf),
        Err(-26)
    );
    assert_eq!(
        f.read_exec(&mut fs, "/tmp/src/prog_sym", &mut exec_buf),
        Err(-26)
    );

    // dup'd writable fd keeps ETXTBSY until the last writable fd is closed.
    let dup_fd = call!(23, [wfd as usize, 0, 0, 0, 0, 0]);
    assert!(dup_fd >= 0);
    assert_eq!(call!(57, [wfd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        f.read_exec(&mut fs, "/tmp/src/prog", &mut exec_buf),
        Err(-26)
    );
    assert_eq!(call!(57, [dup_fd as usize, 0, 0, 0, 0, 0]), 0);

    // O_RDONLY and O_PATH opens do NOT block exec.
    let ro_fd = call!(56, [cwd, 16, 0, 0, 0, 0]);
    let path_fd = call!(56, [cwd, 16, 0o10000000, 0, 0, 0]);
    assert!(ro_fd >= 0 && path_fd >= 0);
    assert_eq!(
        f.read_exec(&mut fs, "/tmp/src/prog", &mut exec_buf),
        Ok(payload.len())
    );
    let prog_id = f.exec_identity(&mut fs, "/tmp/src/prog").unwrap();
    assert_eq!(call!(57, [ro_fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(57, [path_fd as usize, 0, 0, 0, 0, 0]), 0);

    // Create /tmp/src/other, bind-mount /tmp/src -> /tmp/bind_dir, and mount separate tmpfs at /tmp/mnt2.
    let ofd = call!(56, [cwd, 32, 0o102, 0o755, 0, 0]);
    assert!(ofd >= 0);
    assert_eq!(
        call!(64, [ofd as usize, 280, payload.len(), 0, 0, 0]),
        payload.len() as isize
    );
    assert_eq!(call!(57, [ofd as usize, 0, 0, 0, 0, 0]), 0);
    let other_id = f.exec_identity(&mut fs, "/tmp/src/other").unwrap();

    assert_eq!(call!(34, [cwd, 128, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [0, 128, 0, 4096, 0, 0]), 0); // MS_BIND
    assert_eq!(call!(34, [cwd, 208, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(40, [224, 208, 224, 0, 0, 0]), 0); // tmpfs
    let ufd = call!(56, [cwd, 240, 0o102, 0o755, 0, 0]);
    assert!(ufd >= 0);
    assert_eq!(call!(57, [ufd as usize, 0, 0, 0, 0, 0]), 0);

    // PID 10 executes /tmp/src/prog.
    f.set_exec_identity(prog_id, None);

    // creat (O_CREAT|O_WRONLY|O_TRUNC), O_WRONLY, O_RDWR, O_RDONLY|O_TRUNC, truncate all fail ETXTBSY.
    assert_eq!(call!(56, [cwd, 16, 0o1101, 0o755, 0, 0]), -26); // creat
    assert_eq!(call!(56, [cwd, 16, 1, 0, 0, 0]), -26); // O_WRONLY
    assert_eq!(call!(56, [cwd, 16, 2, 0, 0, 0]), -26); // O_RDWR
    assert_eq!(call!(56, [cwd, 16, 0o1000, 0, 0, 0]), -26); // O_RDONLY | O_TRUNC
    assert_eq!(call!(45, [16, 0, 0, 0, 0, 0]), -26); // truncate

    // Hard link, symlink, bind mount, and /proc/10/exe also fail ETXTBSY.
    assert_eq!(call!(56, [cwd, 64, 0o1101, 0o755, 0, 0]), -26);
    assert_eq!(call!(56, [cwd, 96, 1, 0, 0, 0]), -26);
    assert_eq!(call!(56, [cwd, 160, 0o1101, 0o755, 0, 0]), -26);
    HostUser::store(320, b"/proc/10/exe\0").unwrap();
    assert_eq!(call!(56, [cwd, 320, 1, 0, 0, 0]), -26);

    // open_by_handle_at with write flags also fails ETXTBSY, while O_RDONLY succeeds.
    USER.with_borrow_mut(|m| m[352..356].copy_from_slice(&16u32.to_le_bytes()));
    assert_eq!(call!(264, [cwd, 16, 352, 400, 0, 0]), 0);
    assert_eq!(call!(265, [cwd, 352, 1, 0, 0, 0]), -26);
    assert_eq!(call!(265, [cwd, 352, 0o1000, 0, 0, 0]), -26);
    let hro = call!(265, [cwd, 352, 0, 0, 0, 0]);
    assert!(hro >= 0);
    assert_eq!(call!(57, [hro as usize, 0, 0, 0, 0, 0]), 0);

    // File was NOT truncated and O_RDONLY reads intact bytes.
    let rfd = call!(56, [cwd, 16, 0, 0, 0, 0]);
    assert!(rfd >= 0);
    assert_eq!(
        call!(63, [rfd as usize, 440, 64, 0, 0, 0]),
        payload.len() as isize
    );
    USER.with_borrow(|m| assert_eq!(&m[440..440 + payload.len()], payload));
    assert_eq!(call!(57, [rfd as usize, 0, 0, 0, 0, 0]), 0);

    // Unrelated files on same fs and separate tmpfs remain writable.
    let ok_fd = call!(56, [cwd, 32, 0o1001, 0, 0, 0]);
    assert!(ok_fd >= 0);
    assert_eq!(call!(57, [ok_fd as usize, 0, 0, 0, 0, 0]), 0);
    let ok_fd2 = call!(56, [cwd, 240, 0o1101, 0o755, 0, 0]);
    assert!(ok_fd2 >= 0);
    assert_eq!(call!(57, [ok_fd2 as usize, 0, 0, 0, 0, 0]), 0);

    // Fork PID 11 (inherits /tmp/src/prog); PID 10 execs /tmp/src/other -> /tmp/src/prog STILL protected.
    f.fork_process(10, 11).unwrap();
    f.select_process(10).unwrap();
    f.set_exec_identity(other_id, None);
    assert_eq!(call!(56, [cwd, 16, 0o1101, 0o755, 0, 0]), -26);
    assert_eq!(call!(56, [cwd, 32, 1, 0, 0, 0]), -26);

    // PID 11 exits -> last exec ref to /tmp/src/prog released -> creat & truncate now succeed!
    f.exit_process(11);
    f.select_process(10).unwrap();
    let recovered = call!(56, [cwd, 16, 0o1101, 0o755, 0, 0]);
    assert!(recovered >= 0);
    assert_eq!(call!(57, [recovered as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(45, [16, 0, 0, 0, 0, 0]), 0);

    // Cleanup mounts.
    assert_eq!(call!(39, [128, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [208, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn fanotify_resident_ram_checks_read_and_pread_before_copy() {
    use vfs::User;
    // Observe whether copyout used the file page or the alias-safe staging
    // buffer. The synthetic user memory is disjoint from both.
    thread_local! {
        static SOURCE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    struct Reader;
    impl User for Reader {
        fn independent_ram_buffer(_: usize, _: usize, _: bool) -> bool {
            true
        }
        fn check(ptr: usize, len: usize, write: bool) -> bool {
            HostUser::check(ptr, len, write)
        }
        fn load(ptr: usize, out: &mut [u8]) -> Result<(), isize> {
            HostUser::load(ptr, out)
        }
        fn store(ptr: usize, data: &[u8]) -> Result<(), isize> {
            assert_eq!(SOURCE.replace(Some(data.as_ptr() as usize)), None);
            HostUser::store(ptr, data)
        }
        fn path(ptr: usize, out: &mut [u8]) -> Result<&str, isize> {
            HostUser::path(ptr, out)
        }
        fn console_write(_: &[u8]) {
            unreachable!()
        }
    }

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    HostUser::store(8, b"/tmp/resident\0").unwrap();
    HostUser::store(40, b"abcde").unwrap();
    let fd = call!(56, [cwd, 8, 0o102, 0o600, 0, 0]) as usize;
    assert_eq!(f.try_ram_write::<HostUser>(fd, 40, 5), Ok(Some(5)));
    let ro = call!(56, [cwd, 8, 0, 0, 0, 0]) as usize;
    let wo = call!(56, [cwd, 8, 1, 0, 0, 0]) as usize;
    assert!(matches!(f.map_source_prot(&mut fs, wo, false, 1), Err(-13)));
    assert!(matches!(f.map_source_prot(&mut fs, ro, true, 3), Err(-13)));
    let mapping = f.map_source_prot(&mut fs, ro, true, 1).unwrap();
    assert!(mapping.is_ram() && !mapping.may_write);
    let pin = mapping.pin_page(0, |_, _, _| unreachable!()).unwrap();
    let page = pin.address();
    mapping.release_page(pin);
    f.fork_process(10, 11).unwrap();

    for mapped in [true, false] {
        if !mapped {
            f.release_mapping(&mapping);
        }
        for (id, start, bytes) in [(63, 1, b"bc"), (67, 3, b"de")] {
            for answer in [2u32, 1] {
                f.select_process(10).unwrap();
                assert_eq!(call!(62, [fd, 1, 0, 0, 0, 0]), 1);
                let fan = call!(262, [6, 0, 0, 0, 0, 0]) as usize;
                assert_eq!(call!(263, [fan, 1, 0x20000, cwd, 8, 0]), 0);
                f.select_process(11).unwrap();
                assert_eq!(f.try_ram_write::<HostUser>(fd, 40, 2), Ok(None));
                assert!(!f.resident_device_io(fd, &mut [0; 2], false));
                // Includes a denied read after the final mark disappeared.
                assert_eq!(
                    f.resident_ram::<Reader>(id, [fd, 81, 2, 3, 0, 0], || Some((42, 0))),
                    Ok(None)
                );
                assert_eq!(SOURCE.get(), None);
                HostUser::store(81, b"??").unwrap();
                let args = [fd, 81, 2, 3, 0, 0];
                assert_eq!(
                    f.syscall_may_block::<Reader, _>(&mut fs, id, args, 11),
                    None
                );
                assert_eq!(SOURCE.get(), None);
                f.select_process(10).unwrap();
                assert_eq!(call!(62, [fd, 0, 1, 0, 0, 0]), 1);
                assert_eq!(call!(63, [fan, 128, 48, 0, 0, 0]), 24);
                let event = USER.with_borrow(|m| {
                    assert_eq!(u64::from_le_bytes(m[136..144].try_into().unwrap()), 0x20000);
                    i32::from_le_bytes(m[144..148].try_into().unwrap()) as usize
                });
                HostUser::store(148, &answer.to_le_bytes()).unwrap();
                assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), 8);
                assert_eq!(call!(57, [event, 0, 0, 0, 0, 0]), 0);
                // No mark remains on retry. A pending denial still binds.
                assert_eq!(call!(57, [fan, 0, 0, 0, 0, 0]), 0);
                f.select_process(11).unwrap();
                assert!(!f.resident_device_io(fd, &mut [0; 2], false));
                // Includes a denied read after the final mark disappeared.
                assert_eq!(
                    f.resident_ram::<Reader>(id, [fd, 81, 2, 3, 0, 0], || Some((42, 0))),
                    Ok(None)
                );
                assert_eq!(SOURCE.get(), None);
                let result = f.syscall_may_block::<Reader, _>(&mut fs, id, args, 11);
                if answer == 2 {
                    assert_eq!(result, Some(-1));
                    assert_eq!(SOURCE.get(), None);
                    USER.with_borrow(|m| assert_eq!(&m[81..83], b"??"));
                } else {
                    assert_eq!(result, Some(2));
                    assert_eq!(SOURCE.take().unwrap() == page + start, !mapped);
                    USER.with_borrow(|m| assert_eq!(&m[81..83], bytes));
                }
                let cursor = if answer == 1 && id == 63 { 3 } else { 1 };
                assert_eq!(call!(62, [fd, 0, 1, 0, 0, 0]), cursor);
            }
        }
    }
}

#[test]
fn fanotify_access_waits_for_listener_and_cancels_on_close() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    HostUser::store(8, b"/tmp/permission\0").unwrap();
    HostUser::store(40, b"ab").unwrap();
    let fd = call!(56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(64, [fd, 40, 2, 0, 0, 0]), 2);
    assert_eq!(call!(62, [fd, 0, 0, 0, 0, 0]), 0);
    f.fork_process(10, 11).unwrap();
    f.select_process(10).unwrap();
    for answer in [2u32, 1, 0] {
        f.select_process(10).unwrap();
        let fan = call!(262, [6, 0, 0, 0, 0, 0]) as usize;
        assert_eq!(call!(263, [fan, 1, 0x20000, cwd, 8, 0]), 0);
        f.select_process(11).unwrap();
        for _ in 0..2 {
            assert_eq!(
                f.syscall_may_block::<HostUser, _>(&mut fs, 63, [fd, 80, 1, 0, 0, 0], 11),
                None
            );
        }
        f.select_process(10).unwrap();
        assert_eq!(call!(63, [fan, 128, 48, 0, 0, 0]), 24);
        let event_fd = USER.with_borrow(|m| {
            assert_eq!(u64::from_le_bytes(m[136..144].try_into().unwrap()), 0x20000);
            assert_eq!(i32::from_le_bytes(m[148..152].try_into().unwrap()), 11);
            i32::from_le_bytes(m[144..148].try_into().unwrap()) as usize
        });
        assert_eq!(call!(63, [event_fd, 88, 1, 0, 0, 0]), 1);
        assert_eq!(call!(63, [fan, 192, 24, 0, 0, 0]), -11);
        HostUser::store(148, &3u32.to_le_bytes()).unwrap();
        assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), -22);
        if answer != 0 {
            HostUser::store(148, &answer.to_le_bytes()).unwrap();
            assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), 8);
            assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), -2);
        }
        assert_eq!(call!(57, [event_fd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call!(57, [fan, 0, 0, 0, 0, 0]), 0);
        f.select_process(11).unwrap();
        assert_eq!(
            call!(63, [fd, 80, 1, 0, 0, 0]),
            if answer == 2 { -1 } else { 1 }
        );
        if answer != 2 {
            USER.with_borrow(|m| assert_eq!(m[80], if answer == 1 { b'a' } else { b'b' }));
        }
    }
}

#[test]
fn fanotify_closed_read_cannot_authorize_a_new_read_on_dup() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    HostUser::store(8, b"/tmp/permission\0").unwrap();
    HostUser::store(40, b"ab").unwrap();
    let fd = call!(56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(64, [fd, 40, 2, 0, 0, 0]), 2);
    assert_eq!(call!(62, [fd, 0, 0, 0, 0, 0]), 0);
    let dup = call!(23, [fd, 0, 0, 0, 0, 0]) as usize;
    let fan = call!(262, [6, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call!(263, [fan, 1, 0x20000, cwd, 8, 0]), 0);
    f.clone_files(10, 10, 11, false, true, false).unwrap();
    for target in [fd, dup] {
        f.select_process(11).unwrap();
        let read = [target, 80, 1, 0, 0, 0];
        assert_eq!(
            f.syscall_may_block::<HostUser, _>(&mut fs, 63, read, 11),
            None
        );
        f.select_process(10).unwrap();
        assert_eq!(call!(63, [fan, 128, 48, 0, 0, 0]), 24);
        let event = USER.with_borrow(|m| i32::from_le_bytes(m[144..148].try_into().unwrap()));
        HostUser::store(148, &1u32.to_le_bytes()).unwrap();
        assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), 8);
        assert_eq!(call!(57, [event as usize, 0, 0, 0, 0, 0]), 0);
        if target == fd {
            assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);
        }
        f.select_process(11).unwrap();
        assert_eq!(
            f.syscall_may_block::<HostUser, _>(&mut fs, 63, read, 11),
            Some(if target == fd { -9 } else { 1 })
        );
    }
    USER.with_borrow(|m| assert_eq!(m[80], b'a'));
}

#[test]
fn fanotify_readv_needs_every_group_once_and_cancel_removes_waits() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    HostUser::store(8, b"/tmp/readv\0").unwrap();
    HostUser::store(40, b"ab").unwrap();
    let fd = call!(56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(64, [fd, 40, 2, 0, 0, 0]), 2);
    assert_eq!(call!(62, [fd, 0, 0, 0, 0, 0]), 0);
    f.fork_process(10, 11).unwrap();
    f.select_process(10).unwrap();
    let groups = [0, 1].map(|_| {
        let fan = call!(262, [6, 0, 0, 0, 0, 0]) as usize;
        assert_eq!(call!(263, [fan, 1, 0x20000, cwd, 8, 0]), 0);
        fan
    });
    for (index, value) in [80u64, 1, 88, 1].into_iter().enumerate() {
        HostUser::store(256 + 8 * index, &value.to_le_bytes()).unwrap();
    }
    let args = [fd, 256, 2, 0, 0, 0];
    f.select_process(11).unwrap();
    assert_eq!(
        f.syscall_may_block::<HostUser, _>(&mut fs, 65, args, 11),
        None
    );
    f.cancel_fanotify_read(11);
    f.select_process(10).unwrap();
    for fan in groups {
        assert_eq!(call!(63, [fan, 128, 24, 0, 0, 0]), -11);
    }
    for fan in groups {
        f.select_process(11).unwrap();
        assert_eq!(
            f.syscall_may_block::<HostUser, _>(&mut fs, 65, args, 11),
            None
        );
        f.select_process(10).unwrap();
        assert_eq!(call!(63, [fan, 128, 24, 0, 0, 0]), 24);
        let event_fd =
            USER.with_borrow(|m| i32::from_le_bytes(m[144..148].try_into().unwrap()) as usize);
        HostUser::store(148, &1u32.to_le_bytes()).unwrap();
        assert_eq!(call!(64, [fan, 144, 8, 0, 0, 0]), 8);
        assert_eq!(call!(57, [event_fd, 0, 0, 0, 0, 0]), 0);
    }
    f.select_process(11).unwrap();
    assert_eq!(call!(65, args), 2);
    USER.with_borrow(|m| assert_eq!((m[80], m[88]), (b'a', b'b')));
    f.select_process(10).unwrap();
    for fan in groups {
        assert_eq!(call!(63, [fan, 128, 24, 0, 0, 0]), -11);
    }
}

#[test]
fn fanotify_exec_combines_open_and_exec_but_respects_ignored_masks() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    HostUser::store(8, b"/tmp/prog\0").unwrap();
    let fd = call!(56, [cwd, 8, 0o101, 0o755, 0, 0]) as usize;
    assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);
    let fan = call!(262, [2, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call!(263, [fan, 1, 0x1020, cwd, 8, 0]), 0);
    let exe = f.exec_identity(&mut fs, "/tmp/prog").unwrap();
    assert_eq!(call!(63, [fan, 128, 48, 0, 0, 0]), -11);
    for expected in [0x1020u64, 0x20] {
        f.set_exec_identity(exe, None);
        assert_eq!(call!(63, [fan, 128, 48, 0, 0, 0]), 24);
        let event_fd = USER.with_borrow(|m| {
            assert_eq!(
                u64::from_le_bytes(m[136..144].try_into().unwrap()),
                expected
            );
            i32::from_le_bytes(m[144..148].try_into().unwrap()) as usize
        });
        assert_eq!(call!(57, [event_fd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call!(263, [fan, 0x21, 0x1000, cwd, 8, 0]), 0);
    }
}

#[test]
fn stage3_fanotify_init_mark_read_and_errors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = -100isize as usize;
    assert!(vfs::FileState::handles(262));
    assert!(vfs::FileState::handles(263));
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }

    // Invalid init combinations rejected with EINVAL.
    assert_eq!(call!(262, [0x0c, 0, 0, 0, 0, 0]), -22); // both CONTENT & PRE_CONTENT
    assert_eq!(call!(262, [0x800, 0, 0, 0, 0, 0]), -22); // REPORT_NAME without REPORT_DIR_FID
    assert_eq!(call!(262, [0x204, 0, 0, 0, 0, 0]), -22); // CLASS_CONTENT + REPORT_FID
    assert_eq!(call!(262, [0, 3, 0, 0, 0, 0]), -22); // invalid O_ACCMODE

    // Create /tmp/fan_test and mark it for FAN_OPEN | FAN_MODIFY | FAN_CLOSE_WRITE.
    HostUser::store(8, b"/tmp/fan_test\0").unwrap();
    let fd = call!(56, [cwd, 8, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);

    let fan_fd = call!(262, [2, 0, 0, 0, 0, 0]); // FAN_NONBLOCK, O_RDONLY
    assert!(fan_fd >= 0);
    assert_eq!(
        call!(263, [fan_fd as usize, 1, 0x20 | 0x02 | 0x08, cwd, 8, 0]),
        0
    );

    // Open, write, close /tmp/fan_test -> fanotify receives event with valid fd and mask.
    let wfd = call!(56, [cwd, 8, 2, 0, 0, 0]) as usize;
    HostUser::store(64, b"hello").unwrap();
    assert_eq!(call!(64, [wfd, 64, 5, 0, 0, 0]), 5);
    assert_eq!(call!(57, [wfd, 0, 0, 0, 0, 0]), 0);

    let n = call!(63, [fan_fd as usize, 256, 128, 0, 0, 0]);
    assert_eq!(n, 24);
    let (ev_len, vers, mask, ev_fd) = USER.with_borrow(|m| {
        (
            u32::from_le_bytes(m[256..260].try_into().unwrap()),
            m[260],
            u64::from_le_bytes(m[264..272].try_into().unwrap()),
            i32::from_le_bytes(m[272..276].try_into().unwrap()),
        )
    });
    assert_eq!(ev_len, 24);
    assert_eq!(vers, 3);
    assert_eq!(mask, 0x20 | 0x02 | 0x08);
    assert!(ev_fd >= 0);
    assert_eq!(call!(63, [ev_fd as usize, 400, 16, 0, 0, 0]), 5);
    USER.with_borrow(|m| assert_eq!(&m[400..405], b"hello"));
    // Closing ev_fd (FMODE_NONOTIFY) must not generate another fanotify event.
    assert_eq!(call!(57, [ev_fd as usize, 0, 0, 0, 0, 0]), 0);
    // Queue is now empty -> EAGAIN on non-blocking read.
    assert_eq!(call!(63, [fan_fd as usize, 256, 128, 0, 0, 0]), -11);
    assert_eq!(call!(57, [fan_fd as usize, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn basic_ramdisk_fat32_mount_lifecycle_and_errors() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr,$a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }

    // Zero resident sectors before first access.
    assert_eq!(f.ramdisk_resident_sectors(), 0);

    // /dev/vda2 is a compatibility symlink -> ram0 when primary partition 2 is absent.
    HostUser::store(0, b"/dev/vda2\0").unwrap();
    HostUser::store(32, b"/dev/ram0\0").unwrap();
    assert_eq!(call!(78, [cwd, 0, 400, 64, 0, 0]), 4);
    USER.with_borrow(|m| assert_eq!(&m[400..404], b"ram0"));
    assert_eq!(call!(79, [cwd, 0, 400, 0x100, 0, 0]), 0); // lstat /dev/vda2
    assert_eq!(call!(79, [cwd, 0, 560, 0, 0, 0]), 0); // stat /dev/vda2
    assert_eq!(call!(79, [cwd, 32, 720, 0, 0, 0]), 0); // stat /dev/ram0
    USER.with_borrow(|m| {
        assert_eq!(
            u32::from_le_bytes(m[416..420].try_into().unwrap()),
            0o120777
        );
        assert_eq!(
            u32::from_le_bytes(m[576..580].try_into().unwrap()),
            0o060600
        );
        assert_eq!(
            u64::from_le_bytes(m[592..600].try_into().unwrap()),
            1u64 << 8
        );
        assert_eq!(&m[576..600], &m[736..760]);
    });

    // Block ioctls, BPB read, and sparse resident footprint (6 sectors = 3 KiB).
    let blk = call!(56, [cwd, 0, 0, 0, 0, 0]);
    assert!(blk >= 0);
    let blk = blk as usize;
    assert_eq!(call!(29, [blk, 0x1260, 400, 0, 0, 0]), 0); // BLKGETSIZE
    assert_eq!(call!(29, [blk, 0x8008_1272, 416, 0, 0, 0]), 0); // BLKGETSIZE64
    assert_eq!(call!(29, [blk, 0x1268, 432, 0, 0, 0]), 0); // BLKSSZGET
    assert_eq!(call!(29, [blk, 0x8008_1270, 440, 0, 0, 0]), 0); // BLKBSZGET
    assert_eq!(call!(29, [blk, 0x125e, 448, 0, 0, 0]), 0); // BLKROGET
    USER.with_borrow(|m| {
        assert_eq!(u64::from_le_bytes(m[400..408].try_into().unwrap()), 131_072);
        assert_eq!(
            u64::from_le_bytes(m[416..424].try_into().unwrap()),
            64 * 1024 * 1024
        );
        assert_eq!(u32::from_le_bytes(m[432..436].try_into().unwrap()), 512);
        assert_eq!(u64::from_le_bytes(m[440..448].try_into().unwrap()), 4096);
        assert_eq!(u32::from_le_bytes(m[448..452].try_into().unwrap()), 0);
    });
    assert_eq!(call!(63, [blk, 512, 512, 0, 0, 0]), 512);
    USER.with_borrow(|m| {
        assert_eq!(&m[512 + 510..512 + 512], &[0x55, 0xaa]);
        assert_eq!(&m[512 + 82..512 + 90], b"FAT32   ");
        assert_eq!(
            u16::from_le_bytes(m[512 + 11..512 + 13].try_into().unwrap()),
            512
        );
    });
    assert_eq!(f.ramdisk_resident_sectors(), 6);
    assert_eq!(call!(62, [blk, 0, 2, 0, 0, 0]), (64 * 1024 * 1024) as isize); // SEEK_END
    assert_eq!(call!(62, [blk, 1, 2, 0, 0, 0]), -22); // beyond capacity -> EINVAL
    assert_eq!(call!(57, [blk, 0, 0, 0, 0, 0]), 0);

    // Prepare mountpoint /tmp/mnt with an underlying sentinel file, plus a regular file /tmp/reg.
    HostUser::store(64, b"/tmp/mnt\0").unwrap();
    HostUser::store(96, b"/tmp/mnt/under\0").unwrap();
    HostUser::store(128, b"/tmp/reg\0").unwrap();
    HostUser::store(160, b"vfat\0").unwrap();
    HostUser::store(176, b"ext2\0").unwrap();
    HostUser::store(184, b"xfs\0").unwrap();
    HostUser::store(192, b"/dev/vda3\0").unwrap();
    assert_eq!(call!(34, [cwd, 64, 0o755, 0, 0, 0]), 0);
    let ufd = call!(56, [cwd, 96, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(57, [ufd, 0, 0, 0, 0, 0]), 0);
    let rfd = call!(56, [cwd, 128, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(57, [rfd, 0, 0, 0, 0, 0]), 0);

    // Error paths: non-existent device, wrong fstype, invalid superblock, non-directory mountpoint, unmounted umount.
    assert_eq!(call!(40, [192, 64, 160, 0, 0, 0]), -19); // /dev/vda3 -> ENODEV
    assert_eq!(call!(40, [0, 64, 184, 0, 0, 0]), -19); // xfs -> ENODEV
    assert_eq!(call!(40, [0, 64, 176, 0, 0, 0]), -22); // FAT32 mounted as ext2 -> EINVAL
    assert_eq!(call!(40, [0, 128, 160, 0, 0, 0]), -20); // file mountpoint -> ENOTDIR
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), -22); // umount unmounted -> EINVAL

    // Mount /dev/vda2 -> /tmp/mnt (vfat, rw).
    assert_eq!(call!(40, [0, 64, 160, 0, 0, 0]), 0);
    // Underlying file is covered; opening /dev/vda2 or /dev/ram0 writable while mounted -> EBUSY.
    assert_eq!(call!(56, [cwd, 96, 0, 0, 0, 0]), -2);
    assert_eq!(call!(56, [cwd, 0, 2, 0, 0, 0]), -16);
    assert_eq!(call!(56, [cwd, 32, 2, 0, 0, 0]), -16);

    // Verify /proc/mounts reports honest real backing device /dev/ram0.
    HostUser::store(224, b"/proc/mounts\0").unwrap();
    let mfd = call!(56, [cwd, 224, 0, 0, 0, 0]) as usize;
    let mn = call!(63, [mfd, 512, 512, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let text = core::str::from_utf8(&m[512..512 + mn]).unwrap();
        assert!(text.contains("/dev/ram0 /tmp/mnt vfat rw 0 0\n"), "{text}");
    });
    assert_eq!(call!(57, [mfd, 0, 0, 0, 0, 0]), 0);

    // Real FAT32 operations: mkdir, create, write, read, stat, unlink, EBUSY on open fd.
    HostUser::store(256, b"/tmp/mnt/sub\0").unwrap();
    HostUser::store(288, b"/tmp/mnt/sub/hello.txt\0").unwrap();
    HostUser::store(320, b"/tmp/mnt/drop.txt\0").unwrap();
    HostUser::store(352, b"hello fat32 ramdisk!").unwrap();
    assert_eq!(call!(34, [cwd, 256, 0o755, 0, 0, 0]), 0);
    let hfd = call!(56, [cwd, 288, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(64, [hfd, 352, 20, 0, 0, 0]), 20);
    assert_eq!(call!(62, [hfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(63, [hfd, 400, 32, 0, 0, 0]), 20);
    USER.with_borrow(|m| assert_eq!(&m[400..420], b"hello fat32 ramdisk!"));
    assert_eq!(call!(80, [hfd, 600, 0, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u64::from_le_bytes(m[600..608].try_into().unwrap()),
            1u64 << 8
        );
        assert_eq!(u64::from_le_bytes(m[648..656].try_into().unwrap()), 20);
    });
    // Open file holds mount busy.
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call!(57, [hfd, 0, 0, 0, 0, 0]), 0);

    // Create and unlink another file.
    let dfd = call!(56, [cwd, 320, 0o102, 0o644, 0, 0]) as usize;
    assert_eq!(call!(64, [dfd, 352, 5, 0, 0, 0]), 5);
    assert_eq!(call!(57, [dfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 320, 0, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 320, 0, 0, 0, 0]), -2);

    // Unmount restores underlying /tmp/mnt directory.
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 288, 0, 0, 0, 0]), -2);
    let ufd = call!(56, [cwd, 96, 0, 0, 0, 0]);
    assert!(ufd >= 0);
    assert_eq!(call!(57, [ufd as usize, 0, 0, 0, 0, 0]), 0);

    // Remount preserves previously written FAT32 files and deletions.
    assert_eq!(call!(40, [0, 64, 160, 0, 0, 0]), 0);
    let hfd = call!(56, [cwd, 288, 0, 0, 0, 0]);
    assert!(hfd >= 0);
    assert_eq!(call!(63, [hfd as usize, 440, 32, 0, 0, 0]), 20);
    USER.with_borrow(|m| assert_eq!(&m[440..460], b"hello fat32 ramdisk!"));
    assert_eq!(call!(57, [hfd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 320, 0, 0, 0, 0]), -2);
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), 0);

    // Read-only mount rejects writes with EROFS while allowing reads.
    assert_eq!(call!(40, [0, 64, 160, 1, 0, 0]), 0); // MS_RDONLY
    let rofd = call!(56, [cwd, 288, 0, 0, 0, 0]);
    assert!(rofd >= 0);
    assert_eq!(call!(57, [rofd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(56, [cwd, 288, 2, 0, 0, 0]), -30); // EROFS
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), 0);

    // When a real primary partition 2 exists, it takes priority over the compatibility symlink.
    let mut disk = vec![0u8; 20 * 512];
    disk[510] = 0x55;
    disk[511] = 0xaa;
    // MBR partition 2 at entry offset 446 + 16 = 462: type 0x0c, start sector 8, 8 sectors.
    disk[462 + 4] = 0x0c;
    disk[462 + 8..462 + 12].copy_from_slice(&8u32.to_le_bytes());
    disk[462 + 12..462 + 16].copy_from_slice(&8u32.to_le_bytes());
    f.register_image(block::Unit::Primary, 2, BlockImage(disk))
        .unwrap();
    assert_eq!(call!(79, [cwd, 0, 600, 0x100, 0, 0]), 0); // lstat /dev/vda2 -> real block device!
    USER.with_borrow(|m| {
        assert_eq!(
            u32::from_le_bytes(m[616..620].try_into().unwrap()),
            0o060400
        );
        assert_eq!(
            u64::from_le_bytes(m[632..640].try_into().unwrap()),
            (252u64 << 8) | 2
        );
    });
    // /dev/ram0 remains independently available.
    assert_eq!(call!(79, [cwd, 32, 800, 0, 0, 0]), 0);
    USER.with_borrow(|m| {
        assert_eq!(
            u32::from_le_bytes(m[816..820].try_into().unwrap()),
            0o060600
        );
        assert_eq!(
            u64::from_le_bytes(m[832..840].try_into().unwrap()),
            1u64 << 8
        );
    });
}

#[test]
fn overlay_exec_and_lease_denials_precede_copy_up() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.start_case(&mut fs, ext4::ROOT, Some("deny")).unwrap();
    files.select_process(10).unwrap();
    stage4_overlay(&mut |nr, args| files.syscall::<HostUser, _>(&mut fs, nr, args));
    let cwd = -100isize as usize;
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }
    HostUser::store(480, b"/tmp/u/f\0").unwrap();
    assert_eq!(call!(53, [cwd, 160, 0o755, 0, 0, 0]), 0);
    let fd = call!(56, [cwd, 192, 0, 0, 0, 0]) as usize;
    assert_eq!(call!(25, [fd, 1024, 0, 0, 0, 0]), 0);
    HostUser::store(688, &16u32.to_le_bytes()).unwrap();
    assert_eq!(call!(264, [cwd, 192, 688, 720, 0, 0]), 0);
    let by_handle = [fd, 688, 0o5001, 0, 0, 0];
    let image = files.exec_identity(&mut fs, "/tmp/o/f").unwrap();
    files.set_exec_identity(image, None);
    let trunc = [cwd, 192, 0o5001, 0, 0, 0];
    assert_eq!(call!(265, by_handle), -26);
    assert_eq!(call!(56, trunc), -26);
    assert_eq!(call!(25, [fd, 1025, 0, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 480, 512, 0, 0, 0]), -2);

    let lower = files.exec_identity(&mut fs, "/tmp/l/f").unwrap();
    files.set_exec_identity(lower, None);
    assert_eq!(call!(265, by_handle), -11);
    assert_eq!(
        files.syscall_may_block::<HostUser, _>(&mut fs, 265, [fd, 688, 0o1001, 0, 0, 0], 10),
        None
    );
    assert_eq!(call!(56, trunc), -11);
    assert_eq!(call!(79, [cwd, 480, 512, 0, 0, 0]), -2);
    assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);

    // Copy-up does not write the lower object. Both upper aliases must agree.
    let writer = call!(56, [cwd, 192, 2, 0, 0, 0]);
    assert!(writer >= 0);
    assert!(matches!(files.exec_identity(&mut fs, "/tmp/u/f"), Err(-26)));
    assert_eq!(call!(57, [writer as usize, 0, 0, 0, 0, 0]), 0);
    let upper = files.exec_identity(&mut fs, "/tmp/u/f").unwrap();
    files.set_exec_identity(lower, Some(upper));
    assert_eq!(call!(56, trunc), -26);
    assert_eq!(call!(45, [192, 0, 0, 0, 0, 0]), -26);
    let mut buf = [0; 6];
    assert_eq!(files.read_exec(&mut fs, "/tmp/o/f", &mut buf), Ok(6));
    assert_eq!(&buf, b"abcdef");
}

#[test]
fn executable_mapping_retains_original_open_mode_until_last_unmap() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(0, b"/tmp/mapped\0").unwrap();
    HostUser::store(32, b"data").unwrap();
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }
    for shared in [true, false] {
        assert_eq!(call!(56, [cwd, 0, 0o102, 0o755, 0, 0]), 3);
        assert_eq!(call!(64, [3, 32, 4, 0, 0, 0]), 4);
        let first = files.map_source(&mut fs, 3, shared, false).unwrap();
        let second = files.map_source(&mut fs, 3, shared, true).unwrap();
        assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
        files.release_mapping(&second);
        assert!(matches!(
            files.exec_identity(&mut fs, "/tmp/mapped"),
            Err(-26)
        ));
        files.release_mapping(&first);
        assert!(files.exec_identity(&mut fs, "/tmp/mapped").is_ok());

        // A private writable view from a read-only fd never modifies the file.
        assert_eq!(call!(56, [cwd, 0, 0, 0, 0, 0]), 3);
        let ro = files.map_source(&mut fs, 3, false, true).unwrap();
        assert_eq!(call!(57, [3, 0, 0, 0, 0, 0]), 0);
        assert!(files.exec_identity(&mut fs, "/tmp/mapped").is_ok());
        files.release_mapping(&ro);
    }
}

#[test]
fn stage4_xattr_permissions_brd_and_unix_socket() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files
        .start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }

    // 1. Create regular file, hard link, symlink, FIFO, chr(1,3), blk(1,3), unknown blk(1,99).
    HostUser::store(0, b"/tmp/xreg\0").unwrap();
    HostUser::store(32, b"/tmp/xlink\0").unwrap();
    HostUser::store(64, b"/tmp/xsym\0").unwrap();
    HostUser::store(96, b"/tmp/xfifo\0").unwrap();
    HostUser::store(128, b"/tmp/xchr\0").unwrap();
    HostUser::store(160, b"/tmp/xblk\0").unwrap();
    HostUser::store(192, b"/tmp/xbadblk\0").unwrap();
    HostUser::store(224, b"user.testkey\0").unwrap();
    HostUser::store(256, b"trusted.tk\0").unwrap();
    HostUser::store(288, b"security.sk\0").unwrap();
    HostUser::store(320, b"system.posix_acl_access\0").unwrap();
    HostUser::store(352, b"val\0bin").unwrap();

    assert_eq!(call!(56, [cwd, 0, 0o102, 0o644, 0, 0]), 3); // open /tmp/xreg
    assert_eq!(call!(37, [cwd, 0, cwd, 32, 0, 0]), 0); // link /tmp/xreg -> /tmp/xlink
    assert_eq!(call!(36, [0, cwd, 64, 0, 0, 0]), 0); // symlink /tmp/xreg <- /tmp/xsym
    assert_eq!(call!(33, [cwd, 96, 0o010777, 0, 0, 0]), 0); // mknod fifo
    assert_eq!(call!(33, [cwd, 128, 0o020777, (1 << 8) | 3, 0, 0]), 0); // mknod chr 1:3
    assert_eq!(call!(33, [cwd, 160, 0o060777, (1 << 8) | 3, 0, 0]), 0); // mknod blk 1:3 (/dev/ram3)
    assert_eq!(call!(33, [cwd, 192, 0o060777, (1 << 8) | 99, 0, 0]), 0); // mknod blk 1:99 (unknown)

    // Unknown block minor (1, 99) must still fail with ENXIO (-6).
    assert_eq!(call!(56, [cwd, 192, 0, 0, 0, 0]), -6);

    // Block node (1, 3) opens /dev/ram3 and shares backing storage with /dev/ram3.
    let blk_fd = call!(56, [cwd, 160, 2, 0, 0, 0]);
    assert!(blk_fd >= 3);
    assert_eq!(call!(64, [blk_fd as usize, 352, 7, 0, 0, 0]), 7);
    HostUser::store(400, b"/dev/ram3\0").unwrap();
    let ram3_fd = call!(56, [cwd, 400, 0, 0, 0, 0]);
    assert!(ram3_fd >= 3);
    assert_eq!(call!(63, [ram3_fd as usize, 432, 7, 0, 0, 0]), 7);
    USER.with_borrow(|m| assert_eq!(&m[432..439], b"val\0bin"));
    assert_eq!(call!(57, [ram3_fd as usize, 0, 0, 0, 0, 0]), 0);

    // Binary value with embedded NUL preserved across hardlink and rename, and l* does not follow symlink.
    assert_eq!(call!(7, [3, 224, 352, 7, 1, 0]), 0); // fsetxattr XATTR_CREATE
    assert_eq!(call!(7, [3, 224, 352, 7, 1, 0]), -17); // EEXIST
    assert_eq!(call!(8, [32, 224, 464, 7, 0, 0]), 7); // getxattr via hardlink
    USER.with_borrow(|m| assert_eq!(&m[464..471], b"val\0bin"));
    assert_eq!(call!(9, [64, 224, 464, 7, 0, 0]), -61); // lgetxattr on symlink -> ENODATA
    assert_eq!(call!(6, [64, 224, 352, 7, 0, 0]), -1); // lsetxattr user.* on symlink -> EPERM
    assert_eq!(call!(8, [64, 224, 480, 7, 0, 0]), 7); // getxattr follows symlink -> 7
    assert_eq!(call!(7, [3, 320, 352, 3, 0, 0]), -95); // system.* -> EOPNOTSUPP

    // Special files (fifo, chr, blk, unix socket) reject user.* set with EPERM and get with ENODATA.
    let chr_fd = call!(56, [cwd, 128, 0, 0, 0, 0]);
    assert!(chr_fd >= 3);
    let fifo_fd = call!(56, [cwd, 96, 0o4000, 0, 0, 0]); // O_RDONLY | O_NONBLOCK
    assert!(fifo_fd >= 3);
    let sock_fd = call!(198, [1, 1, 0, 0, 0, 0]); // socket(AF_UNIX, SOCK_STREAM, 0)
    assert!(sock_fd >= 3);
    // bind AF_UNIX socket to /tmp/xsock
    let mut sun = [0u8; 16];
    sun[0..2].copy_from_slice(&1u16.to_ne_bytes());
    sun[2..13].copy_from_slice(b"/tmp/xsock\0");
    HostUser::store(512, &sun).unwrap();
    assert_eq!(call!(200, [sock_fd as usize, 512, 13, 0, 0, 0]), 0);
    assert_eq!(call!(200, [sock_fd as usize, 512, 13, 0, 0, 0]), -22); // already bound -> EINVAL
    for special_fd in [fifo_fd, chr_fd, blk_fd, sock_fd] {
        assert_eq!(call!(7, [special_fd as usize, 224, 352, 3, 0, 0]), -1); // EPERM
        assert_eq!(call!(10, [special_fd as usize, 224, 544, 16, 0, 0]), -61); // ENODATA
        assert_eq!(call!(13, [special_fd as usize, 544, 16, 0, 0, 0]), 0); // flistxattr -> 0
    }

    // trusted.* and security.* permissions: root succeeds, unprivileged fails.
    assert_eq!(call!(7, [3, 256, 352, 3, 0, 0]), 0); // root set trusted.tk
    assert_eq!(call!(7, [3, 288, 352, 3, 0, 0]), 0); // root set security.sk
    let mut nonroot = linux_credentials::Credentials::ROOT;
    nonroot.uid.real = 1000;
    nonroot.uid.effective = 1000;
    nonroot.uid.fs = 1000;
    nonroot.gid.real = 1000;
    nonroot.gid.effective = 1000;
    nonroot.gid.fs = 1000;
    nonroot.effective = 0;
    files.credentials = nonroot;
    assert_eq!(call!(7, [3, 256, 352, 3, 0, 0]), -1); // non-root set trusted -> EPERM
    assert_eq!(call!(10, [3, 256, 544, 16, 0, 0]), -61); // non-root get trusted -> ENODATA
    assert_eq!(call!(7, [3, 288, 352, 3, 0, 0]), -1); // non-root set security -> EPERM
    assert_eq!(call!(10, [3, 288, 544, 16, 0, 0]), 3); // non-root get security -> ok
    assert_eq!(call!(7, [3, 224, 352, 3, 0, 0]), -13); // non-root write 0644 root file -> EACCES
    assert_eq!(call!(10, [3, 224, 544, 16, 0, 0]), 7); // non-root read 0644 root file -> ok
    // flistxattr as non-root omits trusted.tk.
    let list_len = call!(13, [3, 560, 128, 0, 0, 0]) as usize;
    USER.with_borrow(|m| {
        let s = &m[560..560 + list_len];
        assert!(s.windows(12).any(|w| w == b"user.testkey"));
        assert!(s.windows(11).any(|w| w == b"security.sk"));
        assert!(!s.windows(10).any(|w| w == b"trusted.tk"));
    });
    files.credentials = linux_credentials::Credentials::ROOT;

    // Unlink both names while fd 3 is open: fgetxattr continues to work on the live file object.
    assert_eq!(call!(35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 32, 0, 0, 0, 0]), 0);
    assert_eq!(call!(10, [3, 224, 544, 16, 0, 0]), 7);

    for fd in [3, fifo_fd, chr_fd, blk_fd, sock_fd] {
        assert_eq!(call!(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
    }
}

#[test]
fn stage4_dnotify_registration_events_and_lifecycle() {
    use vfs::User;
    const F_SETSIG: usize = 10;
    const F_NOTIFY: usize = 1026;
    const DN_ACCESS: usize = 0x1;
    const DN_MODIFY: usize = 0x2;
    const DN_CREATE: usize = 0x4;
    const DN_DELETE: usize = 0x8;
    const DN_RENAME: usize = 0x10;
    const DN_ATTRIB: usize = 0x20;
    const DN_MULTISHOT: usize = 0x8000_0000;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files
        .start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }

    HostUser::store(0, b"/tmp/dn_parent\0").unwrap();
    HostUser::store(32, b"/tmp/dn_parent/sub\0").unwrap();
    HostUser::store(64, b"/tmp/dn_parent/f1\0").unwrap();
    HostUser::store(96, b"/tmp/dn_parent/f2\0").unwrap();
    HostUser::store(128, b"/tmp/dn_parent/sub/f2\0").unwrap();
    HostUser::store(160, b"/tmp/dn_parent/sub2\0").unwrap();
    HostUser::store(192, b"hello").unwrap();

    assert_eq!(call!(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    assert_eq!(call!(34, [cwd, 32, 0o755, 0, 0, 0]), 0);

    // Non-directory fails with ENOTDIR (-20); invalid mask fails with EINVAL (-22).
    let file_fd = call!(56, [cwd, 64, 0o102, 0o644, 0, 0]);
    assert!(file_fd >= 3);
    assert_eq!(
        call!(25, [file_fd as usize, F_NOTIFY, DN_CREATE, 0, 0, 0]),
        -20
    );
    assert_eq!(call!(57, [file_fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 64, 0, 0, 0, 0]), 0);

    let pfd = call!(56, [cwd, 0, 0o200000, 0, 0, 0]) as usize;
    let sfd = call!(56, [cwd, 32, 0o200000, 0, 0, 0]) as usize;
    assert_eq!(call!(25, [pfd, F_NOTIFY, 0x4000, 0, 0, 0]), -22);
    assert_eq!(call!(25, [pfd, F_SETSIG, 35, 0, 0, 0]), 0);
    assert_eq!(call!(25, [sfd, F_SETSIG, 35, 0, 0, 0]), 0);

    // 1. One-shot DN_CREATE and mask accumulation (DN_CREATE | DN_MODIFY).
    assert_eq!(call!(25, [pfd, F_NOTIFY, DN_CREATE, 0, 0, 0]), 0);
    assert_eq!(call!(25, [pfd, F_NOTIFY, DN_MODIFY, 0, 0, 0]), 0);
    let ffd = call!(56, [cwd, 64, 0o102, 0o644, 0, 0]) as usize;
    let sig = files.take_pending_signal().expect("DN_CREATE signal");
    assert_eq!(sig.signo, 35);
    assert_eq!(sig.si_fd, Some(pfd as i32));
    // One-shot watch removed: subsequent write produces no signal.
    assert_eq!(call!(64, [ffd, 192, 5, 0, 0, 0]), 5);
    assert!(files.take_pending_signal().is_none());

    // 2. DN_MULTISHOT on DN_MODIFY | DN_ACCESS | DN_ATTRIB.
    assert_eq!(
        call!(
            25,
            [
                pfd,
                F_NOTIFY,
                DN_ACCESS | DN_MODIFY | DN_ATTRIB | DN_MULTISHOT,
                0,
                0,
                0
            ]
        ),
        0
    );
    for op in 63..=70 {
        let ptr = if op % 2 == 0 { 192 } else { 224 };
        assert_eq!(
            files.resident_ram::<ResidentUser>(op, [ffd, ptr, 5, 1, 0, 0], || panic!("watched fd")),
            Ok(None)
        );
    }
    assert!(files.take_pending_signal().is_none());
    assert_eq!(call!(64, [ffd, 192, 5, 0, 0, 0]), 5);
    assert_eq!(files.take_pending_signal().unwrap().si_fd, Some(pfd as i32));
    assert_eq!(call!(62, [ffd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(63, [ffd, 224, 5, 0, 0, 0]), 5);
    assert_eq!(files.take_pending_signal().unwrap().si_fd, Some(pfd as i32));
    assert_eq!(call!(57, [ffd, 0, 0, 0, 0, 0]), 0);

    // 3. DN_ATTRIB on subdir notifies BOTH parent and subdir (fcntl38).
    assert_eq!(call!(25, [pfd, F_NOTIFY, 0, 0, 0, 0]), 0); // cancel
    assert_eq!(
        call!(25, [pfd, F_NOTIFY, DN_ATTRIB | DN_MULTISHOT, 0, 0, 0]),
        0
    );
    assert_eq!(
        call!(25, [sfd, F_NOTIFY, DN_ATTRIB | DN_MULTISHOT, 0, 0, 0]),
        0
    );
    assert_eq!(call!(53, [cwd, 32, 0o700, 0, 0, 0]), 0); // fchmodat /tmp/dn_parent/sub
    let s1 = files.take_pending_signal().expect("first DN_ATTRIB");
    let s2 = files.take_pending_signal().expect("second DN_ATTRIB");
    let fds = [s1.si_fd.unwrap(), s2.si_fd.unwrap()];
    assert!(fds.contains(&(pfd as i32)) && fds.contains(&(sfd as i32)));
    assert!(files.take_pending_signal().is_none());

    // 4. DN_RENAME: cross-dir move does NOT fire DN_RENAME; same-dir rename fires DN_RENAME on parent (fcntl39).
    assert_eq!(call!(25, [pfd, F_NOTIFY, 0, 0, 0, 0]), 0);
    assert_eq!(call!(25, [sfd, F_NOTIFY, 0, 0, 0, 0]), 0);
    assert_eq!(
        call!(25, [pfd, F_NOTIFY, DN_RENAME | DN_MULTISHOT, 0, 0, 0]),
        0
    );
    assert_eq!(
        call!(25, [sfd, F_NOTIFY, DN_RENAME | DN_MULTISHOT, 0, 0, 0]),
        0
    );
    // Same-dir rename f1 -> f2 fires DN_RENAME on parent.
    assert_eq!(call!(38, [cwd, 64, cwd, 96, 0, 0]), 0);
    assert_eq!(files.take_pending_signal().unwrap().si_fd, Some(pfd as i32));
    // Cross-dir rename f2 -> sub/f2 must NOT fire DN_RENAME on either parent or subdir.
    assert_eq!(call!(38, [cwd, 96, cwd, 128, 0, 0]), 0);
    assert!(files.take_pending_signal().is_none());
    // Rename subdir itself: sub -> sub2 fires DN_RENAME on parent only.
    assert_eq!(call!(38, [cwd, 32, cwd, 160, 0, 0]), 0);
    assert_eq!(files.take_pending_signal().unwrap().si_fd, Some(pfd as i32));
    assert!(files.take_pending_signal().is_none());

    // Cross-dir move fires DN_DELETE on src dir and DN_CREATE on dst dir.
    assert_eq!(call!(25, [pfd, F_NOTIFY, 0, 0, 0, 0]), 0);
    assert_eq!(call!(25, [sfd, F_NOTIFY, 0, 0, 0, 0]), 0);
    assert_eq!(call!(25, [pfd, F_NOTIFY, DN_CREATE, 0, 0, 0]), 0);
    assert_eq!(call!(25, [sfd, F_NOTIFY, DN_DELETE, 0, 0, 0]), 0);
    HostUser::store(256, b"/tmp/dn_parent/sub2/f2\0").unwrap();
    assert_eq!(call!(38, [cwd, 256, cwd, 96, 0, 0]), 0);
    let m1 = files.take_pending_signal().unwrap().si_fd.unwrap();
    let m2 = files.take_pending_signal().unwrap().si_fd.unwrap();
    assert!([m1, m2].contains(&(sfd as i32)) && [m1, m2].contains(&(pfd as i32)));

    // Closing fd cancels dnotify watch.
    assert_eq!(
        call!(25, [pfd, F_NOTIFY, DN_DELETE | DN_MULTISHOT, 0, 0, 0]),
        0
    );
    assert_eq!(call!(57, [pfd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(35, [cwd, 96, 0, 0, 0, 0]), 0);
    assert!(files.take_pending_signal().is_none());
    assert_eq!(call!(57, [sfd, 0, 0, 0, 0, 0]), 0);
}

#[test]
fn stage4_access_path_resolution_and_opath_semantics() {
    use vfs::User;
    const O_PATH: usize = 0o10000000;
    const O_NOFOLLOW: usize = 0o400000;
    const AT_SYMLINK_NOFOLLOW: usize = 0x100;
    const AT_EACCESS: usize = 0x200;
    const AT_EMPTY_PATH: usize = 0x1000;
    const FS_IOC_SETFLAGS: usize = 0x4008_6602;
    const FS_IMMUTABLE_FL: u32 = 0x10;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files
        .start_rv_case(&mut fs, ext4::ROOT, None, || None, None, None)
        .unwrap();
    files.select_process(10).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($nr:expr,$args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $nr, $args)
        };
    }

    HostUser::store(0, b"/tmp/s3dir\0").unwrap();
    HostUser::store(32, b"/tmp/s3dir/file644\0").unwrap();
    HostUser::store(64, b"/tmp/s3dir/file755\0").unwrap();
    HostUser::store(96, b"/tmp/s3dir/sym\0").unwrap();
    HostUser::store(128, b"/tmp/s3dir/immut\0").unwrap();
    HostUser::store(160, b"\0").unwrap();

    assert_eq!(call!(34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    let fd644 = call!(56, [cwd, 32, 0o102, 0o644, 0, 0]) as usize;
    let fd755 = call!(56, [cwd, 64, 0o102, 0o755, 0, 0]) as usize;
    assert_eq!(call!(36, [64, cwd, 96, 0, 0, 0]), 0);
    let fdimm = call!(56, [cwd, 128, 0o102, 0o644, 0, 0]) as usize;
    HostUser::store(200, &FS_IMMUTABLE_FL.to_le_bytes()).unwrap();
    assert_eq!(call!(29, [fdimm, FS_IOC_SETFLAGS, 200, 0, 0, 0]), 0);

    // Root X_OK fails on 0644 regular file (no exec bits), succeeds on 0755 and directory.
    assert_eq!(call!(48, [cwd, 32, 1, 0, 0, 0]), -13); // EACCES
    assert_eq!(call!(48, [cwd, 64, 1, 0, 0, 0]), 0);
    assert_eq!(call!(48, [cwd, 0, 1, 0, 0, 0]), 0);
    // W_OK on immutable file fails with EACCES (-13) even as root.
    assert_eq!(call!(48, [cwd, 128, 2, 0, 0, 0]), -13);
    HostUser::store(200, &0u32.to_le_bytes()).unwrap();
    assert_eq!(call!(29, [fdimm, FS_IOC_SETFLAGS, 200, 0, 0, 0]), 0);
    assert_eq!(call!(48, [cwd, 128, 2, 0, 0, 0]), 0);

    // AT_EACCESS vs real UID/GID + supplementary group check.
    let mut mixed = linux_credentials::Credentials::ROOT;
    mixed.uid.real = 1000;
    mixed.uid.effective = 0;
    mixed.uid.fs = 0;
    mixed.gid.real = 1000;
    mixed.gid.effective = 0;
    mixed.gid.fs = 0;
    files.credentials = mixed;
    assert_eq!(call!(439, [cwd, 32, 2, 0, 0, 0]), -13); // real uid 1000 cannot write 0644 root file
    assert_eq!(call!(439, [cwd, 32, 2, AT_EACCESS, 0, 0]), 0); // effective uid 0 can write
    files.credentials = linux_credentials::Credentials::ROOT;

    // O_PATH | O_NOFOLLOW on symlink: readlinkat("", ...) and fstatat("", AT_EMPTY_PATH) allowed;
    // read, ioctl, fcntl(F_SETFL/F_SETOWN/F_SETLEASE/F_NOTIFY), fchmod rejected with EBADF (-9).
    let opath = call!(56, [cwd, 96, O_PATH | O_NOFOLLOW, 0, 0, 0]) as usize;
    assert!(opath >= 3);
    let n = call!(78, [opath, 160, 256, 128, 0, 0]);
    assert_eq!(n, 18);
    USER.with_borrow(|m| assert_eq!(&m[256..274], b"/tmp/s3dir/file755"));
    assert_eq!(call!(79, [opath, 160, 400, AT_EMPTY_PATH, 0, 0]), 0);
    assert_eq!(call!(63, [opath, 256, 4, 0, 0, 0]), -9); // read -> EBADF
    assert_eq!(call!(29, [opath, 0x541b, 256, 0, 0, 0]), -9); // ioctl -> EBADF
    assert_eq!(call!(25, [opath, 4, 0, 0, 0, 0]), -9); // F_SETFL -> EBADF
    assert_eq!(call!(25, [opath, 8, 10, 0, 0, 0]), -9); // F_SETOWN -> EBADF
    assert_eq!(call!(25, [opath, 1024, 0, 0, 0, 0]), -9); // F_SETLEASE -> EBADF
    assert_eq!(call!(25, [opath, 1026, 1, 0, 0, 0]), -9); // F_NOTIFY -> EBADF
    assert_eq!(call!(52, [opath, 0o600, 0, 0, 0, 0]), -9); // fchmod -> EBADF
    assert_eq!(call!(439, [cwd, 96, 0, AT_SYMLINK_NOFOLLOW, 0, 0]), 0);

    for fd in [fd644, fd755, fdimm, opath] {
        assert_eq!(call!(57, [fd, 0, 0, 0, 0, 0]), 0);
    }
}

#[test]
fn stage4a_ext2_format_recognition_and_readonly_access() {
    use std::process::Command;
    let dir = std::path::Path::new("build/c-stage4/ext2-4a");
    std::fs::create_dir_all(dir).unwrap();

    // Prepare host payload files: small file and indirect multi-block file (80 KiB).
    let small_path = dir.join("hello.txt");
    let big_path = dir.join("big.bin");
    let small_data = b"hello real ext2 filesystem!\n";
    let mut big_data = vec![0u8; 80 * 1024];
    for (i, b) in big_data.iter_mut().enumerate() {
        *b = ((i * 131 + 17) & 0xff) as u8;
    }
    std::fs::write(&small_path, small_data).unwrap();
    std::fs::write(&big_path, &big_data).unwrap();
    let long_target = "a/".repeat(40) + "end_of_slow_symlink";
    assert!(long_target.len() > 60);

    for bsz in [1024u32, 2048u32, 4096u32] {
        let img_path = dir.join(format!("ext2_{bsz}.img"));
        let _ = std::fs::remove_file(&img_path);
        let status = Command::new("/usr/sbin/mke2fs")
            .args(["-t", "ext2", "-b", &bsz.to_string(), "-F", "-q"])
            .arg(&img_path)
            .arg("4M")
            .status()
            .expect("mke2fs available");
        assert!(status.success(), "mke2fs failed for bsz={bsz}");

        let script = format!(
            "write {} /hello.txt\nmkdir /sub\nwrite {} /sub/big.bin\nsymlink /fast_sym /hello.txt\nsymlink /slow_sym {}\n",
            small_path.display(),
            big_path.display(),
            long_target
        );
        let script_path = dir.join(format!("populate_{bsz}.cmd"));
        std::fs::write(&script_path, script).unwrap();
        let status = Command::new("/usr/sbin/debugfs")
            .args(["-w", "-f"])
            .arg(&script_path)
            .arg(&img_path)
            .output()
            .expect("debugfs available");
        assert!(
            status.status.success(),
            "debugfs failed: {}",
            String::from_utf8_lossy(&status.stderr)
        );

        let bytes = std::fs::read(&img_path).unwrap();
        let mut img = Image(bytes);
        let part = ext4::Partition::whole(img.size_bytes());
        let mut mount = vfs::ext2::Mount::EMPTY;
        mount.open(part, &mut img, true).expect("open valid ext2");
        assert_eq!(mount.superblock().unwrap().block_size, bsz);

        // List root directory
        let mut names = Vec::new();
        mount
            .directory(
                &mut img,
                vfs::ext2::ROOT,
                0,
                ext4::ROOT,
                |_ino, _dt, name, _next| {
                    names.push(name.to_vec());
                    true
                },
            )
            .unwrap();
        assert!(names.contains(&b".".to_vec()));
        assert!(names.contains(&b"..".to_vec()));
        assert!(names.contains(&b"hello.txt".to_vec()));
        assert!(names.contains(&b"sub".to_vec()));
        assert!(names.contains(&b"fast_sym".to_vec()));
        assert!(names.contains(&b"slow_sym".to_vec()));

        // Read small file
        let hello = mount.resolve_path(&mut img, "/hello.txt").unwrap();
        assert_eq!(hello.size, small_data.len() as u64);
        let mut out = vec![0u8; small_data.len()];
        assert_eq!(
            mount.read_file(&mut img, hello.inode, 0, &mut out).unwrap(),
            small_data.len()
        );
        assert_eq!(&out, small_data);

        // Read indirect multi-block file
        let big = mount.resolve_path(&mut img, "/sub/big.bin").unwrap();
        assert_eq!(big.size, big_data.len() as u64);
        let mut big_out = vec![0u8; big_data.len()];
        assert_eq!(
            mount
                .read_file(&mut img, big.inode, 0, &mut big_out)
                .unwrap(),
            big_data.len()
        );
        assert_eq!(big_out, big_data);

        // Read fast & slow symlinks
        let fast = mount.resolve_path(&mut img, "/fast_sym").unwrap();
        let mut link_buf = [0u8; 256];
        let n = mount
            .read_link(&mut img, fast.inode, &mut link_buf)
            .unwrap();
        assert_eq!(&link_buf[..n], b"/hello.txt");

        let slow = mount.resolve_path(&mut img, "/slow_sym").unwrap();
        let n = mount
            .read_link(&mut img, slow.inode, &mut link_buf)
            .unwrap();
        assert_eq!(&link_buf[..n], long_target.as_bytes());

        // Statfs sanity
        let st = mount.statfs().unwrap();
        assert_eq!(st.block_size, u64::from(bsz));
        assert!(st.blocks > 0 && st.free_blocks > 0 && st.inodes > 0 && st.free_inodes > 0);
    }

    // Reject EXT4 image with extents/journal when opening as ext2.
    let ext4_img_path = dir.join("reject_ext4.img");
    let _ = std::fs::remove_file(&ext4_img_path);
    assert!(
        Command::new("/usr/sbin/mke2fs")
            .args(["-t", "ext4", "-F", "-q"])
            .arg(&ext4_img_path)
            .arg("4M")
            .status()
            .unwrap()
            .success()
    );
    let mut ext4_img = Image(std::fs::read(&ext4_img_path).unwrap());
    let mut bad_mount = vfs::ext2::Mount::EMPTY;
    assert_eq!(
        bad_mount.open(
            ext4::Partition::whole(ext4_img.size_bytes()),
            &mut ext4_img,
            true
        ),
        Err(-22)
    );
}

// 重新挂载用来验证变更已写回镜像。再让 e2fsck 独立检查元数据，
// 避免同一套读写实现对磁盘布局的相同误解掩盖错误。
#[test]
fn stage4b_ext2_writable_files_truncate_remount_and_e2fsck() {
    use std::process::Command;
    let dir = std::path::Path::new("build/c-stage4/ext2-4b");
    std::fs::create_dir_all(dir).unwrap();

    for bsz in [1024u32, 4096u32] {
        let img_path = dir.join(format!("rw_{bsz}.img"));
        let _ = std::fs::remove_file(&img_path);
        assert!(
            Command::new("/usr/sbin/mke2fs")
                .args(["-t", "ext2", "-b", &bsz.to_string(), "-F", "-q"])
                .arg(&img_path)
                .arg("4M")
                .status()
                .unwrap()
                .success()
        );

        let mut disk = BlockImage(std::fs::read(&img_path).unwrap());
        let part = ext4::Partition::whole(disk.size_bytes());
        let mut mount = vfs::ext2::Mount::EMPTY;
        mount.open(part, &mut disk, true).unwrap();
        let initial_free = mount.statfs().unwrap().free_blocks;

        // 1. Create and write a multi-block file spanning direct + single-indirect blocks (76 KiB).
        let big_ino = mount
            .create_file(
                &mut disk,
                vfs::ext2::ROOT,
                b"big.dat",
                0o644,
                0,
                0,
                1_700_000_000,
            )
            .unwrap();
        let mut pattern = vec![0u8; 76 * 1024];
        for (i, b) in pattern.iter_mut().enumerate() {
            *b = ((i * 73 + 29) & 0xff) as u8;
        }
        assert_eq!(
            mount
                .write_file(&mut disk, big_ino, 0, &pattern, 1_700_000_001)
                .unwrap(),
            pattern.len()
        );
        // Overwrite a middle slice across a block boundary.
        let patch = b"OVERWRITE-PATCH-ACROSS-BOUNDARY!";
        assert_eq!(
            mount
                .write_file(&mut disk, big_ino, 4080, patch, 1_700_000_002)
                .unwrap(),
            patch.len()
        );
        pattern[4080..4080 + patch.len()].copy_from_slice(patch);

        // 2. Create a sparse file with a hole, verify zeros in hole.
        let sparse_ino = mount
            .create_file(
                &mut disk,
                vfs::ext2::ROOT,
                b"sparse.dat",
                0o644,
                0,
                0,
                1_700_000_003,
            )
            .unwrap();
        assert_eq!(
            mount
                .write_file(&mut disk, sparse_ino, 32768, b"TAIL", 1_700_000_004)
                .unwrap(),
            4
        );
        let mut hole_buf = vec![0xffu8; 64];
        assert_eq!(
            mount
                .read_file(&mut disk, sparse_ino, 16384, &mut hole_buf)
                .unwrap(),
            64
        );
        assert!(hole_buf.iter().all(|&b| b == 0));

        // 3. Create a file, grow into indirect blocks, then truncate down and check blocks freed.
        let trunc_ino = mount
            .create_file(
                &mut disk,
                vfs::ext2::ROOT,
                b"trunc.dat",
                0o644,
                0,
                0,
                1_700_000_005,
            )
            .unwrap();
        let before_trunc_free = mount.statfs().unwrap().free_blocks;
        let junk = vec![0x5au8; 64 * 1024];
        assert_eq!(
            mount
                .write_file(&mut disk, trunc_ino, 0, &junk, 1_700_000_006)
                .unwrap(),
            junk.len()
        );
        assert!(mount.statfs().unwrap().free_blocks < before_trunc_free);
        mount
            .truncate(&mut disk, trunc_ino, 500, 1_700_000_007)
            .unwrap();
        // Truncate to 0 releases all data + indirect blocks cleanly.
        mount
            .truncate(&mut disk, trunc_ino, 0, 1_700_000_008)
            .unwrap();
        assert_eq!(mount.statfs().unwrap().free_blocks, before_trunc_free);
        assert!(mount.statfs().unwrap().free_blocks < initial_free);
        assert_eq!(
            mount
                .write_file(&mut disk, trunc_ino, 0, b"after-trunc", 1_700_000_009)
                .unwrap(),
            11
        );

        mount.sync(&mut disk, Some(1_700_000_010)).unwrap();
        mount.reset();

        // 4. Remount fresh and verify persisted data.
        let mut remount = vfs::ext2::Mount::EMPTY;
        remount.open(part, &mut disk, false).unwrap();
        let m_big = remount.resolve_path(&mut disk, "/big.dat").unwrap();
        assert_eq!(m_big.size, pattern.len() as u64);
        let mut read_back = vec![0u8; pattern.len()];
        assert_eq!(
            remount
                .read_file(&mut disk, m_big.inode, 0, &mut read_back)
                .unwrap(),
            pattern.len()
        );
        assert_eq!(read_back, pattern);

        let m_sparse = remount.resolve_path(&mut disk, "/sparse.dat").unwrap();
        assert_eq!(m_sparse.size, 32772);
        let mut tail = [0u8; 4];
        assert_eq!(
            remount
                .read_file(&mut disk, m_sparse.inode, 32768, &mut tail)
                .unwrap(),
            4
        );
        assert_eq!(&tail, b"TAIL");

        // 5. Write image to host file, verify host debugfs reads match AND e2fsck -n -f returns 0!
        std::fs::write(&img_path, &disk.0).unwrap();
        let cat_big = Command::new("/usr/sbin/debugfs")
            .args(["-R", "cat /big.dat"])
            .arg(&img_path)
            .output()
            .unwrap();
        assert!(cat_big.status.success());
        assert_eq!(cat_big.stdout, pattern);

        let cat_trunc = Command::new("/usr/sbin/debugfs")
            .args(["-R", "cat /trunc.dat"])
            .arg(&img_path)
            .output()
            .unwrap();
        assert!(cat_trunc.status.success());
        assert_eq!(cat_trunc.stdout, b"after-trunc");

        let fsck = Command::new("/usr/sbin/e2fsck")
            .args(["-n", "-f"])
            .arg(&img_path)
            .output()
            .unwrap();
        assert!(
            fsck.status.success(),
            "e2fsck -n -f failed for bsz={bsz}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
    }
}

#[test]
fn stage4c_ext2_dirs_links_rename_mknod_xattr_and_e2fsck() {
    use std::process::Command;
    let dir = std::path::Path::new("build/c-stage4/ext2-4c");
    std::fs::create_dir_all(dir).unwrap();
    let img_path = dir.join("ops_4096.img");
    let _ = std::fs::remove_file(&img_path);
    assert!(
        Command::new("/usr/sbin/mke2fs")
            .args(["-t", "ext2", "-b", "4096", "-F", "-q"])
            .arg(&img_path)
            .arg("4M")
            .status()
            .unwrap()
            .success()
    );

    let mut disk = BlockImage(std::fs::read(&img_path).unwrap());
    let part = ext4::Partition::whole(disk.size_bytes());
    let mut mount = vfs::ext2::Mount::EMPTY;
    mount.open(part, &mut disk, true).unwrap();
    let now = 1_700_001_000i64;

    // 1. mkdir, nested dirs, rmdir non-empty rejection, link count maintenance.
    let d1 = mount
        .mkdir(&mut disk, vfs::ext2::ROOT, b"d1", 0o755, 0, 0, now)
        .unwrap();
    let d2 = mount
        .mkdir(&mut disk, vfs::ext2::ROOT, b"d2", 0o755, 0, 0, now)
        .unwrap();
    let sub = mount
        .mkdir(&mut disk, d1, b"sub", 0o755, 0, 0, now)
        .unwrap();
    assert_eq!(
        mount.rmdir(&mut disk, vfs::ext2::ROOT, b"d1", now),
        Err(-39)
    ); // ENOTEMPTY

    // 2. Hard links, unlink while still linked, orphan unlink + deferred reclaim.
    let f1 = mount
        .create_file(&mut disk, d1, b"f1", 0o644, 1000, 1000, now)
        .unwrap();
    mount
        .write_file(&mut disk, f1, 0, b"ext2-hardlink-data", now)
        .unwrap();
    mount.link(&mut disk, f1, d2, b"f1_hl", now).unwrap();
    assert_eq!(mount.metadata(&mut disk, f1).unwrap().links, 2);
    let (u_ino, zero) = mount.unlink(&mut disk, d1, b"f1", now).unwrap();
    assert_eq!(u_ino, f1);
    assert!(!zero);
    assert_eq!(mount.metadata(&mut disk, f1).unwrap().links, 1);

    // Orphan file: unlink leaves links=0, still readable until reclaim_inode.
    let orphan = mount
        .create_file(&mut disk, d1, b"orphan", 0o600, 0, 0, now)
        .unwrap();
    mount
        .write_file(&mut disk, orphan, 0, b"still-open", now)
        .unwrap();
    let (o_ino, o_zero) = mount.unlink(&mut disk, d1, b"orphan", now).unwrap();
    assert_eq!(o_ino, orphan);
    assert!(o_zero);
    let mut buf = [0u8; 10];
    assert_eq!(mount.read_file(&mut disk, orphan, 0, &mut buf).unwrap(), 10);
    assert_eq!(&buf, b"still-open");
    mount.reclaim_inode(&mut disk, orphan, now).unwrap();

    // 3. Fast & slow symlinks, mknod (FIFO + char 1:3 + block 1:3).
    let fsym = mount
        .symlink(&mut disk, d1, b"fsym", b"../d2/f1_hl", 0, 0, now)
        .unwrap();
    let long_target = "seg/".repeat(25) + "tail";
    let ssym = mount
        .symlink(&mut disk, d1, b"ssym", long_target.as_bytes(), 0, 0, now)
        .unwrap();
    let mut lbuf = [0u8; 256];
    let n1 = mount.read_link(&mut disk, fsym, &mut lbuf).unwrap();
    assert_eq!(&lbuf[..n1], b"../d2/f1_hl");
    let n2 = mount.read_link(&mut disk, ssym, &mut lbuf).unwrap();
    assert_eq!(&lbuf[..n2], long_target.as_bytes());
    let chr = mount
        .mknod(
            &mut disk,
            d1,
            b"null_node",
            0o020666,
            (1 << 8) | 3,
            0,
            0,
            now,
        )
        .unwrap();
    assert_eq!(mount.metadata(&mut disk, chr).unwrap().rdev, (1 << 8) | 3);
    let fifo = mount
        .mknod(&mut disk, d1, b"fifo_node", 0o010644, 0, 0, 0, now)
        .unwrap();
    assert_eq!(
        mount.metadata(&mut disk, fifo).unwrap().mode & 0o170000,
        0o010000
    );

    // 4. Same-dir & cross-dir rename (file + directory, cycle rejection, replacing empty dir).
    let sub_child = mount
        .mkdir(&mut disk, sub, b"inner", 0o755, 0, 0, now)
        .unwrap();
    assert_eq!(
        mount.rename(&mut disk, d1, b"sub", sub_child, b"loop", false, now),
        Err(-22)
    ); // EINVAL
    assert!(
        mount
            .rename(&mut disk, d1, b"sub", d2, b"moved_sub", false, now)
            .unwrap()
            .is_none()
    );
    assert_eq!(mount.lookup(&mut disk, sub, b"..").unwrap().inode, d2);
    // Remove inner and moved_sub via rmdir + reclaim.
    let (r1, z1) = mount.rmdir(&mut disk, sub, b"inner", now).unwrap();
    assert!(z1);
    mount.reclaim_inode(&mut disk, r1, now).unwrap();
    let (r2, z2) = mount.rmdir(&mut disk, d2, b"moved_sub", now).unwrap();
    assert!(z2);
    mount.reclaim_inode(&mut disk, r2, now).unwrap();

    // 5. chmod, chown, set_times, on-disk xattr (user.* + trusted.*).
    mount.chmod(&mut disk, f1, 0o750, now + 1).unwrap();
    mount.chown(&mut disk, f1, 1001, 1002, now + 2).unwrap();
    mount
        .set_times(&mut disk, f1, Some(now + 10), Some(now + 20), now + 20)
        .unwrap();
    let meta = mount.metadata(&mut disk, f1).unwrap();
    assert_eq!(meta.mode & 0o7777, 0o750);
    assert_eq!((meta.uid, meta.gid), (1001, 1002));
    assert_eq!(meta.mtime.0, now + 20);

    mount
        .set_xattr(&mut disk, f1, b"user.k1", b"v1", true, false, now + 3)
        .unwrap();
    mount
        .set_xattr(
            &mut disk,
            f1,
            b"trusted.overlay.opaque",
            b"y",
            true,
            false,
            now + 4,
        )
        .unwrap();
    assert_eq!(mount.get_xattr(&mut disk, f1, b"user.k1").unwrap(), b"v1");
    assert_eq!(
        mount
            .get_xattr(&mut disk, f1, b"trusted.overlay.opaque")
            .unwrap(),
        b"y"
    );
    let total = mount.list_xattr(&mut disk, f1, |_| true, None).unwrap();
    let mut ldata = vec![0u8; total];
    assert_eq!(
        mount
            .list_xattr(&mut disk, f1, |_| true, Some(&mut ldata))
            .unwrap(),
        total
    );
    assert!(ldata.windows(7).any(|w| w == b"user.k1"));

    mount.sync(&mut disk, Some(now + 30)).unwrap();
    mount.reset();

    // 6. Remount and verify persistence + e2fsck -n -f == 0!
    let mut remount = vfs::ext2::Mount::EMPTY;
    remount.open(part, &mut disk, false).unwrap();
    let rf1 = remount.resolve_path(&mut disk, "/d2/f1_hl").unwrap();
    assert_eq!(
        remount.get_xattr(&mut disk, rf1.inode, b"user.k1").unwrap(),
        b"v1"
    );
    assert_eq!(
        remount
            .get_xattr(&mut disk, rf1.inode, b"trusted.overlay.opaque")
            .unwrap(),
        b"y"
    );

    std::fs::write(&img_path, &disk.0).unwrap();
    let fsck = Command::new("/usr/sbin/e2fsck")
        .args(["-n", "-f"])
        .arg(&img_path)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "e2fsck -n -f failed after 4C ops:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fsck.stdout),
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn stage4d_ext2_mount_vfs_syscalls_and_e2fsck() {
    use std::process::Command;
    use vfs::User;

    let tmp_dir = std::path::PathBuf::from("build/c-stage4/ext2-4d");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let img_path = tmp_dir.join("vfs4d.img");
    let _ = std::fs::remove_file(&img_path);
    assert!(
        Command::new("/usr/sbin/mke2fs")
            .args(["-q", "-F", "-t", "ext2", "-b", "1024"])
            .arg(&img_path)
            .arg("2M")
            .status()
            .unwrap()
            .success()
    );
    let orig_bytes = std::fs::read(&img_path).unwrap();

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.attach_rtc(&mut fs, || Some([0; 36])).unwrap();
    files
        .start_case(&mut fs, ext4::ROOT, Some("stage4d_ext2"))
        .unwrap();
    files.select_process(2).unwrap();
    let cwd = (-100isize) as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };

    // Load the ext2 image into /dev/ram1 and mount it via VFS mount("ext2").
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    let rfd = call(&mut files, &mut fs, 56, [cwd, 0, 2, 0, 0, 0]);
    assert!(rfd >= 3, "open /dev/ram1 failed: {rfd}");
    let mut off = 0usize;
    while off < orig_bytes.len() {
        let chunk = (orig_bytes.len() - off).min(512);
        HostUser::store(256, &orig_bytes[off..off + chunk]).unwrap();
        assert_eq!(
            call(&mut files, &mut fs, 64, [rfd as usize, 256, chunk, 0, 0, 0]),
            chunk as isize
        );
        off += chunk;
    }
    assert_eq!(
        call(&mut files, &mut fs, 57, [rfd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // Create mountpoint /tmp/e2mnt and mount read-write.
    HostUser::store(0, b"/tmp/e2mnt\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    HostUser::store(32, b"/tmp/e2mnt\0").unwrap();
    HostUser::store(64, b"ext2\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 32, 64, 0, 0, 0]), 0);

    // Verify /proc/filesystems, /proc/self/mounts, /proc/self/mountinfo, statfs.
    let read_text = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, path: &[u8]| {
        HostUser::store(400, path).unwrap();
        let fd = call(files, fs, 56, [cwd, 400, 0, 0, 0, 0]);
        assert!(fd >= 3, "open {:?}: {fd}", core::str::from_utf8(path));
        let mut out = Vec::new();
        loop {
            let n = call(files, fs, 63, [fd as usize, 512, 512, 0, 0, 0]);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            let mut chunk = vec![0u8; n as usize];
            HostUser::load(512, &mut chunk).unwrap();
            out.extend_from_slice(&chunk);
        }
        assert_eq!(call(files, fs, 57, [fd as usize, 0, 0, 0, 0, 0]), 0);
        String::from_utf8(out).unwrap()
    };
    let fss = read_text(&mut files, &mut fs, b"/proc/filesystems\0");
    assert!(fss.contains("\text2\n"), "{fss}");
    let mounts = read_text(&mut files, &mut fs, b"/proc/self/mounts\0");
    assert!(mounts.contains("/dev/ram1 /tmp/e2mnt ext2 rw "), "{mounts}");
    let mountinfo = read_text(&mut files, &mut fs, b"/proc/self/mountinfo\0");
    assert!(
        mountinfo.contains(" /tmp/e2mnt rw - ext2 /dev/ram1 "),
        "{mountinfo}"
    );
    HostUser::store(0, b"/tmp/e2mnt\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 43, [0, 512, 0, 0, 0, 0]), 0);
    assert_eq!(user_word(512), 0xef53); // EXT2_SUPER_MAGIC
    assert_eq!(user_word(520), 1024); // f_bsize

    // mkdir, create file, cross-block write (18 KiB > 12 direct blocks), pread/pwrite, truncate.
    HostUser::store(0, b"/tmp/e2mnt/sub\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/e2mnt/sub/data.bin\0").unwrap();
    let fd = call(
        &mut files,
        &mut fs,
        56,
        [cwd, 0, 0x40 | 0x80 | 2, 0o644, 0, 0],
    );
    assert!(fd >= 3, "create file failed: {fd}");
    // O_EXCL rejects duplicate creation.
    assert_eq!(
        call(
            &mut files,
            &mut fs,
            56,
            [cwd, 0, 0x40 | 0x80 | 2, 0o644, 0, 0]
        ),
        -17
    );
    let mut pattern = [0u8; 512];
    for i in 0..36usize {
        pattern.fill((i as u8).wrapping_mul(7).wrapping_add(1));
        HostUser::store(256, &pattern).unwrap();
        assert_eq!(
            call(&mut files, &mut fs, 64, [fd as usize, 256, 512, 0, 0, 0]),
            512
        );
    }
    // Truncate down to 14000 bytes, verify size and readback.
    assert_eq!(
        call(&mut files, &mut fs, 46, [fd as usize, 14000, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        call(&mut files, &mut fs, 80, [fd as usize, 256, 0, 0, 0, 0]),
        0
    );
    assert_eq!(user_word(256 + 48), 14000);
    assert_eq!(
        call(
            &mut files,
            &mut fs,
            67,
            [fd as usize, 512, 16, 13 * 512, 0, 0]
        ),
        16
    );
    let mut rbuf = [0u8; 16];
    HostUser::load(512, &mut rbuf).unwrap();
    assert_eq!(rbuf, [(13u8).wrapping_mul(7).wrapping_add(1); 16]);
    assert_eq!(
        call(&mut files, &mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // Hard link, symlink, readlink, cross-fs EXDEV, rename, mknod, xattr.
    HostUser::store(0, b"/tmp/e2mnt/sub/data.bin\0").unwrap();
    HostUser::store(64, b"/tmp/e2mnt/hard.bin\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 37, [cwd, 0, cwd, 64, 0, 0]), 0);
    HostUser::store(128, b"/tmp/cross_link\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 37, [cwd, 0, cwd, 128, 0, 0]), -18); // EXDEV
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 0, cwd, 128, 0, 0]), -18); // EXDEV
    HostUser::store(128, b"sub/data.bin\0").unwrap();
    HostUser::store(160, b"/tmp/e2mnt/sym\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 36, [128, cwd, 160, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 78, [cwd, 160, 256, 64, 0, 0]), 12);
    HostUser::store(192, b"/tmp/e2mnt/moved.bin\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 38, [cwd, 64, cwd, 192, 0, 0]), 0);
    HostUser::store(224, b"/tmp/e2mnt/fifo\0").unwrap();
    assert_eq!(
        call(&mut files, &mut fs, 33, [cwd, 224, 0o010644, 0, 0, 0]),
        0
    );

    // xattr on ext2 via syscalls.
    HostUser::store(64, b"user.stage4d\0").unwrap();
    HostUser::store(96, b"hello-ext2").unwrap();
    assert_eq!(call(&mut files, &mut fs, 5, [192, 64, 96, 10, 1, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 8, [192, 64, 256, 32, 0, 0]), 10);
    let mut xbuf = [0u8; 10];
    HostUser::load(256, &mut xbuf).unwrap();
    assert_eq!(&xbuf, b"hello-ext2");

    // Unlink while open -> still readable, /proc/self/fd shows (deleted), last close reclaims.
    HostUser::store(0, b"/tmp/e2mnt/orphan.txt\0").unwrap();
    let ofd = call(&mut files, &mut fs, 56, [cwd, 0, 0x40 | 2, 0o600, 0, 0]);
    assert!(ofd >= 3);
    HostUser::store(64, b"ephemeral").unwrap();
    assert_eq!(
        call(&mut files, &mut fs, 64, [ofd as usize, 64, 9, 0, 0, 0]),
        9
    );
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        call(&mut files, &mut fs, 67, [ofd as usize, 256, 9, 0, 0, 0]),
        9
    );
    let fdlink = format!("/proc/self/fd/{ofd}\0");
    HostUser::store(64, fdlink.as_bytes()).unwrap();
    let n = call(&mut files, &mut fs, 78, [cwd, 64, 512, 128, 0, 0]);
    assert!(n > 0);
    let mut lstr = vec![0u8; n as usize];
    HostUser::load(512, &mut lstr).unwrap();
    assert_eq!(&lstr, b"/tmp/e2mnt/orphan.txt (deleted)");
    // Busy unmount fails with EBUSY while ofd is open.
    HostUser::store(32, b"/tmp/e2mnt\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [32, 0, 0, 0, 0, 0]), -16);
    assert_eq!(
        call(&mut files, &mut fs, 57, [ofd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // Clean unmount, then remount MS_RDONLY and verify persistence + write rejection.
    assert_eq!(call(&mut files, &mut fs, 39, [32, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    HostUser::store(32, b"/tmp/e2mnt\0").unwrap();
    HostUser::store(64, b"ext2\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 32, 64, 1, 0, 0]), 0); // MS_RDONLY
    HostUser::store(128, b"/tmp/e2mnt/ro_blocked\0").unwrap();
    assert_eq!(
        call(&mut files, &mut fs, 56, [cwd, 128, 0x40 | 2, 0o644, 0, 0]),
        -30
    ); // EROFS
    assert_eq!(
        call(&mut files, &mut fs, 33, [cwd, 128, 0o010644, 0, 0, 0]),
        -30
    ); // EROFS
    HostUser::store(192, b"/tmp/e2mnt/moved.bin\0").unwrap();
    HostUser::store(64, b"user.stage4d\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 8, [192, 64, 256, 32, 0, 0]), 10);
    assert_eq!(call(&mut files, &mut fs, 39, [32, 0, 0, 0, 0, 0]), 0);

    // Read back /dev/ram1 and verify e2fsck -n -f passes with 0 errors!
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    let rfd2 = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert!(rfd2 >= 3);
    let mut out_bytes = vec![0u8; orig_bytes.len()];
    let mut pos = 0usize;
    while pos < out_bytes.len() {
        let chunk = (out_bytes.len() - pos).min(512);
        assert_eq!(
            call(
                &mut files,
                &mut fs,
                63,
                [rfd2 as usize, 256, chunk, 0, 0, 0]
            ),
            chunk as isize
        );
        HostUser::load(256, &mut out_bytes[pos..pos + chunk]).unwrap();
        pos += chunk;
    }
    assert_eq!(
        call(&mut files, &mut fs, 57, [rfd2 as usize, 0, 0, 0, 0, 0]),
        0
    );

    std::fs::write(&img_path, &out_bytes).unwrap();
    let fsck = Command::new("/usr/sbin/e2fsck")
        .args(["-n", "-f"])
        .arg(&img_path)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "e2fsck -n -f failed after 4D VFS ops:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fsck.stdout),
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn stage4e_overlay_on_ext2_copyup_whiteout_inotify_and_e2fsck() {
    use std::process::Command;
    use vfs::User;

    let tmp_dir = std::path::PathBuf::from("build/c-stage4/ext2-4e");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let img_path = tmp_dir.join("ovl4e.img");
    let _ = std::fs::remove_file(&img_path);
    assert!(
        Command::new("/usr/sbin/mke2fs")
            .args(["-q", "-F", "-t", "ext2", "-b", "1024"])
            .arg(&img_path)
            .arg("2M")
            .status()
            .unwrap()
            .success()
    );
    let orig_bytes = std::fs::read(&img_path).unwrap();

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|error| error.into_inner());
    files.attach_rtc(&mut fs, || Some([0; 36])).unwrap();
    files
        .start_case(&mut fs, ext4::ROOT, Some("stage4e_ovl_ext2"))
        .unwrap();
    files.select_process(2).unwrap();
    let cwd = (-100isize) as usize;
    let call = |files: &mut vfs::FileState, fs: &mut Ext4<'_, _>, id, args| {
        files.syscall::<HostUser, _>(fs, id, args)
    };

    // Load ext2 into /dev/ram1 and mount on /tmp/e2.
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    let rfd = call(&mut files, &mut fs, 56, [cwd, 0, 2, 0, 0, 0]) as usize;
    let mut off = 0usize;
    while off < orig_bytes.len() {
        let chunk = (orig_bytes.len() - off).min(512);
        HostUser::store(256, &orig_bytes[off..off + chunk]).unwrap();
        assert_eq!(
            call(&mut files, &mut fs, 64, [rfd, 256, chunk, 0, 0, 0]),
            chunk as isize
        );
        off += chunk;
    }
    assert_eq!(call(&mut files, &mut fs, 57, [rfd, 0, 0, 0, 0, 0]), 0);

    for d in [b"/tmp/e2\0".as_slice(), b"/tmp/ram_work\0"] {
        HostUser::store(0, d).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    HostUser::store(0, b"/dev/ram1\0").unwrap();
    HostUser::store(32, b"/tmp/e2\0").unwrap();
    HostUser::store(64, b"ext2\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 32, 64, 0, 0, 0]), 0);

    for d in [
        b"/tmp/e2/lower\0".as_slice(),
        b"/tmp/e2/lower/sub\0",
        b"/tmp/e2/upper\0",
        b"/tmp/e2/work\0",
        b"/tmp/e2/ovl\0",
    ] {
        HostUser::store(0, d).unwrap();
        assert_eq!(call(&mut files, &mut fs, 34, [cwd, 0, 0o755, 0, 0, 0]), 0);
    }
    // Populate lower files on ext2.
    for (p, data) in [
        (
            b"/tmp/e2/lower/base.txt\0".as_slice(),
            b"LOWER_BASE".as_slice(),
        ),
        (b"/tmp/e2/lower/sub/f.txt\0", b"SUB_DATA"),
        (b"/tmp/e2/lower/rm_me.txt\0", b"DELETE_ME"),
    ] {
        HostUser::store(0, p).unwrap();
        let fd = call(&mut files, &mut fs, 56, [cwd, 0, 0x40 | 2, 0o644, 0, 0]) as usize;
        HostUser::store(64, data).unwrap();
        assert_eq!(
            call(&mut files, &mut fs, 64, [fd, 64, data.len(), 0, 0, 0]),
            data.len() as isize
        );
        assert_eq!(call(&mut files, &mut fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    }

    // Mismatched upperdir(ext2) + workdir(ram) MUST fail EINVAL (-22).
    HostUser::store(0, b"overlay\0").unwrap();
    HostUser::store(16, b"/tmp/e2/ovl\0").unwrap();
    HostUser::store(
        64,
        b"lowerdir=/tmp/e2/lower,upperdir=/tmp/e2/upper,workdir=/tmp/ram_work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), -22);

    // Mount overlay with lower/upper/work all on ext2!
    HostUser::store(
        64,
        b"lowerdir=/tmp/e2/lower,upperdir=/tmp/e2/upper,workdir=/tmp/e2/work\0",
    )
    .unwrap();
    assert_eq!(call(&mut files, &mut fs, 40, [0, 16, 0, 0, 64, 0]), 0);

    // Watch ovl/base.txt -> drop_caches=2 -> chmod copy-up -> write -> check events.
    let ifd = call(&mut files, &mut fs, 26, [0o4000, 0, 0, 0, 0, 0]) as usize;
    HostUser::store(160, b"/tmp/e2/ovl/base.txt\0").unwrap();
    let wd = call(&mut files, &mut fs, 27, [ifd, 160, 0x002e, 0, 0, 0]) as i32; // MODIFY|ATTRIB|CLOSE_WRITE|OPEN
    assert!(wd > 0);
    HostUser::store(0, b"/proc/sys/vm/drop_caches\0").unwrap();
    let dc = call(&mut files, &mut fs, 56, [cwd, 0, 1, 0, 0, 0]) as usize;
    HostUser::store(32, b"2\n").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [dc, 32, 2, 0, 0, 0]), 2);
    assert_eq!(call(&mut files, &mut fs, 57, [dc, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 53, [cwd, 160, 0o600, 0, 0, 0]), 0);
    let fd = call(&mut files, &mut fs, 56, [cwd, 160, 2, 0, 0, 0]) as usize;
    HostUser::store(200, b"UPPER").unwrap();
    assert_eq!(call(&mut files, &mut fs, 64, [fd, 200, 5, 0, 0, 0]), 5);
    assert_eq!(call(&mut files, &mut fs, 57, [fd, 0, 0, 0, 0, 0]), 0);
    assert!(call(&mut files, &mut fs, 63, [ifd, 512, 512, 0, 0, 0]) >= 64);
    assert_eq!(call(&mut files, &mut fs, 57, [ifd, 0, 0, 0, 0, 0]), 0);

    // Open rm_me.txt, unlink (creates ext2 whiteout), still readable via open fd, lower intact.
    HostUser::store(0, b"/tmp/e2/ovl/rm_me.txt\0").unwrap();
    let ufd = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(call(&mut files, &mut fs, 35, [cwd, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call(&mut files, &mut fs, 79, [cwd, 0, 256, 0, 0, 0]), -2); // ENOENT (whiteout)
    assert_eq!(call(&mut files, &mut fs, 63, [ufd, 256, 9, 0, 0, 0]), 9);
    let mut rbuf = [0u8; 9];
    HostUser::load(256, &mut rbuf).unwrap();
    assert_eq!(&rbuf, b"DELETE_ME");
    assert_eq!(call(&mut files, &mut fs, 57, [ufd, 0, 0, 0, 0, 0]), 0);

    // Unmount overlay then ext2, verify e2fsck -n -f == 0!
    HostUser::store(0, b"/tmp/e2/ovl\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);
    HostUser::store(0, b"/tmp/e2\0").unwrap();
    assert_eq!(call(&mut files, &mut fs, 39, [0, 0, 0, 0, 0, 0]), 0);

    HostUser::store(0, b"/dev/ram1\0").unwrap();
    let rfd2 = call(&mut files, &mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    let mut out_bytes = vec![0u8; orig_bytes.len()];
    let mut pos = 0usize;
    while pos < out_bytes.len() {
        let chunk = (out_bytes.len() - pos).min(512);
        assert_eq!(
            call(&mut files, &mut fs, 63, [rfd2, 256, chunk, 0, 0, 0]),
            chunk as isize
        );
        HostUser::load(256, &mut out_bytes[pos..pos + chunk]).unwrap();
        pos += chunk;
    }
    assert_eq!(call(&mut files, &mut fs, 57, [rfd2, 0, 0, 0, 0, 0]), 0);
    std::fs::write(&img_path, &out_bytes).unwrap();
    let fsck = Command::new("/usr/sbin/e2fsck")
        .args(["-n", "-f"])
        .arg(&img_path)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "e2fsck -n -f failed after 4E overlay-on-ext2 ops:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&fsck.stdout),
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn stage4_regular_seek_fast_path_and_edge_cases() {
    use vfs::User;
    stage4_case("seek_fast", |call| {
        let cwd = (-100isize) as usize;
        HostUser::store(0, b"/tmp/seek_test.bin\0").unwrap();
        let fd = call(56, [cwd, 0, 0x40 | 2, 0o644, 0, 0]) as usize;
        HostUser::store(64, b"0123456789").unwrap();
        assert_eq!(call(64, [fd, 64, 10, 0, 0, 0]), 10);

        // SEEK_SET, SEEK_CUR, SEEK_END on regular file.
        assert_eq!(call(62, [fd, 4, 0, 0, 0, 0]), 4);
        assert_eq!(call(62, [fd, 3, 1, 0, 0, 0]), 7);
        assert_eq!(call(62, [fd, -2isize as usize, 1, 0, 0, 0]), 5);
        assert_eq!(call(62, [fd, 0, 2, 0, 0, 0]), 10);

        // Negative result & i64::MAX overflow rejected with EINVAL (-22).
        assert_eq!(call(62, [fd, -1isize as usize, 0, 0, 0, 0]), -22);
        assert_eq!(call(62, [fd, -20isize as usize, 1, 0, 0, 0]), -22);
        assert_eq!(call(62, [fd, i64::MAX as usize, 1, 0, 0, 0]), -22);

        // Shared open file description offset via dup(23).
        let fd2 = call(23, [fd, 0, 0, 0, 0, 0]) as usize;
        assert_eq!(call(62, [fd2, 2, 0, 0, 0, 0]), 2);
        assert_eq!(call(62, [fd, 0, 1, 0, 0, 0]), 2);
        assert_eq!(call(57, [fd2, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(57, [fd, 0, 0, 0, 0, 0]), 0);

        // O_PATH -> EBADF (-9).
        let pfd = call(56, [cwd, 0, 0o10000000, 0, 0, 0]) as usize;
        assert_eq!(call(62, [pfd, 0, 0, 0, 0, 0]), -9);
        assert_eq!(call(57, [pfd, 0, 0, 0, 0, 0]), 0);

        // Directory rejects non-zero SEEK_SET with EINVAL (-22).
        HostUser::store(0, b"/tmp\0").unwrap();
        let dfd = call(56, [cwd, 0, 0x10000, 0, 0, 0]) as usize;
        assert_eq!(call(62, [dfd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(62, [dfd, 1, 0, 0, 0, 0]), -22);
        assert_eq!(call(57, [dfd, 0, 0, 0, 0, 0]), 0);

        // Pipe returns ESPIPE (-29).
        assert_eq!(call(59, [128, 0, 0, 0, 0, 0]), 0);
        let mut pfds = [0u8; 8];
        HostUser::load(128, &mut pfds).unwrap();
        let rfd = i32::from_le_bytes(pfds[0..4].try_into().unwrap()) as usize;
        let wfd = i32::from_le_bytes(pfds[4..8].try_into().unwrap()) as usize;
        assert_eq!(call(62, [rfd, 0, 0, 0, 0, 0]), -29);
        assert_eq!(call(57, [rfd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(57, [wfd, 0, 0, 0, 0, 0]), 0);

        // Dynamic procfs file still seeks normally.
        HostUser::store(0, b"/proc/filesystems\0").unwrap();
        let proc_fd = call(56, [cwd, 0, 0, 0, 0, 0]) as usize;
        assert_eq!(call(62, [proc_fd, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(62, [proc_fd, 5, 0, 0, 0, 0]), 5);
        assert_eq!(call(57, [proc_fd, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn inline_memory_devices_preserve_access_mode_and_eof() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|err| err.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.attach_rtc(&mut fs, || None).unwrap();
    let cwd = -100isize as usize;
    for (fd, path, flags) in [
        (3, c"/dev/zero", 0),
        (4, c"/dev/null", 1),
        (5, c"/dev/null", 0),
        (6, c"/dev/zero", 2),
        (7, c"/dev/zero", 0o10000000),
    ] {
        HostUser::store(0, path.to_bytes_with_nul()).unwrap();
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, flags, 0, 0, 0]),
            fd
        );
    }
    let mut buf = [0x7b; 5];
    for (fd, write) in [(3, true), (4, false), (5, false), (7, false), (999, true)] {
        assert!(!files.resident_device_io(fd, &mut buf, write));
    }
    assert!(files.resident_device_io(4, &mut buf, true));
    assert!(files.resident_device_io(6, &mut buf, true));
    assert_eq!(buf, [0x7b; 5]);
    assert!(files.resident_device_io(3, &mut buf[1..4], false));
    assert_eq!(buf, [0x7b, 0, 0, 0, 0x7b]);
    assert!(files.resident_device_io(6, &mut buf, false));
    assert_eq!(buf, [0; 5]);
    assert!(!files.resident_device_io(3, &mut [1; 4097], false));

    // RV can complete the same operations even when sampling the next
    // timestamp would require an MMIO access on the full trap path.
    let no_rtc = || panic!("memory devices must not sample the RTC");
    for (fd, op) in [(3, 64), (4, 63), (5, 63), (7, 63), (3, 66)] {
        assert_eq!(
            files.resident_ram::<ResidentUser>(op, [fd, 128, 5, 0, 0, 0], no_rtc),
            Ok(None)
        );
    }
    // FastRamFd resolves the descriptor before attempting device I/O.
    // Invalid descriptors must report EBADF without touching the RTC.
    assert_eq!(
        files.resident_ram::<ResidentUser>(64, [999, 128, 5, 0, 0, 0], no_rtc),
        Err(-9)
    );
    HostUser::store(128, &[0x71; 7]).unwrap();
    assert_eq!(
        files.resident_ram::<ResidentUser>(64, [4, 129, 5, 0, 0, 0], no_rtc),
        Ok(Some(5))
    );
    assert_eq!(
        files.resident_ram::<ResidentUser>(63, [3, 1023, 5, 0, 0, 0], no_rtc),
        Ok(None)
    );
    assert_eq!(
        files.resident_ram::<ResidentUser>(64, [4, 1023, 5, 0, 0, 0], no_rtc),
        Ok(None)
    );
    assert_eq!(
        files.resident_ram::<ResidentUser>(63, [3, 129, 5, 0, 0, 0], no_rtc),
        Ok(Some(5))
    );
    let mut result = [0; 7];
    HostUser::load(128, &mut result).unwrap();
    assert_eq!(result, [0x71, 0, 0, 0, 0, 0, 0x71]);
}

#[test]
fn memory_devices_fall_back_while_watched() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|err| err.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.attach_rtc(&mut fs, || None).unwrap();
    let cwd = -100isize as usize;
    macro_rules! call {
        ($id:expr, $args:expr) => {
            files.syscall::<HostUser, _>(&mut fs, $id, $args)
        };
    }
    HostUser::store(8, b"/dev/zero\0").unwrap();
    HostUser::store(32, b"/dev/null\0").unwrap();
    assert_eq!(call!(56, [cwd, 8, 0, 0, 0, 0]), 3);
    assert_eq!(call!(56, [cwd, 32, 1, 0, 0, 0]), 4);

    // Check each gate independently with real device fds. A regular file
    // would decline the fast path even if the listener check disappeared.
    for fan in [false, true] {
        let mut buf = [0x7b; 4];
        assert!(files.resident_device_io(3, &mut buf, false));
        assert!(files.resident_device_io(4, &mut buf, true));
        if fan {
            assert_eq!(call!(262, [2, 0, 0, 0, 0, 0]), 5);
            assert_eq!(call!(263, [5, 1, 1, cwd, 8, 0]), 0);
            assert_eq!(call!(263, [5, 1, 2, cwd, 32, 0]), 0);
        } else {
            assert_eq!(call!(26, [0o4000, 0, 0, 0, 0, 0]), 5);
            assert!(call!(27, [5, 8, 1, 0, 0, 0]) > 0);
            assert!(call!(27, [5, 32, 2, 0, 0, 0]) > 0);
        }
        buf.fill(0x7b);
        assert!(!files.resident_device_io(3, &mut buf, false));
        assert!(!files.resident_device_io(4, &mut buf, true));
        assert_eq!(buf, [0x7b; 4]);
        HostUser::store(128, &buf).unwrap();
        assert_eq!(call!(64, [4, 128, 4, 0, 0, 0]), 4);
        USER.with_borrow(|u| assert_eq!(&u[128..132], &buf));
        assert_eq!(call!(63, [3, 128, 4, 0, 0, 0]), 4);
        USER.with_borrow(|u| assert_eq!(&u[128..132], &[0; 4]));
        assert_eq!(call!(57, [5, 0, 0, 0, 0, 0]), 0);
        assert!(files.resident_device_io(3, &mut buf, false));
        assert!(files.resident_device_io(4, &mut buf, true));
        assert_eq!(buf, [0; 4]);
    }
}

#[test]
fn resident_path_stat_rechecks_leaves_permissions_and_live_inode_attributes() {
    use vfs::User;
    let mut image = sample();
    put16(&mut image.0, 8192 + 256, 0o40755);
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let mut paths = vfs::PathWindow::new();
    let cwd = -100isize as usize;
    let name = "/tmp/metadata";
    let create = [cwd, 0, 0o302, 0o600, 0, 0];
    macro_rules! call {
        ($n:expr, $args:expr) => {{
            paths.clear();
            f.syscall::<HostUser, _>(&mut fs, $n, $args)
        }};
    }
    HostUser::store(0, b"/tmp/metadata\0").unwrap();
    assert_eq!(call!(56, create), 3);
    for size in [4097, 1] {
        assert_eq!(call!(46, [3, size, 0, 0, 0, 0]), 0);
        assert_eq!(call!(52, [3, 0o640, 0, 0, 0, 0]), 0);
        assert_eq!(call!(79, [cwd, 0, 256, 0, 0, 0]), 0);
        let mut stat = [0; 128];
        HostUser::load(256, &mut stat).unwrap();
        assert_eq!(f.resident_stat_at(&mut paths, cwd, name, 0), Some(stat));
        assert_eq!(f.resident_stat(3), Some(stat));
        assert_eq!(
            u64::from_le_bytes(stat[48..56].try_into().unwrap()),
            size as u64
        );
        assert_eq!(
            u32::from_le_bytes(stat[16..20].try_into().unwrap()),
            0o100640
        );
        assert_eq!(call!(291, [cwd, 0, 0x800, 0x7ff, 256, 0]), 0);
        let mut statx = [0; 256];
        HostUser::load(256, &mut statx).unwrap();
        assert_eq!(
            f.resident_statx_at(&mut paths, cwd, name, 0x800, 0x7ff),
            Some(statx)
        );
        assert!(
            f.resident_statx_at(&mut paths, cwd, name, 0, 0x8000_0000)
                .is_none()
        );
        for invalid in [
            "/tmp/../tmp/metadata",
            "/tmp/metadata/",
            "/proc/self",
            "",
            "/tmp//metadata",
        ] {
            assert!(f.resident_stat_at(&mut paths, cwd, invalid, 0).is_none());
        }
        assert!(f.resident_stat_at(&mut paths, cwd, name, 0x6000).is_none());
        assert!(f.resident_stat_at(&mut paths, 3, "metadata", 0).is_none());
    }
    let delete = [cwd, 0, 0, 0, 0, 0];
    assert_eq!(
        f.resident_path::<HostUser>(&mut paths, 35, delete, name, (7, 0)),
        Some(0)
    );
    assert!(f.resident_stat_at(&mut paths, cwd, name, 0).is_none());
    let old = f.resident_stat(3).unwrap();
    assert_eq!(u32::from_le_bytes(old[20..24].try_into().unwrap()), 0);
    assert_eq!(
        f.resident_path::<HostUser>(&mut paths, 56, create, name, (8, 0)),
        Some(4)
    );
    let fresh = f.resident_stat_at(&mut paths, cwd, name, 0).unwrap();
    assert_eq!(f.resident_stat(4), Some(fresh));
    assert_ne!(fresh[8..16], old[8..16]);
    // A stat lookup cannot grant permission to create or delete in a
    // searchable yet unwritable parent. The leaf need not be readable.
    HostUser::store(64, b"/tmp\0").unwrap();
    assert_eq!(call!(53, [cwd, 64, 0o555, 0, 0, 0]), 0);
    let saved = f.credentials;
    f.credentials.uid.fs = 42;
    f.credentials.effective = 0;
    assert_eq!(f.resident_stat_at(&mut paths, cwd, name, 0), Some(fresh));
    assert_eq!(
        f.resident_path::<HostUser>(&mut paths, 35, delete, name, (9, 0)),
        None
    );
    assert_eq!(
        f.resident_path::<HostUser>(&mut paths, 56, create, "/tmp/denied", (9, 0)),
        None
    );
    assert_eq!(call!(35, delete), -13);
    f.credentials = saved;
    assert_eq!(call!(53, [cwd, 64, 0o700, 0, 0, 0]), 0);
    f.credentials.uid.fs = 42;
    f.credentials.effective = 0;
    assert!(f.resident_stat_at(&mut paths, cwd, name, 0).is_none());
    assert_eq!(call!(79, [cwd, 0, 256, 0, 0, 0]), -13);
    f.credentials = saved;

    // Observers must see the full namespace operation exactly once.
    assert_eq!(call!(26, [0o4000, 0, 0, 0, 0, 0]), 5);
    assert!(call!(27, [5, 64, 0x200, 0, 0, 0]) > 0);
    assert_eq!(f.resident_stat_at(&mut paths, cwd, name, 0), None);
    assert_eq!(
        f.resident_path::<HostUser>(&mut paths, 35, delete, name, (10, 0)),
        None
    );
    assert_eq!(call!(35, delete), 0);
    assert_eq!(call!(63, [5, 256, 128, 0, 0, 0]), 32);
    let mut event = [0; 32];
    HostUser::load(256, &mut event).unwrap();
    assert_eq!(u32::from_le_bytes(event[4..8].try_into().unwrap()), 0x200);
    assert_eq!(&event[16..25], b"metadata\0");
    assert_eq!(call!(63, [5, 256, 128, 0, 0, 0]), -11);
}

#[test]
fn resident_statx_and_ready_sets_track_live_file_descriptions() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    HostUser::store(0, b"tmpstat\0").unwrap();
    let open = [-100isize as usize, 0, 0o102, 0o600, 0, 0];
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open), 3);
    HostUser::store(16, b"\0").unwrap();
    for size in [0, 3, 4097, 1] {
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 46, [3, size, 0, 0, 0, 0]),
            0
        );
        assert_eq!(
            files.syscall::<HostUser, _>(&mut fs, 80, [3, 256, 0, 0, 0, 0]),
            0
        );
        let mut stat = [0; 128];
        HostUser::load(256, &mut stat).unwrap();
        assert_eq!(files.resident_stat(3), Some(stat));
        assert_eq!(
            u64::from_le_bytes(stat[48..56].try_into().unwrap()),
            size as u64
        );
        // musl adds AT_NO_AUTOMOUNT when implementing fstat via statx.
        for flags in [0x1000, 0x1800] {
            assert_eq!(
                files.syscall::<HostUser, _>(&mut fs, 291, [3, 16, flags, 0x7ff, 256, 0]),
                0
            );
            let mut expected = [0; 256];
            HostUser::load(256, &mut expected).unwrap();
            assert_eq!(files.resident_statx(3, flags, 0x7ff), Some(expected));
            assert_eq!(
                u64::from_le_bytes(expected[40..48].try_into().unwrap()),
                size as u64
            );
        }
    }
    for flags in [0, 0x800, 0x1001, 0x7000] {
        assert!(files.resident_statx(3, flags, 0x7ff).is_none());
    }
    assert!(files.resident_statx(3, 0x1800, 0x8000_0000).is_none());
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 70, 0, 0, 0, 0]),
        70
    );
    let mut mask = ((1u128 << 70) | 8).to_le_bytes();
    assert_eq!(files.regular_ready(71, &mut mask), Some(2));
    // fd 70 lies just outside nfds. Bits up to the next 64-bit word
    // must be zeroed on success, even when they refer to an invalid fd.
    let mut padded = ((1u128 << 127) | u128::from_le_bytes(mask)).to_le_bytes();
    assert_eq!(files.regular_ready(70, &mut padded), Some(1));
    assert_eq!(padded, 8u128.to_le_bytes());
    let mut invalid = ((1u128 << 127) | 24).to_le_bytes();
    let before = invalid;
    assert_eq!(files.regular_ready(70, &mut invalid), None);
    assert_eq!(invalid, before);
    assert_eq!(files.regular_ready(71, &mut mask[..8]), None);
    assert_eq!(files.regular_ready(71, &mut [0; 16]), None);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [3, 0, 0, 0, 0, 0]),
        0
    );
    assert!(files.resident_statx(3, 0x1800, 0x7ff).is_none());
    assert!(files.resident_stat(3).is_none());
    assert_eq!(files.regular_ready(71, &mut mask), None);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 59, [512, 0, 0, 0, 0, 0]),
        0
    );
    assert!(files.resident_statx(3, 0x1800, 0x7ff).is_none());
    assert!(files.resident_stat(3).is_none());
    assert_eq!(files.regular_ready(71, &mut mask), None);
    HostUser::store(0, b"tmpstat\0").unwrap();
    let path = files.syscall::<HostUser, _>(&mut fs, 56, [open[0], 0, 0o10000000, 0, 0, 0]);
    assert!(path >= 0);
    assert_eq!(
        files.regular_ready(64, &mut (1u64 << path).to_le_bytes()),
        None
    );
}

#[test]
fn select_sparse_mixed_sets_mask_padding_and_validate_requested_fds() {
    use vfs::{User, select::Select};
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    HostUser::store(0, b"sparse-fd\0").unwrap();
    let open = [-100isize as usize, 0, 0o102, 0o600, 0, 0];
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open), 3);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 70, 0, 0, 0, 0]),
        70
    );
    let high = 1u128 << 70;
    let padding = 1u128 << 127;
    let addresses = [16, 32, 48];
    for (addr, bits) in addresses.into_iter().zip([high | 8, high, high]) {
        HostUser::store(addr, &(bits | padding).to_le_bytes()).unwrap();
    }
    let select = Select::load::<HostUser>(71, addresses).unwrap();
    assert_eq!(
        select.ready::<HostUser>(&files, false),
        Ok((Some(3), false))
    );
    for (addr, bits) in addresses.into_iter().zip([high | 8, high, 0]) {
        let mut result = [0; 16];
        HostUser::load(addr, &mut result).unwrap();
        assert_eq!(u128::from_le_bytes(result), bits);
    }
    HostUser::store(16, &(high | 16).to_le_bytes()).unwrap();
    let bad = Select::load::<HostUser>(71, addresses).unwrap();
    assert_eq!(bad.ready::<HostUser>(&files, false), Err(-9));
}

#[test]
fn select_regular_cache_follows_table_sharing_and_high_fd_reuse() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(10).unwrap();
    HostUser::store(0, b"warm-fd\0").unwrap();
    let open = [-100isize as usize, 0, 0o102, 0o600, 0, 0];
    assert_eq!(files.syscall::<HostUser, _>(&mut fs, 56, open), 3);
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [3, 70, 0, 0, 0, 0]),
        70
    );
    let mut set = (1u128 << 70).to_le_bytes();
    assert_eq!(files.regular_ready(71, &mut set), Some(1));
    files.fork_process(10, 11).unwrap();
    files.clone_files(10, 10, 12, true, true, true).unwrap();
    files.select_task(10, 12).unwrap();
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 59, [512, 0, 0, 0, 0, 0]),
        0
    );
    let mut pipe = [0u8; 8];
    HostUser::load(512, &mut pipe).unwrap();
    let read = u32::from_le_bytes(pipe[..4].try_into().unwrap()) as usize;
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 24, [read, 70, 0, 0, 0, 0]),
        70
    );
    files.select_process(10).unwrap();
    assert_eq!(files.regular_ready(71, &mut set), None);
    files.select_process(11).unwrap();
    assert_eq!(files.regular_ready(71, &mut set), Some(1));
    files.close_on_exec();
    assert_eq!(files.regular_ready(71, &mut set), Some(1));
    assert_eq!(
        files.syscall::<HostUser, _>(&mut fs, 57, [70, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(files.regular_ready(71, &mut set), None);
}

#[test]
fn reused_table_holes_preserve_live_exec_and_last_writer() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(0, b"/tmp/exe\0").unwrap();
    HostUser::store(32, b"file\0").unwrap();
    macro_rules! call {
        ($id:expr,$a:expr,$b:expr,$c:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, [$a, $b, $c, 0o755, 0, 0])
        };
    }
    for turn in 0..3 {
        let low = 11 + turn * 2;
        let high = low + 1;
        for fd in 3..10 {
            assert_eq!(call!(56, cwd, 32, 0), fd);
        }
        assert_eq!(call!(56, cwd, 0, 0o101), 10);
        f.fork_process(10, low).unwrap();
        f.fork_process(10, high).unwrap();
        f.exit_process(low);
        f.select_process(10).unwrap();
        for fd in 3..=10 {
            assert_eq!(call!(57, fd, 0, 0), 0);
        }
        assert!(matches!(
            f.load_exec_at(&mut fs, (cwd, 0), "/tmp/exe", &mut [0; 16], &mut None),
            Err(-26)
        ));
        f.select_process(high).unwrap();
        assert_eq!(call!(57, 10, 0, 0), 0);
        let (_, exe) = f
            .load_exec_at(&mut fs, (cwd, 0), "/tmp/exe", &mut [0; 16], &mut None)
            .unwrap();
        f.set_exec_identity(exe, None);
        f.select_process(10).unwrap();
        f.fork_process(10, low).unwrap();
        f.exit_process(low);
        f.select_process(10).unwrap();
        assert_eq!(call!(56, cwd, 0, 1), -26);
        f.exit_process(high);
        f.select_process(10).unwrap();
        assert!(f.select_process(high).is_err());
        assert_eq!(call!(56, cwd, 0, 1), 3);
        assert_eq!(call!(57, 3, 0, 0), 0);
    }
}

#[test]
fn mount_silent_and_flag_dispatch() {
    use vfs::User;
    const MS_RDONLY: usize = 1;
    const MS_REMOUNT: usize = 32;
    const MS_BIND: usize = 4096;
    const MS_MOVE: usize = 8192;
    const MS_REC: usize = 1 << 14;
    const MS_SILENT: usize = 1 << 15;
    const MS_UNBINDABLE: usize = 1 << 17;
    const MS_PRIVATE: usize = 1 << 18;
    const MS_SLAVE: usize = 1 << 19;
    const MS_SHARED: usize = 1 << 20;
    const MS_MGC_VAL: usize = 0xc0ed_0000;

    stage4_case("mount_flags", |call| {
        let cwd = (-100isize) as usize;
        for (addr, text) in [
            (32, "/tmp/src"),
            (64, "/tmp/dst"),
            (96, "/tmp/moved"),
            (128, "tmpfs"),
        ] {
            HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
        }
        for addr in [32, 64, 96] {
            assert_eq!(call(34, [cwd, addr, 0o777, 0, 0, 0]), 0);
        }
        // Self-bind with MS_SILENT (0x9000) and private with MS_SILENT (0x48000).
        assert_eq!(call(40, [32, 32, 0, MS_BIND | MS_SILENT, 0, 0]), 0);
        assert_eq!(call(40, [0, 32, 0, MS_PRIVATE | MS_SILENT, 0, 0]), 0);
        // Bind with MS_SILENT and MS_MGC_VAL.
        assert_eq!(
            call(40, [32, 64, 0, MS_MGC_VAL | MS_BIND | MS_SILENT, 0, 0]),
            0
        );
        // Bind-remount with MS_SILENT updates attributes without leaking MS_SILENT.
        assert_eq!(
            call(
                40,
                [0, 64, 0, MS_BIND | MS_REMOUNT | MS_RDONLY | MS_SILENT, 0, 0]
            ),
            0
        );
        assert!(stage4_text(call, b"/proc/self/mounts\0").contains("/tmp/dst ext4 ro"));
        // Move with MS_SILENT.
        assert_eq!(call(40, [64, 96, 0, MS_MOVE | MS_SILENT, 0, 0]), 0);
        // Illegal combinations remain rejected with EINVAL.
        for bad in [
            MS_PRIVATE | MS_BIND,
            MS_PRIVATE | MS_RDONLY,
            MS_PRIVATE | MS_SHARED,
            MS_PRIVATE | MS_SLAVE,
            MS_PRIVATE | MS_UNBINDABLE,
            MS_MOVE | MS_REC,
            MS_MOVE | MS_BIND,
            MS_MOVE | MS_RDONLY,
            MS_REMOUNT | MS_REC,
            MS_REMOUNT | MS_MOVE,
            MS_REMOUNT | MS_PRIVATE,
            MS_REC,
            MS_BIND | MS_RDONLY,
            1 << 30,
        ] {
            assert_eq!(call(40, [32, 96, 0, bad, 0, 0]), -22, "bad=0x{bad:x}");
        }
        // Clean unmount back to baseline.
        assert_eq!(call(39, [96, 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(39, [32, 0, 0, 0, 0, 0]), 0);
        // New tmpfs mount with MS_SILENT + remount with MS_SILENT.
        assert_eq!(call(40, [0, 64, 128, MS_SILENT, 0, 0]), 0);
        assert_eq!(
            call(40, [0, 64, 0, MS_REMOUNT | MS_RDONLY | MS_SILENT, 0, 0]),
            0
        );
        assert_eq!(call(39, [64, 0, 0, 0, 0, 0]), 0);
    });
}

#[test]
fn mount_rbind_overmount_propagation_and_detach() {
    use vfs::User;
    const MS_BIND: usize = 4096;
    const MS_MOVE: usize = 8192;
    const MS_REC: usize = 1 << 14;
    const MS_SILENT: usize = 1 << 15;
    const MS_UNBINDABLE: usize = 1 << 17;
    const MS_SLAVE: usize = 1 << 19;
    const MS_SHARED: usize = 1 << 20;
    const MNT_DETACH: usize = 2;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = (-100isize) as usize;
    let store = |addr: usize, text: &str| {
        HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
    };
    macro_rules! call {
        ($id:expr, $args:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $args)
        };
    }
    let read_text = |f: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &str| -> String {
        HostUser::store(512, format!("{p}\0").as_bytes()).unwrap();
        let fd = f.syscall::<HostUser, _>(fs, 56, [cwd, 512, 0, 0, 0, 0]);
        assert!(fd >= 0, "open {p} failed: {fd}");
        let mut out = String::new();
        loop {
            let n = f.syscall::<HostUser, _>(fs, 63, [fd as usize, 640, 384, 0, 0, 0]);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            USER.with_borrow(|m| {
                out.push_str(std::str::from_utf8(&m[640..640 + n as usize]).unwrap())
            });
        }
        assert_eq!(
            f.syscall::<HostUser, _>(fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
            0
        );
        out
    };

    for p in [
        "/tmp/d1",
        "/tmp/d1/a",
        "/tmp/d2",
        "/tmp/d2/b",
        "/tmp/d3",
        "/tmp/d3/c",
        "/tmp/p1",
        "/tmp/p2",
        "/tmp/s1",
        "/tmp/u1",
        "/tmp/rb_src",
        "/tmp/rb_src/sub",
        "/tmp/rb_src/unb",
        "/tmp/rb_dst",
    ] {
        store(32, p);
        assert_eq!(call!(34, [cwd, 32, 0o777, 0, 0, 0]), 0);
    }

    // 1. Stacked overmount: self-bind /tmp/p1, open fd to lower layer, overmount /tmp/d1,
    // verify top layer visible while old fd still sees lower layer, then reverse unmount.
    store(32, "/tmp/p1");
    store(64, "/tmp/d1");
    store(96, "/tmp/p1/a");
    assert_eq!(call!(40, [32, 32, 0, MS_BIND | MS_SILENT, 0, 0]), 0);
    let lower_fd = call!(56, [cwd, 32, 0, 0, 0, 0]);
    assert!(lower_fd >= 3);
    assert_eq!(call!(40, [64, 32, 0, MS_BIND | MS_SILENT, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 96, 512, 0, 0, 0]), 0);
    store(128, "a");
    assert_eq!(call!(79, [lower_fd as usize, 128, 512, 0, 0, 0]), -2);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 96, 512, 0, 0, 0]), -2);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), -16);
    assert_eq!(call!(57, [lower_fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 0, 0));

    // 2. Recursive bind + unbindable pruning.
    store(32, "/tmp/rb_src");
    store(64, "/tmp/rb_src/sub");
    store(96, "/tmp/rb_src/unb");
    store(128, "/tmp/d1");
    store(160, "/tmp/d2");
    store(192, "/tmp/rb_dst");
    assert_eq!(call!(40, [32, 32, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(40, [128, 64, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(40, [160, 96, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(40, [0, 96, 0, MS_UNBINDABLE, 0, 0]), 0);
    assert_eq!(call!(40, [96, 192, 0, MS_BIND, 0, 0]), -22);
    assert_eq!(
        call!(40, [32, 192, 0, MS_BIND | MS_REC | MS_SILENT, 0, 0]),
        0
    );
    store(224, "/tmp/rb_dst/sub/a");
    store(256, "/tmp/rb_dst/unb/b");
    assert_eq!(call!(79, [cwd, 224, 512, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 256, 512, 0, 0, 0]), -2);
    let info = read_text(&mut f, &mut fs, "/proc/self/mountinfo");
    assert!(info.contains(" unbindable - "), "{info}");
    store(288, "/tmp/rb_dst/sub");
    assert_eq!(call!(39, [288, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [192, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [96, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 0, 0));

    // 3. Shared peer group + master/slave one-way propagation + mountinfo tags + unmount propagation.
    store(32, "/tmp/p1");
    store(64, "/tmp/p2");
    store(96, "/tmp/s1");
    store(128, "/tmp/d1");
    store(160, "/tmp/d2");
    store(192, "/tmp/d3");
    assert_eq!(call!(40, [128, 32, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(
        call!(40, [0, 32, 0, MS_SHARED | MS_REC | MS_SILENT, 0, 0]),
        0
    );
    assert_eq!(call!(40, [32, 64, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(40, [32, 96, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(40, [0, 96, 0, MS_SLAVE, 0, 0]), 0);
    let info = read_text(&mut f, &mut fs, "/proc/self/mountinfo");
    assert!(info.contains("/tmp/p1 rw shared:"), "{info}");
    assert!(info.contains("/tmp/p2 rw shared:"), "{info}");
    assert!(info.contains("/tmp/s1 rw master:"), "{info}");
    store(224, "/tmp/p1/a");
    store(256, "/tmp/p2/a/b");
    store(288, "/tmp/s1/a/b");
    assert_eq!(call!(40, [160, 224, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 256, 512, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 288, 512, 0, 0, 0]), 0);
    assert_eq!(call!(39, [224, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 256, 512, 0, 0, 0]), -2);
    assert_eq!(call!(79, [cwd, 288, 512, 0, 0, 0]), -2);
    store(320, "/tmp/s1/a");
    store(352, "/tmp/s1/a/c");
    store(384, "/tmp/p1/a/c");
    assert_eq!(call!(40, [192, 320, 0, MS_BIND, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 352, 512, 0, 0, 0]), 0);
    assert_eq!(call!(79, [cwd, 384, 512, 0, 0, 0]), -2);
    assert_eq!(call!(40, [160, 224, 0, MS_BIND, 0, 0]), 0);
    store(416, "/tmp/u1");
    assert_eq!(call!(40, [224, 416, 0, MS_MOVE, 0, 0]), -22);
    assert_eq!(call!(39, [224, 0, 0, 0, 0, 0]), 0);
    let s1a_fd = call!(56, [cwd, 320, 0, 0, 0, 0]);
    assert!(s1a_fd >= 3);
    assert_eq!(call!(39, [96, MNT_DETACH, 0, 0, 0, 0]), 0);
    let info = read_text(&mut f, &mut fs, "/proc/self/mountinfo");
    assert!(!info.contains("/tmp/s1"), "{info}");
    store(448, "c");
    assert_eq!(call!(79, [s1a_fd as usize, 448, 512, 0, 0, 0]), 0);
    assert_eq!(call!(57, [s1a_fd as usize, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [64, 0, 0, 0, 0, 0]), 0);
    assert_eq!(call!(39, [32, 0, 0, 0, 0, 0]), 0);
    assert_eq!(f.mount_resources(), (0, 0, 0));
}

#[test]
fn mount_namespace_isolation_setns_and_cleanup() {
    use vfs::User;
    const MS_BIND: usize = 4096;
    const MS_REC: usize = 1 << 14;
    const MS_SHARED: usize = 1 << 20;
    const CLONE_NEWNS: usize = 0x0002_0000;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = (-100isize) as usize;
    let store = |addr: usize, text: &str| {
        HostUser::store(addr, format!("{text}\0").as_bytes()).unwrap();
    };
    let read_text = |f: &mut vfs::FileState, fs: &mut Ext4<'_, _>, p: &str| -> String {
        HostUser::store(512, format!("{p}\0").as_bytes()).unwrap();
        let fd = f.syscall::<HostUser, _>(fs, 56, [cwd, 512, 0, 0, 0, 0]);
        assert!(fd >= 0, "open {p} failed: {fd}");
        let mut out = String::new();
        loop {
            let n = f.syscall::<HostUser, _>(fs, 63, [fd as usize, 640, 384, 0, 0, 0]);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            USER.with_borrow(|m| {
                out.push_str(std::str::from_utf8(&m[640..640 + n as usize]).unwrap())
            });
        }
        assert_eq!(
            f.syscall::<HostUser, _>(fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
            0
        );
        out
    };

    for p in [
        "/tmp/d1",
        "/tmp/d1/a",
        "/tmp/d2",
        "/tmp/d2/b",
        "/tmp/priv",
        "/tmp/shr",
        "/tmp/shr/sub",
    ] {
        store(32, p);
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 34, [cwd, 32, 0o777, 0, 0, 0]),
            0
        );
    }

    // Bind /tmp/shr as shared, /tmp/priv stays under private root.
    store(32, "/tmp/shr");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 40, [32, 32, 0, MS_BIND, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 40, [0, 32, 0, MS_SHARED | MS_REC, 0, 0]),
        0
    );

    // Clone pid 11 into a new mount namespace.
    assert_eq!(
        f.clone_process_files(10, 10, 11, false, false, false, true),
        Ok(())
    );
    // Verify /proc/10/ns/mnt != /proc/11/ns/mnt via readlink.
    store(64, "/proc/10/ns/mnt");
    store(96, "/proc/11/ns/mnt");
    let n10 = f.syscall::<HostUser, _>(&mut fs, 78, [cwd, 64, 256, 64, 0, 0]);
    let n11 = f.syscall::<HostUser, _>(&mut fs, 78, [cwd, 96, 320, 64, 0, 0]);
    assert!(n10 > 0 && n11 > 0);
    USER.with_borrow(|m| {
        let s10 = std::str::from_utf8(&m[256..256 + n10 as usize]).unwrap();
        let s11 = std::str::from_utf8(&m[320..320 + n11 as usize]).unwrap();
        assert!(s10.starts_with("mnt:["), "{s10}");
        assert!(s11.starts_with("mnt:["), "{s11}");
        assert_ne!(s10, s11);
    });

    // In pid 11: private mount /tmp/d1 -> /tmp/priv is invisible to pid 10;
    // shared mount /tmp/d2 -> /tmp/shr/sub propagates to pid 10!
    f.select_process(11).unwrap();
    store(32, "/tmp/d1");
    store(64, "/tmp/priv");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 40, [32, 64, 0, MS_BIND, 0, 0]),
        0
    );
    store(96, "/tmp/d2");
    store(128, "/tmp/shr/sub");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 40, [96, 128, 0, MS_BIND, 0, 0]),
        0
    );
    let info11 = read_text(&mut f, &mut fs, "/proc/11/mountinfo");
    assert!(info11.contains("/tmp/priv "), "{info11}");
    assert!(info11.contains("/tmp/shr/sub "), "{info11}");

    f.select_process(10).unwrap();
    store(160, "/tmp/priv/a");
    store(192, "/tmp/shr/sub/b");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 79, [cwd, 160, 512, 0, 0, 0]),
        -2
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 79, [cwd, 192, 512, 0, 0, 0]),
        0
    );
    let info10 = read_text(&mut f, &mut fs, "/proc/self/mountinfo");
    assert!(!info10.contains("/tmp/priv "), "{info10}");
    assert!(info10.contains("/tmp/shr/sub "), "{info10}");

    // Clone pid 12 in ns 1, open /proc/11/ns/mnt and setns into pid 11's ns -> sees /tmp/priv/a!
    assert_eq!(
        f.clone_process_files(10, 10, 12, false, false, false, false),
        Ok(())
    );
    f.select_process(12).unwrap();
    store(64, "/proc/11/ns/mnt");
    let ns_fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 64, 0, 0, 0, 0]);
    assert!(ns_fd >= 3);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 268, [ns_fd as usize, CLONE_NEWNS, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 79, [cwd, 160, 512, 0, 0, 0]),
        0
    );
    // Unshare CLONE_NEWNS in pid 12 creates a 3rd distinct namespace.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 97, [CLONE_NEWNS, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [ns_fd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // Exit pid 11 and pid 12 -> their namespaces and all private mounts are reclaimed!
    f.exit_process(11);
    f.exit_process(12);
    f.select_process(10).unwrap();
    // Unmount remaining shared mounts in ns 1 -> returns to exact baseline (0, 0, 0)!
    store(128, "/tmp/shr/sub");
    store(32, "/tmp/shr");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 39, [128, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 39, [32, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(f.mount_resources(), (0, 0, 0));
}

#[test]
fn boot_config_and_version_sources_are_unified() {
    use vfs::{User, memory::MemoryPages};
    static CFG_FILES: std::sync::Mutex<vfs::FileState> =
        std::sync::Mutex::new(vfs::FileState::new(&RAM).with_vm_memory(|| MemoryPages {
            total: 4096,
            free: 2048,
            cached: 0,
            shared: 0,
        }));
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let _guard = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = CFG_FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = (-100isize) as usize;

    let rel = core::str::from_utf8(linux_process_abi::CURRENT_RELEASE).unwrap();
    let cfg_name = core::str::from_utf8(linux_process_abi::CURRENT_BOOT_CONFIG).unwrap();
    assert_eq!(cfg_name, format!("config-{rel}"));
    let uts = linux_process_abi::utsname(linux_process_abi::CURRENT_MACHINE);
    let uts_rel = core::str::from_utf8(&uts[130..130 + rel.len()]).unwrap();
    assert_eq!(uts_rel, rel);

    // /proc/version matches uname release and UTS_VERSION.
    HostUser::store(0, b"/proc/version\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert!(fd >= 3);
    let n = f.syscall::<HostUser, _>(&mut fs, 63, [fd as usize, 128, 256, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|m| {
        let ver = std::str::from_utf8(&m[128..128 + n as usize]).unwrap();
        assert!(ver.starts_with(&format!("Linux version {rel} ")), "{ver}");
        assert!(ver.contains("Nailong 0.1.0"), "{ver}");
        assert!(!ver.contains("6.6.0-nailong"), "{ver}");
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // /boot/config-<release> uses the same unified release name and does not advertise unimplemented CONFIG_SIGNALFD.
    let cfg_path = format!("/boot/{cfg_name}\0");
    HostUser::store(0, cfg_path.as_bytes()).unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert!(fd >= 3, "open {cfg_path} failed: {fd}");
    let n = f.syscall::<HostUser, _>(&mut fs, 63, [fd as usize, 128, 896, 0, 0, 0]);
    assert!(n > 0);
    USER.with_borrow(|m| {
        let cfg = std::str::from_utf8(&m[128..128 + n as usize]).unwrap();
        assert!(cfg.contains("CONFIG_EVENTFD=y\n"), "{cfg}");
        assert!(cfg.contains("CONFIG_EXT2_FS_XATTR=y\n"), "{cfg}");
        assert!(!cfg.contains("CONFIG_SIGNALFD=y"), "{cfg}");
    });
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );

    // /lib/modules/<release>/modules.builtin matches the same release.
    let mod_path = format!("/lib/modules/{rel}/modules.builtin\0");
    HostUser::store(0, mod_path.as_bytes()).unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]);
    assert!(fd >= 3, "open {mod_path} failed: {fd}");
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );
}

#[test]
fn large_sparse_shared_file_mapping_lifecycle() {
    use vfs::User;
    const HUNDRED_MIB: usize = 100 * 1024 * 1024;
    const HALF_MIB_TAIL: usize = 50 * 1024 * 1024 + 123;
    const PAGE: usize = 4096;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    let cwd = (-100isize) as usize;

    HostUser::store(0, b"/tmp/sparse100m.bin\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o600, 0, 0]);
    assert!(fd >= 3);
    // 1. 100 MiB sparse file length is decoupled from resident pages.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [fd as usize, HUNDRED_MIB, 0, 0, 0, 0]),
        0
    );
    let source = f.map_source(&mut fs, fd as usize, true, true).unwrap();
    assert!(source.shared && source.may_write);
    assert_eq!(source.size(), HUNDRED_MIB as u64);

    // 2. On-demand faulting of page 0, page at 50 MiB, and last page (100 MiB - 4 KiB).
    let p0 = source.pin_page(0, |_, _, _| unreachable!()).unwrap();
    let p0_fork = source.pin_page(0, |_, _, _| unreachable!()).unwrap();
    assert_eq!(p0.address(), p0_fork.address());
    let p_mid = source
        .pin_page(50 * 1024 * 1024, |_, _, _| unreachable!())
        .unwrap();
    let p_end = source
        .pin_page(HUNDRED_MIB - PAGE, |_, _, _| unreachable!())
        .unwrap();
    // Write through shared mapping aliases (visible across both fork refs).
    unsafe {
        let mid_slice = core::slice::from_raw_parts_mut(p_mid.address() as *mut u8, PAGE);
        mid_slice.fill(0x5a);
        *(p0.address() as *mut u8) = 0x42;
        assert_eq!(*(p0_fork.address() as *const u8), 0x42);
    }
    // Beyond-EOF page fault returns -6 (ENXIO -> SIGBUS).
    assert_eq!(
        source.pin_page(HUNDRED_MIB, |_, _, _| unreachable!()).err(),
        Some(-6)
    );

    // 3. Shrink via ftruncate to 50 MiB + 123: tail of page 50 MiB is zeroed,
    // invalidation range starts at 50 MiB + 4 KiB, and whole pages beyond EOF return -6.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [fd as usize, HALF_MIB_TAIL, 0, 0, 0, 0]),
        0
    );
    let inv = f.take_file_truncation();
    assert_eq!(inv.map(|(_, off)| off), Some(50 * 1024 * 1024 + PAGE));
    unsafe {
        let mid_slice = core::slice::from_raw_parts(p_mid.address() as *const u8, PAGE);
        assert!(mid_slice[..123].iter().all(|&b| b == 0x5a));
        assert!(mid_slice[123..].iter().all(|&b| b == 0));
    }
    assert_eq!(
        source
            .pin_page(50 * 1024 * 1024 + PAGE, |_, _, _| unreachable!())
            .err(),
        Some(-6)
    );
    assert_eq!(
        source
            .pin_page(HUNDRED_MIB - PAGE, |_, _, _| unreachable!())
            .err(),
        Some(-6)
    );

    // 4. Close and unlink while mapped: mapping remains valid until final release.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 35, [cwd, 0, 0, 0, 0, 0]),
        0
    );
    unsafe {
        assert_eq!(*(p0_fork.address() as *const u8), 0x42);
    }
    source.release_page(p0);
    source.release_page(p0_fork);
    source.release_page(p_mid);
    source.release_page(p_end);
    f.release_mapping(&source);
    assert_eq!(f.mount_resources(), (0, 0, 0));
}

#[test]
fn ipc_unix_rebind_ofd_locks_and_clone_files_dup3() {
    use vfs::User;
    const F_OFD_GETLK: usize = 36;
    const F_OFD_SETLK: usize = 37;
    const F_WRLCK: i16 = 1;
    const F_UNLCK: i16 = 2;

    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = (-100isize) as usize;

    // 1. UNIX socket bind, EADDRINUSE, unlink, and rebind with fresh inode.
    HostUser::store(0, b"/tmp/u.sock\0").unwrap();
    let mut sun = [0u8; 16];
    sun[0..2].copy_from_slice(&1u16.to_ne_bytes()); // AF_UNIX
    sun[2..13].copy_from_slice(b"/tmp/u.sock");
    HostUser::store(32, &sun).unwrap();
    let s1 = f.syscall::<HostUser, _>(&mut fs, 198, [1, 1, 0, 0, 0, 0]);
    let s2 = f.syscall::<HostUser, _>(&mut fs, 198, [1, 1, 0, 0, 0, 0]);
    assert!(s1 >= 3 && s2 >= 3);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 200, [s1 as usize, 32, 14, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 200, [s2 as usize, 32, 14, 0, 0, 0]),
        -98
    );
    // Query (inode, generation) via name_to_handle_at before unlink and after rebind.
    let read_handle_id = |f: &mut vfs::FileState, fs: &mut Ext4<'_, _>| -> (u32, u32) {
        HostUser::store(256, &16u32.to_le_bytes()).unwrap();
        assert_eq!(
            f.syscall::<HostUser, _>(fs, 264, [cwd, 0, 256, 300, 0, 0]),
            0
        );
        USER.with_borrow(|m| {
            let ino = u32::from_le_bytes(m[268..272].try_into().unwrap());
            let generation = u32::from_le_bytes(m[272..276].try_into().unwrap());
            (ino, generation)
        })
    };
    let id1 = read_handle_id(&mut f, &mut fs);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 35, [cwd, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 200, [s2 as usize, 32, 14, 0, 0, 0]),
        0
    );
    let id2 = read_handle_id(&mut f, &mut fs);
    assert_ne!(
        id1, id2,
        "rebound socket must have a new (inode, generation)"
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [s1 as usize, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [s2 as usize, 0, 0, 0, 0, 0]),
        0
    );

    // 2. OFD lock lifetime across dup, CLONE_FILES, and dup3 replacement.
    HostUser::store(64, b"/tmp/lockf\0").unwrap();
    HostUser::store(96, b"/tmp/otherf\0").unwrap();
    let f1 = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 64, 0o102, 0o600, 0, 0]);
    let f2 = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 64, 2, 0, 0, 0]);
    let other = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 96, 0o102, 0o600, 0, 0]);
    assert!(f1 >= 3 && f2 >= 3 && other >= 3);
    let store_flock = |addr: usize, ltype: i16| {
        let mut fl = [0u8; 32];
        fl[0..2].copy_from_slice(&ltype.to_ne_bytes());
        HostUser::store(addr, &fl).unwrap();
    };
    store_flock(128, F_WRLCK);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 25, [f1 as usize, F_OFD_SETLK, 128, 0, 0, 0]),
        0
    );
    let dup_fd = f.syscall::<HostUser, _>(&mut fs, 23, [f1 as usize, 0, 0, 0, 0, 0]);
    assert!(dup_fd >= 3);
    // Share fd table with pid 11 via CLONE_FILES.
    assert_eq!(
        f.clone_process_files(10, 10, 11, true, false, false, false),
        Ok(())
    );
    // Closing f1 leaves dup_fd holding the OFD lock.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [f1 as usize, 0, 0, 0, 0, 0]),
        0
    );
    store_flock(160, F_WRLCK);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 25, [f2 as usize, F_OFD_GETLK, 160, 0, 0, 0]),
        0
    );
    USER.with_borrow(|m| {
        assert_eq!(i16::from_ne_bytes([m[160], m[161]]), F_WRLCK);
    });
    // Pid 11 replaces dup_fd via dup3(other, dup_fd, 0) -> releases the last OFD reference and its lock!
    f.select_process(11).unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 24, [other as usize, dup_fd as usize, 0, 0, 0, 0]),
        dup_fd
    );
    f.select_process(10).unwrap();
    store_flock(160, F_WRLCK);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 25, [f2 as usize, F_OFD_GETLK, 160, 0, 0, 0]),
        0
    );
    USER.with_borrow(|m| {
        assert_eq!(i16::from_ne_bytes([m[160], m[161]]), F_UNLCK);
    });
    f.exit_process(11);
    f.select_process(10).unwrap();
    for fd in [f2, other, dup_fd] {
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
            0
        );
    }
}

#[test]
fn sysctl_cache_mask_evicts_disk_copies_without_changing_file_contents() {
    use vfs::User;
    struct Cached(Image, usize);
    impl ReadAt for Cached {
        fn size_bytes(&self) -> u64 {
            self.0.size_bytes()
        }
        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
            self.0.read_at(offset, out)
        }
        fn drop_read_cache(&mut self) {
            self.1 += 1;
        }
    }
    let mut disk = Cached(sample(), 0);
    let mut fs = Ext4::open(&mut disk).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(32, b"/proc/sys/vm/drop_caches\0").unwrap();
    HostUser::store(128, b"/tmp/pinned\0").unwrap();
    HostUser::store(160, b"keep").unwrap();
    let data = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 128, 0o102, 0o600, 0, 0]);
    assert!(data >= 3);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [data as usize, 160, 4, 0, 0, 0]),
        4
    );
    for (value, status, evictions) in [
        (b"2", 1, 0),
        (b"1", 1, 1),
        (b"3", 1, 2),
        (b"0", -22, 2),
        (b"9", -22, 2),
    ] {
        let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 32, 1, 0, 0, 0]);
        assert!(fd >= 3);
        HostUser::store(80, value).unwrap();
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 64, [fd as usize, 80, 1, 0, 0, 0]),
            status
        );
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 57, [fd as usize, 0, 0, 0, 0, 0]),
            0
        );
        assert_eq!(fs.storage().1, evictions);
        assert_eq!(
            f.syscall::<HostUser, _>(&mut fs, 67, [data as usize, 192, 4, 0, 0, 0]),
            4
        );
        USER.with_borrow(|buf| assert_eq!(&buf[192..196], b"keep"));
    }
}

// Synthetic user pages are disjoint from the file store. A deliberately
// small limit also exercises the no-side-effects miss before SIGXFSZ.
struct ResidentUser;
impl vfs::User for ResidentUser {
    fn independent_ram_buffer(p: usize, n: usize, w: bool) -> bool {
        HostUser::check(p, n, w)
    }
    fn check(p: usize, n: usize, w: bool) -> bool {
        HostUser::check(p, n, w)
    }
    fn load(p: usize, b: &mut [u8]) -> Result<(), isize> {
        HostUser::load(p, b)
    }
    fn store(p: usize, b: &[u8]) -> Result<(), isize> {
        HostUser::store(p, b)
    }
    fn path(p: usize, b: &mut [u8]) -> Result<&str, isize> {
        HostUser::path(p, b)
    }
    fn console_write(_: &[u8]) {
        unreachable!()
    }
    fn fsize_limit() -> usize {
        16
    }
}

#[test]
fn resident_ram_vector_snapshot_partial_faults_and_atime() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    macro_rules! call {
        ($id:expr, $a:expr) => {
            f.syscall::<HostUser, _>(&mut fs, $id, $a)
        };
    }
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/v-io\0").unwrap();
    HostUser::store(64, b"abcd").unwrap();
    assert_eq!(call!(56, [cwd, 16, 0o102, 0o600, 0, 0]), 3);
    assert_eq!(call!(23, [3, 0, 0, 0, 0, 0]), 4);
    let entry = |i: usize, p: usize, n: usize| {
        HostUser::store(256 + 16 * i, &p.to_le_bytes()).unwrap();
        HostUser::store(264 + 16 * i, &n.to_le_bytes()).unwrap();
    };
    entry(0, 64, 2);
    entry(1, usize::MAX, 0);
    for (addr, n) in [(1023, 2), (65, 15), (65, usize::MAX), (usize::MAX, 1)] {
        entry(2, addr, n);
        assert_eq!(
            f.resident_ram::<ResidentUser>(66, [3, 256, 3, 0, 0, 0], || Some((10, 0))),
            Ok(None)
        );
        assert_eq!(call!(62, [4, 0, 2, 0, 0, 0]), 0);
    }
    entry(2, 66, 2);
    assert_eq!(
        f.resident_ram::<ResidentUser>(66, [3, 256, 3, 0, 0, 0], || Some((10, 0))),
        Ok(Some(4))
    );
    assert_eq!(call!(62, [4, 0, 1, 0, 0, 0]), 4);
    assert_eq!(call!(62, [3, 0, 0, 0, 0, 0]), 0);
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [4, 1023, 4, 0, 0, 0], || Some((20, 0))),
        Ok(None)
    );
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [3, 128, 2, 0, 0, 0], || Some((20, 0))),
        Ok(Some(2))
    );
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [4, 130, 5, 0, 0, 0], || Some((21, 0))),
        Ok(Some(2))
    );
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [4, 132, 1, 0, 0, 0], || Some((22, 0))),
        Ok(Some(0))
    );
    USER.with_borrow(|b| assert_eq!(&b[128..132], b"abcd"));
    assert_eq!(call!(80, [4, 512, 0, 0, 0, 0]), 0);
    assert!(user_word(584) >= 20);
    assert_eq!(user_word(600), 10);

    // Offsets belong to the positioned request, never to the dup pair.
    let mut io =
        |op, p, n, off| f.resident_ram::<ResidentUser>(op, [3, p, n, off, 0, 0], || Some((22, 1)));
    assert_eq!(io(67, 128, 2, usize::MAX), Ok(None));
    assert_eq!(io(68, 64, 4, 13), Ok(None)); // RLIMIT_FSIZE
    assert_eq!(io(68, 64, 4, 4), Ok(Some(4)));
    assert_eq!(io(67, 132, 6, 5), Ok(Some(3)));
    USER.with_borrow(|b| assert_eq!(&b[132..135], b"bcd"));
    entry(0, 64, 2);
    entry(1, 66, 2);
    assert_eq!(io(70, 256, 2, 8), Ok(Some(4)));
    // The first read overwrites the address of the second iovec.
    entry(0, 272, 2);
    entry(1, 144, 3);
    assert_eq!(io(69, 256, 2, 8), Ok(Some(4)));
    USER.with_borrow(|b| {
        assert_eq!(&b[272..274], b"ab");
        assert_eq!(&b[144..146], b"cd");
    });
    entry(0, 148, 2);
    entry(1, 1023, 3);
    HostUser::store(148, b"XX").unwrap();
    assert_eq!(io(65, 256, 2, 0), Ok(None));
    USER.with_borrow(|b| assert_eq!(&b[148..150], b"XX"));
    assert_eq!(call!(62, [4, 0, 1, 0, 0, 0]), 4);
    entry(1, 150, 2);
    assert_eq!(
        f.resident_ram::<ResidentUser>(65, [4, 256, 2, 0, 0, 0], || Some((22, 2))),
        Ok(Some(4))
    );
    USER.with_borrow(|b| assert_eq!(&b[148..152], b"abcd"));
    assert_eq!(call!(62, [3, 0, 1, 0, 0, 0]), 8);
    assert_eq!(call!(62, [4, 4, 0, 0, 0, 0]), 4);
    assert_eq!(call!(56, [cwd, 16, 0o2001, 0, 0, 0]), 5);
    assert_eq!(
        f.resident_ram::<ResidentUser>(66, [5, 256, 3, 0, 0, 0], || Some((23, 0))),
        Ok(None)
    );
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [5, 128, 2, 0, 0, 0], || Some((23, 0))),
        Ok(None)
    );
    assert_eq!(call!(26, [0, 0, 0, 0, 0, 0]), 6);
    assert_eq!(call!(27, [6, 16, 3, 0, 0, 0]), 1);
    assert_eq!(
        f.resident_ram::<ResidentUser>(63, [4, 128, 2, 0, 0, 0], || Some((24, 0))),
        Ok(None)
    );
    assert_eq!(
        f.resident_ram::<ResidentUser>(66, [3, 256, 3, 0, 0, 0], || Some((24, 0))),
        Ok(None)
    );
    assert_eq!(call!(62, [4, 0, 1, 0, 0, 0]), 4);
}

#[test]
fn plain_ram_writes_keep_dup_offsets_and_defer_special_cases() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/ram-write\0").unwrap();
    HostUser::store(64, b"abcd").unwrap();
    let open = |f: &mut vfs::FileState, fs: &mut Ext4<'_, Image>, flags| {
        f.syscall::<HostUser, _>(fs, 56, [cwd, 16, flags, 0o600, 0, 0])
    };
    assert_eq!(open(&mut f, &mut fs, 0o102), 3);
    assert_eq!(f.syscall::<HostUser, _>(&mut fs, 23, [3, 0, 0, 0, 0, 0]), 4);
    assert_eq!(f.try_ram_write::<HostUser>(3, 64, 2), Ok(Some(2)));
    assert_eq!(f.try_ram_write::<HostUser>(4, usize::MAX, 2), Err(-14));
    assert_eq!(f.try_ram_write::<HostUser>(4, 66, 2), Ok(Some(2)));
    assert_eq!(f.syscall::<HostUser, _>(&mut fs, 62, [3, 0, 1, 0, 0, 0]), 4);
    assert_eq!(open(&mut f, &mut fs, 0o2001), 5);
    assert_eq!(f.try_ram_write::<HostUser>(5, 64, 1), Ok(None));
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [5, 64, 1, 0, 0, 0]),
        1
    );
    assert_eq!(open(&mut f, &mut fs, 0), 6);
    assert_eq!(f.try_ram_write::<HostUser>(6, 64, 1), Ok(None));
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 63, [6, 96, 8, 0, 0, 0]),
        5
    );
    USER.with_borrow(|b| assert_eq!(&b[96..101], b"abcda"));
    assert_eq!(f.syscall::<HostUser, _>(&mut fs, 26, [0, 0, 0, 0, 0, 0]), 7);
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 27, [7, 16, 2, 0, 0, 0]),
        1
    );
    assert_eq!(f.try_ram_write::<HostUser>(3, 64, 1), Ok(None));
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [3, 64, 1, 0, 0, 0]),
        1
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 63, [7, 112, 64, 0, 0, 0]),
        16
    );
}

// 文件长度落在第二页中间，因而一次测试能覆盖三种边界。最后半页
// 扩容时需要清零，越过整页的访问应失败，已有映射还要经受路径删除。
#[test]
fn shared_mapping_consistency_truncate_drop_caches_and_unlink() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(10).unwrap();
    let cwd = -100isize as usize;
    HostUser::store(16, b"/tmp/shared-consistency\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 16, 0o102, 0o600, 0, 0]) as usize;
    assert_eq!(fd, 3);
    // Extend to 1.5 pages (6144 bytes) and write distinct bytes on page 0 and page 1.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [fd, 6144, 0, 0, 0, 0]),
        0
    );
    HostUser::store(64, b"HEAD").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 68, [fd, 64, 4, 0, 0, 0]),
        4
    );
    HostUser::store(64, b"TAIL").unwrap();
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 68, [fd, 64, 4, 5000, 0, 0]),
        4
    );
    // Two MAP_SHARED aliases must share the exact same physical page identity & address.
    let map_a = f.map_source(&mut fs, fd, true, true).unwrap();
    let map_b = f.map_source(&mut fs, fd, true, true).unwrap();
    assert_eq!(map_a.identity(), map_b.identity());
    let p0_a = map_a.pin_page(0, |_, _, _| unreachable!()).unwrap();
    let p0_b = map_b.pin_page(0, |_, _, _| unreachable!()).unwrap();
    assert_eq!(p0_a.address(), p0_b.address());
    let p1_a = map_a.pin_page(4096, |_, _, _| unreachable!()).unwrap();
    // Past-EOF page must return -6 (ENXIO -> SIGBUS).
    assert_eq!(
        map_a.pin_page(8192, |_, _, _| unreachable!()).unwrap_err(),
        -6
    );
    // Mutating through the mapped page is immediately visible via read() and map_b.
    unsafe {
        let ptr = p0_a.address() as *mut u8;
        core::ptr::copy_nonoverlapping(b"MMAP".as_ptr(), ptr, 4);
        // Dirty the past-EOF tail on page 1 (offset 6144..8192) to verify zeroing on growth.
        let tail = (p1_a.address() as *mut u8).add(2048);
        core::ptr::write_bytes(tail, 0xAB, 64);
    }
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 67, [fd, 128, 4, 0, 0, 0]),
        4
    );
    USER.with_borrow(|b| assert_eq!(&b[128..132], b"MMAP"));
    // drop_caches (3 = pagecache + dentries) must NOT evict or corrupt pinned RAM mappings.
    HostUser::store(200, b"/proc/sys/vm/drop_caches\0").unwrap();
    HostUser::store(256, b"3\n").unwrap();
    let dc = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 200, 1, 0, 0, 0]) as usize;
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 64, [dc, 256, 2, 0, 0, 0]),
        2
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [dc, 0, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 67, [fd, 128, 4, 0, 0, 0]),
        4
    );
    USER.with_borrow(|b| assert_eq!(&b[128..132], b"MMAP"));
    // Re-extending file past 6144 must zero the dirty tail (no historical dirty data leak).
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [fd, 8192, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 67, [fd, 128, 16, 6144, 0, 0]),
        16
    );
    USER.with_borrow(|b| assert_eq!(&b[128..144], &[0u8; 16]));
    // Shrinking to 2048 must signal truncation at page 1 (4096) and zero 2048..4096 on page 0.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 46, [fd, 2048, 0, 0, 0, 0]),
        0
    );
    let trunc = f.take_file_truncation().unwrap();
    assert_eq!(vfs::FileIdentity::Ram(trunc.0), map_a.identity());
    assert_eq!(trunc.1, 4096);
    assert_eq!(
        map_a.pin_page(4096, |_, _, _| unreachable!()).unwrap_err(),
        -6
    );
    // Unlink and close fd: mappings stay valid until released.
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 35, [cwd, 16, 0, 0, 0, 0]),
        0
    );
    assert_eq!(
        f.syscall::<HostUser, _>(&mut fs, 57, [fd, 0, 0, 0, 0, 0]),
        0
    );
    let mut buf = [0u8; 4096];
    map_b
        .read_page(0, &mut buf, |_, _, _| unreachable!())
        .unwrap();
    assert_eq!(&buf[..4], b"MMAP");
    assert_eq!(&buf[2048..2064], &[0u8; 16]);
    // Release pins and mappings cleanly.
    map_a.release_page(p0_a);
    map_a.release_page(p1_a);
    map_b.release_page(p0_b);
    f.release_mapping(&map_a);
    f.release_mapping(&map_b);
}

// 目标缓冲区先填非零值，以便同时检查两件事。请求范围内的空洞必须
// 真的写入零，范围外的哨兵字节必须保持原值。
#[test]
fn ram_fast_raw_vector_lseek_sync_stat_and_deferred_partial_zeroing() {
    use vfs::User;
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut f = FILES.lock().unwrap_or_else(|e| e.into_inner());
    f.reset(&mut fs, ext4::ROOT);
    f.select_process(77).unwrap();
    let cwd = -100isize as usize;

    // Verify fast_copy_bytes / fast_zero_bytes across all 64 alignment pairs and edge lengths.
    let mut src = [0u8; 4128];
    for (i, b) in src.iter_mut().enumerate() {
        *b = (i.wrapping_mul(37).wrapping_add(11)) as u8;
    }
    for src_off in 0..8usize {
        for dst_off in 0..8usize {
            for &len in &[
                0usize, 1, 7, 8, 15, 16, 23, 31, 32, 39, 40, 63, 64, 95, 129, 1024,
            ] {
                let mut dst = [0xAAu8; 1056];
                unsafe {
                    vfs::fast_copy_bytes(
                        src.as_ptr().add(src_off),
                        dst.as_mut_ptr().add(dst_off),
                        len,
                    );
                }
                assert!(dst[..dst_off].iter().all(|&b| b == 0xAA));
                assert_eq!(&dst[dst_off..dst_off + len], &src[src_off..src_off + len]);
                assert!(dst[dst_off + len..].iter().all(|&b| b == 0xAA));
                unsafe {
                    vfs::fast_zero_bytes(dst.as_mut_ptr().add(dst_off), len);
                }
                assert!(dst[..dst_off].iter().all(|&b| b == 0xAA));
                assert!(dst[dst_off..dst_off + len].iter().all(|&b| b == 0));
                assert!(dst[dst_off + len..].iter().all(|&b| b == 0xAA));
            }
        }
    }

    // Create a RAM file in /tmp, write mid-page first to test deferred partial zeroing.
    HostUser::store(0, b"/tmp/iozone_fast_raw\0").unwrap();
    let fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0o102, 0o644, 0, 0]) as usize;
    let payload = [0x5Au8; 1024];
    assert_eq!(
        unsafe {
            f.try_ram_write_raw(
                fd,
                payload.as_ptr(),
                payload.len(),
                Some(1024),
                usize::MAX,
                || Some((1000, 1)),
            )
        },
        Ok(Some(1024))
    );
    // Prefix 0..1024 must be zeroed (never exposing stale page bytes).
    let mut out = [0xFFu8; 2048];
    assert_eq!(
        unsafe { f.try_ram_read_raw(fd, out.as_mut_ptr(), 2048, Some(0), || Some((1001, 2))) },
        Ok(Some(2048))
    );
    assert!(out[..1024].iter().all(|&b| b == 0));
    assert!(out[1024..2048].iter().all(|&b| b == 0x5A));

    // Sparse hole read across page boundary + lseek SEEK_SET/CUR/END + fsync + resident_stat.
    assert_eq!(
        unsafe {
            f.try_ram_write_raw(
                fd,
                payload.as_ptr(),
                512,
                Some(8192 + 512),
                usize::MAX,
                || Some((1002, 3)),
            )
        },
        Ok(Some(512))
    );
    let mut hole = [0xEEu8; 2048];
    assert_eq!(
        unsafe { f.try_ram_read_raw(fd, hole.as_mut_ptr(), 2048, Some(4096), || Some((1003, 4))) },
        Ok(Some(2048))
    );
    assert!(hole.iter().all(|&b| b == 0));

    assert_eq!(f.try_ram_lseek(fd, 0, 2), Ok(Some(8192 + 1024)));
    assert_eq!(f.try_ram_lseek(fd, -1024, 1), Ok(Some(8192)));
    assert_eq!(f.try_ram_lseek(fd, 512, 0), Ok(Some(512)));
    assert_eq!(f.try_ram_lseek(fd, -1, 0), Err(-22));
    assert_eq!(f.try_ram_sync(fd), Ok(Some(0)));
    let st = f.resident_stat(fd).expect("RAM file resident_stat");
    assert_eq!(
        u64::from_le_bytes(st[48..56].try_into().unwrap()),
        8192 + 1024
    );

    // Vector raw write + vector raw read across two slices.
    let mut v1 = [0x11u8; 300];
    let mut v2 = [0x22u8; 724];
    let write_slices = [(v1.as_mut_ptr(), v1.len()), (v2.as_mut_ptr(), v2.len())];
    assert_eq!(
        unsafe {
            f.try_ram_vector_raw(
                fd,
                &write_slices,
                true,
                Some(4096 - 100),
                usize::MAX,
                || Some((1004, 5)),
            )
        },
        Ok(Some(1024))
    );
    let mut r1 = [0u8; 300];
    let mut r2 = [0u8; 724];
    let read_slices = [(r1.as_mut_ptr(), r1.len()), (r2.as_mut_ptr(), r2.len())];
    assert_eq!(
        unsafe {
            f.try_ram_vector_raw(
                fd,
                &read_slices,
                false,
                Some(4096 - 100),
                usize::MAX,
                || Some((1005, 6)),
            )
        },
        Ok(Some(1024))
    );
    assert_eq!(r1, v1);
    assert_eq!(r2, v2);

    // RLIMIT_FSIZE overflow must return Ok(None) so full path clips & sends SIGXFSZ.
    assert_eq!(
        unsafe { f.try_ram_write_raw(fd, payload.as_ptr(), 1024, Some(0), 512, || None) },
        Ok(None)
    );

    // An invalid fd must never match the empty cache or seek via slot zero.
    let mut empty = vfs::FastRamFd::EMPTY;
    assert_eq!(f.fast_ram_lseek(&mut empty, usize::MAX, 0, 0), Err(-9));
    assert_eq!(f.fast_ram_sync(&mut empty, usize::MAX), Err(-9));
    // Batch-cached FastRamFd across repeated seek/write/read/vector/sync & fd switch.
    let mut cache = vfs::FastRamFd::EMPTY;
    assert_eq!(f.fast_ram_lseek(&mut cache, fd, 0, 0), Ok(Some(0)));
    assert_eq!(
        unsafe {
            f.fast_ram_write_raw(
                &mut cache,
                fd,
                payload.as_ptr(),
                1024,
                None,
                usize::MAX,
                || Some((2000, 1)),
            )
        },
        Ok(Some(1024))
    );
    assert_eq!(f.fast_ram_lseek(&mut cache, fd, 0, 1), Ok(Some(1024)));
    assert_eq!(f.fast_ram_lseek(&mut cache, fd, 0, 0), Ok(Some(0)));
    let mut back = [0u8; 1024];
    assert_eq!(
        unsafe {
            f.fast_ram_read_raw(&mut cache, fd, back.as_mut_ptr(), 1024, None, || {
                Some((2001, 2))
            })
        },
        Ok(Some(1024))
    );
    assert_eq!(back, payload);
    assert_eq!(f.fast_ram_sync(&mut cache, fd), Ok(Some(0)));

    // Open second file O_RDONLY: seek & read hit fast path, write must fall back.
    let ro_fd = f.syscall::<HostUser, _>(&mut fs, 56, [cwd, 0, 0, 0, 0, 0]) as usize;
    assert_eq!(f.fast_ram_lseek(&mut cache, ro_fd, 0, 0), Ok(Some(0)));
    let mut ro_buf = [0u8; 64];
    assert_eq!(
        unsafe {
            f.fast_ram_read_raw(&mut cache, ro_fd, ro_buf.as_mut_ptr(), 64, None, || {
                Some((2002, 3))
            })
        },
        Ok(Some(64))
    );
    assert_eq!(&ro_buf[..], &payload[..64]);
    assert_eq!(
        unsafe {
            f.fast_ram_write_raw(
                &mut cache,
                ro_fd,
                payload.as_ptr(),
                64,
                None,
                usize::MAX,
                || Some((2003, 4)),
            )
        },
        Ok(None)
    );
}

// Adapt the synthetic address space to the same scatter/gather interface
// as the kernels. Snapshot the iovecs before exposing any output pointers.
impl vfs::FileState {
    fn resident_ram<U: vfs::User>(
        &mut self,
        op: usize,
        [fd, ptr, len, pos, ..]: [usize; 6],
        timestamp: impl FnOnce() -> Option<(i64, u32)>,
    ) -> Result<Option<usize>, isize> {
        let write = matches!(op, 64 | 66 | 68 | 70);
        let off = (op >= 67).then_some(pos as i64);
        if len == 0 || off.is_some_and(|x| x < 0) {
            return Ok(None);
        }
        let mut parts = Vec::new();
        if matches!(op, 65 | 66 | 69 | 70) {
            if len > 8 || !U::independent_ram_buffer(ptr, len * 16, false) {
                return Ok(None);
            }
            let mut entries = [[0; 16]; 8];
            U::load(ptr, entries[..len].as_flattened_mut())?;
            for e in &entries[..len] {
                parts.push((
                    usize::from_le_bytes(e[..8].try_into().unwrap()),
                    usize::from_le_bytes(e[8..].try_into().unwrap()),
                ));
            }
        } else {
            parts.push((ptr, len));
        }
        let mut left = vfs::RESIDENT_FILE_BYTES;
        for &(p, n) in &parts {
            if n > left || (n != 0 && !U::independent_ram_buffer(p, n, !write)) {
                return Ok(None);
            }
            left -= n;
        }
        if matches!(op, 63 | 64) && self.resident_device_fd(fd, len, write) {
            if !write {
                U::store(ptr, &vec![0; len])?;
            }
            return Ok(Some(len));
        }
        USER.with_borrow_mut(|buf| {
            let mut slices = Vec::new();
            let base = buf.as_mut_ptr();
            for (p, n) in parts {
                if n == 0 {
                    continue;
                }
                if p.checked_add(n).is_none_or(|e| e > buf.len()) {
                    return Ok(None);
                }
                slices.push((base.wrapping_add(p), n));
            }
            let mut cache = vfs::FastRamFd::EMPTY;
            // SAFETY: all slices refer to checked ranges of the exclusively
            // borrowed mock memory. The file store is separate.
            unsafe {
                self.fast_ram_vector_raw(
                    &mut cache,
                    fd,
                    &slices,
                    write,
                    off,
                    U::fsize_limit(),
                    timestamp,
                )
            }
        })
    }
}
