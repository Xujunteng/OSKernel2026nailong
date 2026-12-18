// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the single-CPU sysfs view through the shared RV/LA VFS.
use super::{Ext4, FILES, HostUser, RAM, USER, ext4, sample, user_word, vfs};
use vfs::User;

const CWD: usize = -100isize as usize;
const CPU: &str = "/sys/devices/system/cpu";
const O_DIRECTORY: usize = 0o200000;

fn run(test: impl FnOnce(&mut dyn FnMut(usize, [usize; 6]) -> isize)) {
    // Both ports supply a VM provider, which makes /sys visible. Serialize
    // access to the shared RAM pool with the rest of the host suite.
    static SYS_FILES: std::sync::Mutex<vfs::FileState> = std::sync::Mutex::new(
        vfs::FileState::new(&RAM).with_vm_memory(vfs::memory::MemoryPages::default),
    );
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let _guard = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut files = SYS_FILES.lock().unwrap_or_else(|e| e.into_inner());
    files.reset(&mut fs, ext4::ROOT);
    files.select_process(2).unwrap();
    test(&mut |id, args| files.syscall::<HostUser, _>(&mut fs, id, args));
}

fn path(name: &str) -> usize {
    HostUser::store(16, format!("{name}\0").as_bytes()).unwrap();
    16
}

#[test]
fn cpu_directories_enumerate_one_cpu_and_resolve_parents() {
    run(|call| {
        for (dir, names) in [
            (
                CPU,
                &[
                    ".", "..", "cpu0", "offline", "online", "possible", "present",
                ][..],
            ),
            ("/sys/devices/system/cpu/cpu0", &[".", ".."][..]),
        ] {
            let fd = call(56, [CWD, path(dir), O_DIRECTORY, 0, 0, 0]);
            assert!(fd >= 3, "open {dir}: {fd}");
            let fd = fd as usize;
            let mut found = Vec::new();
            // One dirent per read, so the next call must resume at its cookie.
            for _ in 0..names.len() {
                let n = call(61, [fd, 256, 32, 0, 0, 0]);
                assert!(n >= 24, "getdents64 {dir}: {n}, saw {found:?}");
                let (kind, name) = USER.with_borrow(|u| {
                    let entry = &u[256..256 + n as usize];
                    let name = std::ffi::CStr::from_bytes_until_nul(&entry[19..]).unwrap();
                    (entry[18], name.to_str().unwrap().to_owned())
                });
                assert_eq!(call(79, [fd, path(&name), 384, 0, 0, 0]), 0);
                assert_eq!(user_word(256), user_word(384 + 8), "{dir}/{name}");
                let directory = matches!(name.as_str(), "." | ".." | "cpu0");
                assert_eq!(kind, if directory { 4 } else { 8 });
                let mode = if directory { 0o40555 } else { 0o100444 };
                assert_eq!(user_word(384 + 16) as u32, mode);
                found.push(name);
            }
            assert_eq!(call(61, [fd, 256, 32, 0, 0, 0]), 0);
            found.sort();
            assert_eq!(found, names);
            assert_eq!(call(63, [fd, 256, 1, 0, 0, 0]), -21); // EISDIR
            assert_eq!(call(50, [fd, 0, 0, 0, 0, 0]), 0);
            assert_eq!(call(17, [256, 128, 0, 0, 0, 0]), dir.len() as isize + 1);
            USER.with_borrow(|u| assert_eq!(&u[256..256 + dir.len()], dir.as_bytes()));
            assert_eq!(call(57, [fd, 0, 0, 0, 0, 0]), 0);
        }
        assert_eq!(call(56, [CWD, path("online"), 0, 0, 0, 0]), -2);
        assert_eq!(call(56, [CWD, path("../cpu1"), O_DIRECTORY, 0, 0, 0]), -2);
        assert_eq!(call(49, [path(".."), 0, 0, 0, 0, 0]), 0);
        assert_eq!(call(17, [256, 128, 0, 0, 0, 0]), CPU.len() as isize + 1);
        USER.with_borrow(|u| assert_eq!(&u[256..256 + CPU.len()], CPU.as_bytes()));
    });
}

#[test]
fn cpu_lists_are_read_only_and_report_no_offline_cpus() {
    run(|call| {
        for name in ["possible", "present", "online", "offline"] {
            let file = format!("{CPU}/{name}");
            let expected = if name == "offline" { "\n" } else { "0\n" };
            assert_eq!(call(56, [CWD, path(&file), 1, 0, 0, 0]), -30, "{file}");
            let fd = call(56, [CWD, path(&file), 0, 0, 0, 0]);
            assert!(fd >= 3, "open {file}: {fd}");
            let fd = fd as usize;
            assert_eq!(call(80, [fd, 384, 0, 0, 0, 0]), 0);
            assert_eq!(user_word(384 + 48), 4096);
            let link = format!("/proc/self/fd/{fd}");
            assert_eq!(
                call(78, [CWD, path(&link), 256, 128, 0, 0]),
                file.len() as isize
            );
            USER.with_borrow(|u| assert_eq!(&u[256..256 + file.len()], file.as_bytes()));
            for byte in expected.bytes() {
                assert_eq!(call(63, [fd, 256, 1, 0, 0, 0]), 1);
                USER.with_borrow(|u| assert_eq!(u[256], byte));
            }
            assert_eq!(call(63, [fd, 256, 1, 0, 0, 0]), 0);
            assert_eq!(call(57, [fd, 0, 0, 0, 0, 0]), 0);
        }
    });
}
