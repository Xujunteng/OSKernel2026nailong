// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the actual syscall dispatch and lifecycle tables on a synthetic EXT4.
use super::{Ext4, FILES, HostUser, Image, USER, linux_credentials::Credentials, sample, vfs};
use vfs::User;

const CWD: usize = -100isize as usize;

struct Test<'a> {
    v: &'a mut vfs::FileState,
    fs: Ext4<'a, Image>,
}

fn run(body: impl FnOnce(&mut Test<'_>)) {
    let mut image = sample();
    super::put16(&mut image.0, 8192 + 256, 0o40755); // Searchable root for delegated opens.
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut v = FILES.lock().unwrap_or_else(|e| e.into_inner());
    v.reset(&mut fs, 2);
    v.select_process(11).unwrap();
    body(&mut Test { v: &mut v, fs });
}

fn text(at: usize, value: &str) {
    HostUser::store(at, value.as_bytes()).unwrap();
    HostUser::store(at + value.len(), &[0]).unwrap();
}

impl Test<'_> {
    fn syscall(&mut self, id: usize, args: [usize; 6]) -> isize {
        self.v.syscall::<HostUser, _>(&mut self.fs, id, args)
    }
    fn mkdir(&mut self, path: &str) {
        text(16, path);
        assert_eq!(
            self.syscall(34, [CWD, 16, 0o755, 0, 0, 0]),
            0,
            "mkdir {path}"
        );
    }
    fn rmdir(&mut self, path: &str) -> isize {
        text(16, path);
        self.syscall(35, [CWD, 16, 0x200, 0, 0, 0])
    }
    fn mount(&mut self, path: &str, kind: &str, options: &str) -> isize {
        text(16, path);
        text(128, kind);
        text(160, options);
        self.syscall(40, [128, 16, 128, 0, 160, 0])
    }
    fn open(&mut self, path: &str, flags: usize) -> isize {
        text(16, path);
        self.syscall(56, [CWD, 16, flags, 0o666, 0, 0])
    }
    fn close(&mut self, fd: isize) {
        assert_eq!(self.syscall(57, [fd as usize, 0, 0, 0, 0, 0]), 0);
    }
    fn read(&mut self, path: &str) -> String {
        let fd = self.open(path, 0);
        assert!(fd >= 3, "open {path}: {fd}");
        let mut buf = Vec::new();
        loop {
            let n = self.syscall(63, [fd as usize, 256, 13, 0, 0, 0]);
            assert!(n >= 0, "read {path}: {n}");
            if n == 0 {
                break;
            }
            USER.with_borrow(|user| buf.extend_from_slice(&user[256..256 + n as usize]));
            assert!(buf.len() < 4096);
        }
        self.close(fd);
        String::from_utf8(buf).unwrap()
    }
    fn write_fd(&mut self, fd: isize, data: &str) -> isize {
        text(256, data);
        self.syscall(64, [fd as usize, 256, data.len(), 0, 0, 0])
    }
    fn write(&mut self, path: &str, data: &str) -> isize {
        let fd = self.open(path, 0o1101);
        if fd < 0 {
            return fd;
        }
        let result = self.write_fd(fd, data);
        self.close(fd);
        result
    }
    fn unified(&mut self) {
        self.mkdir("/tmp/cg");
        assert_eq!(self.mount("/tmp/cg", "cgroup2", ""), 0);
    }
}

#[test]
fn membership_inherits_through_workers_and_ends_at_real_exit() {
    run(|t| {
        assert!(t.read("/proc/cgroups").contains("memory\t0\t1\t1\n"));
        assert!(!t.v.cgroup_memory_active());
        t.unified();
        assert!(t.read("/proc/self/mounts").contains(" /tmp/cg cgroup2 rw"));
        assert!(
            t.read("/proc/self/mountinfo")
                .contains(" - cgroup2 cgroup2 rw")
        );
        text(16, "/tmp/cg");
        assert_eq!(t.syscall(43, [16, 256, 0, 0, 0, 0]), 0);
        USER.with_borrow(|b| assert_eq!(&b[256..260], &0x63677270u32.to_le_bytes()));
        assert_eq!(t.read("/tmp/cg/cgroup.controllers"), "cpuset memory\n");
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/a/b");
        assert_eq!(t.write("/tmp/cg/a/b/cgroup.procs", "999"), -3);
        assert_eq!(t.write("/tmp/cg/a/b/cgroup.procs", "-1"), -22);
        assert_eq!(t.write("/tmp/cg/a/b/cgroup.procs", "0\n"), 2);
        t.v.clone_files(11, 11, 12, true, true, true).unwrap();
        t.v.clone_files(11, 12, 13, false, false, false).unwrap();
        assert_eq!(t.read("/proc/13/cgroup"), "0::/a/b\n");
        assert_eq!(t.read("/tmp/cg/a/cgroup.events"), "populated 1\n");
        assert_eq!(t.read("/tmp/cg/a/b/cgroup.procs"), "11\n13\n");
        assert_eq!(t.read("/tmp/cg/a/b/cgroup.threads"), "11\n12\n13\n");
        assert_eq!(t.rmdir("/tmp/cg/a/b"), -16);
        assert_eq!(t.write("/tmp/cg/cgroup.procs", "12"), 2);
        assert_eq!(t.read("/tmp/cg/cgroup.threads"), "11\n12\n");
        t.v.exit_process(13);
        t.v.select_process(11).unwrap();
        assert_eq!(t.read("/tmp/cg/a/cgroup.events"), "populated 0\n");
        assert_eq!(t.rmdir("/tmp/cg/a"), -16);
        let dead = t.open("/tmp/cg/a/b/cgroup.procs", 2);
        assert!(dead >= 3);
        assert_eq!(t.rmdir("/tmp/cg/a/b"), 0);
        t.mkdir("/tmp/cg/a/b");
        assert_eq!(t.write_fd(dead, "0"), -19);
        t.close(dead);
        t.v.fork_process(11, 13).unwrap();
        assert_eq!(t.read("/proc/13/cgroup"), "0::/\n");
        assert_eq!(t.rmdir("/tmp/cg/a/b"), 0);
        assert_eq!(t.rmdir("/tmp/cg/a"), 0);
        text(16, "/tmp/cg");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert!(!t.v.cgroup_memory_active());
        assert_eq!(t.open("/tmp/cg/cgroup.procs", 0), -2);
    });
}

#[test]
fn delegation_uses_open_credentials_at_common_ancestor() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/b");
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
        text(16, "/tmp/cg/b/cgroup.procs");
        assert_eq!(t.syscall(54, [CWD, 16, 65534, usize::MAX, 0, 0]), 0);
        let mut nobody = Credentials::ROOT;
        nobody.uid.fs = 65534;
        nobody.uid.effective = 65534;
        nobody.effective = 0;
        t.v.credentials = nobody;
        assert_eq!(t.open("/tmp/cg/cgroup.procs", 1), -13);
        let fd = t.open("/tmp/cg/b/cgroup.procs", 2);
        assert!(fd >= 3);
        t.v.credentials = Credentials::ROOT;
        assert_eq!(t.write_fd(fd, "0"), -13);
        assert_eq!(t.read("/proc/self/cgroup"), "0::/a\n");
        text(16, "/tmp/cg/cgroup.procs");
        assert_eq!(t.syscall(54, [CWD, 16, 65534, usize::MAX, 0, 0]), 0);
        assert_eq!(t.write_fd(fd, "0"), 1);
        assert_eq!(t.read("/proc/self/cgroup"), "0::/b\n");
        t.close(fd);
    });
}

#[test]
fn subtree_enablement_and_resident_bytes_follow_migration() {
    run(|t| {
        t.unified();
        assert!(t.v.cgroup_memory_active());
        t.mkdir("/tmp/cg/a");
        assert_eq!(t.open("/tmp/cg/a/memory.current", 0), -2);
        assert_eq!(t.write("/tmp/cg/a/cgroup.subtree_control", "+memory"), -2);
        assert_eq!(
            t.write("/tmp/cg/cgroup.subtree_control", "+memory +bad"),
            -22
        );
        assert_eq!(t.open("/tmp/cg/a/memory.current", 0), -2);
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
        assert_eq!(t.write("/tmp/cg/a/cgroup.subtree_control", "+memory"), 7);
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), -16);
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "-memory"), -16);
        t.mkdir("/tmp/cg/a/b");
        assert_eq!(t.write("/tmp/cg/a/b/cgroup.procs", "0"), 1);
        assert_eq!(
            t.write("/tmp/cg/a/b/cgroup.subtree_control", "+memory"),
            -16
        );
        t.v.clone_files(11, 11, 12, true, true, true).unwrap();
        t.v.fork_process(11, 13).unwrap();
        let fd = t.open("/tmp/cg/a/memory.current", 0);
        assert_eq!(t.syscall(63, [fd as usize, 256, 16, 0, 0, 0]), -61);
        t.v.begin_lazy_proc();
        assert_eq!(
            t.v.syscall_may_block::<HostUser, _>(
                &mut t.fs,
                63,
                [fd as usize, 256, 16, 0, 0, 0],
                11
            ),
            None
        );
        assert!(t.v.take_needs_proc_retry());
        t.v.cgroup_set_memory(11, 4096, 8192);
        t.v.cgroup_set_memory(13, 8192, 0);
        t.v.mark_proc_fresh();
        assert_eq!(t.syscall(63, [fd as usize, 256, 16, 0, 0, 0]), 6);
        USER.with_borrow(|b| assert_eq!(&b[256..262], b"20480\n"));
        t.close(fd);
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 12288\nfile 8192\n");
        assert_eq!(t.write("/tmp/cg/cgroup.procs", "13"), 2);
        assert_eq!(t.read("/tmp/cg/a/b/memory.current"), "12288\n");
        t.v.cgroup_set_memory(11, 0, 4096);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "4096\n");
        assert_eq!(t.write("/tmp/cg/a/cgroup.subtree_control", "-memory"), 7);
        assert_eq!(t.open("/tmp/cg/a/b/memory.current", 0), -2);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "4096\n");
    });
}

#[test]
fn legacy_hierarchies_diverge_and_empty_masks_reject_attach() {
    run(|t| {
        t.mkdir("/tmp/c");
        t.mkdir("/tmp/m");
        assert_eq!(t.mount("/tmp/c", "cgroup", "cpuset"), 0);
        assert_eq!(t.mount("/tmp/m", "cgroup", "memory"), 0);
        assert!(t.read("/proc/mounts").contains(" /tmp/c cgroup rw,cpuset "));
        assert!(t.read("/proc/self/cgroup").contains(":memory:/\n"));
        t.mkdir("/tmp/c/a");
        t.mkdir("/tmp/m/b");
        assert_eq!(t.write("/tmp/c/a/tasks", "0"), -28);
        assert_eq!(t.write("/tmp/c/a/cpuset.cpus", "1"), -22);
        assert_eq!(t.write("/tmp/c/a/cpuset.cpus", "0"), 1);
        assert_eq!(t.write("/tmp/c/a/cpuset.mems", "0"), 1);
        t.v.clone_files(11, 11, 12, true, true, true).unwrap();
        assert_eq!(t.write("/tmp/c/a/tasks", "12"), 2);
        assert_eq!(t.read("/tmp/c/a/tasks"), "12\n");
        assert_eq!(t.read("/tmp/c/tasks"), "11\n");
        assert_eq!(t.write("/tmp/c/a/cpuset.cpus", "\n"), -16);
        assert_eq!(t.write("/tmp/m/b/cgroup.procs", "0"), 1);
        t.v.cgroup_set_memory(11, 8192, 4096);
        assert_eq!(
            t.read("/tmp/m/memory.stat"),
            "cache 0\nrss 0\ntotal_cache 4096\ntotal_rss 8192\n"
        );
        assert_eq!(t.read("/tmp/m/b/memory.usage_in_bytes"), "12288\n");
        t.v.exit_task(12);
        t.v.select_process(11).unwrap();
        assert_eq!(t.read("/tmp/c/a/tasks"), "");
        assert_eq!(t.rmdir("/tmp/c/a"), 0);
        assert!(t.read("/proc/self/cgroup").contains(":memory:/b\n"));
    });
}

#[test]
fn kill_targets_live_descendants_once_and_directory_mutation_is_restricted() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/a/b");
        assert_eq!(t.write("/tmp/cg/a/forged", "1"), -1);
        assert_eq!(t.write("/tmp/cg/a/cgroup.controllers", "1"), -13);
        text(16, "/tmp/cg/a/cgroup.procs");
        assert_eq!(t.syscall(35, [CWD, 16, 0, 0, 0, 0]), -1);
        t.v.fork_process(11, 12).unwrap();
        t.v.fork_process(11, 13).unwrap();
        t.v.clone_files(13, 13, 14, true, true, true).unwrap();
        t.v.select_process(11).unwrap();
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "12"), 2);
        assert_eq!(t.write("/tmp/cg/a/b/cgroup.procs", "13"), 2);
        assert_eq!(t.write("/tmp/cg/a/cgroup.kill", "0"), -22);
        assert!(t.v.take_pending_signal().is_none());
        assert_eq!(t.write("/tmp/cg/a/cgroup.kill", "1"), 1);
        for pid in [12, 13] {
            let sig = t.v.take_pending_signal().unwrap();
            assert_eq!(sig.signo, 9);
            assert!(matches!(sig.target,vfs::SignalTarget::Pid(p) if p==pid));
        }
        assert!(t.v.take_pending_signal().is_none());
        assert_eq!(t.rmdir("/tmp/cg/a/b"), -16);
    });
}

#[test]
fn namespace_path_and_migration_scope_outlive_the_opener() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/b");
        t.mkdir("/tmp/cg/a/sub");
        t.v.fork_process(11, 12).unwrap();
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
        t.v.clone_process_files(11, 11, 13, true, false, false)
            .unwrap();
        t.v.cgroup_new_namespace(13).unwrap();
        t.v.select_process(13).unwrap();
        assert_eq!(t.read("/proc/self/cgroup"), "0::/\n");
        assert_eq!(t.read("/proc/12/cgroup"), "0::/..\n");
        t.v.fork_process(13, 14).unwrap();
        assert_eq!(t.write("/tmp/cg/a/sub/cgroup.procs", "14"), 2);
        t.v.select_process(14).unwrap();
        assert_eq!(t.read("/proc/self/cgroup"), "0::/sub\n");
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "12"), -2);
        t.v.select_process(13).unwrap();
        let fd = t.open("/tmp/cg/b/cgroup.procs", 2);
        assert!(fd >= 3);
        t.v.exit_process(13);
        t.v.select_process(11).unwrap();
        assert_eq!(t.read("/proc/14/cgroup"), "0::/a/sub\n");
        assert_eq!(t.write_fd(fd, "0"), -2);
        t.close(fd);
        assert_eq!(t.write("/tmp/cg/b/cgroup.procs", "0"), 1);
        t.v.select_process(14).unwrap();
        assert_eq!(t.read("/proc/11/cgroup"), "0::/../b\n");
    });
}

#[test]
fn rollback_and_control_files_remain_distinct_from_regular_files() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/b");
        t.mkdir("/tmp/cg/b/memory.current");
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), -17);
        assert_eq!(t.open("/tmp/cg/a/memory.current", 0), -2);
        assert_eq!(t.read("/tmp/cg/a/cgroup.controllers"), "\n");
        assert_eq!(t.rmdir("/tmp/cg/b/memory.current"), 0);
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        let fd = t.open("/tmp/cg/a/memory.current", 0);
        assert!(fd >= 3);
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "-memory"), 7);
        assert_eq!(t.syscall(63, [fd as usize, 256, 32, 0, 0, 0]), -19);
        t.close(fd);
        text(16, "/tmp/cg/a/cgroup.procs");
        text(64, "user.sample");
        text(112, "value");
        assert_eq!(t.syscall(5, [16, 64, 112, 5, 0, 0]), -95);
        text(64, "trusted.sample");
        assert_eq!(t.syscall(5, [16, 64, 112, 5, 0, 0]), 0);
        assert_eq!(t.syscall(8, [16, 64, 128, 16, 0, 0]), 5);
        USER.with_borrow(|b| assert_eq!(&b[128..133], b"value"));
        let fd = t.open("/tmp/cg/a/cgroup.procs", 2);
        assert!(fd >= 3);
        assert_eq!(t.syscall(46, [fd as usize, 8, 0, 0, 0, 0]), -22);
        assert_eq!(t.syscall(47, [fd as usize, 0, 0, 4096, 0, 0]), -95);
        assert!(matches!(
            t.v.map_source(&mut t.fs, fd as usize, false, false),
            Err(-19)
        ));
        t.close(fd);
    });
}

#[test]
fn vectored_control_write_is_atomic_and_needs_a_fresh_process_table() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/a");
        let fd = t.open("/tmp/cg/a/cgroup.procs", 1);
        assert!(fd >= 3);
        text(128, "0");
        text(160, "1");
        let vectors = |end: usize| {
            for (i, n) in [128usize, 1, end, 1].iter().enumerate() {
                HostUser::store(256 + 8 * i, &n.to_le_bytes()).unwrap();
            }
        };
        let args = [fd as usize, 256, 2, 0, 0, 0];
        vectors(1024);
        assert_eq!(t.syscall(66, args), -14);
        assert_eq!(t.read("/proc/self/cgroup"), "0::/\n");
        vectors(160);
        assert_eq!(t.syscall(66, args), -3);
        assert_eq!(t.read("/proc/self/cgroup"), "0::/\n");
        text(160, "\n");
        vectors(160);
        t.v.begin_lazy_proc();
        assert_eq!(
            t.v.syscall_may_block::<HostUser, _>(&mut t.fs, 66, args, 11),
            None
        );
        assert!(t.v.take_needs_proc_retry());
        t.v.mark_proc_fresh();
        assert_eq!(t.syscall(66, args), 2);
        assert_eq!(t.read("/proc/self/cgroup"), "0::/a\n");
        t.close(fd);
    });
}
