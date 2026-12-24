// SPDX-License-Identifier: GPL-3.0-only
//! Exercise the actual syscall dispatch and lifecycle tables on a synthetic EXT4.
//!
//! 按挂载、持有引用、分离、释放的顺序看资源计数。目录消失只能说明
//! 路径不可达，循环设备或子进程仍可能持有后端。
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
        t.v.clone_process_files(11, 11, 13, true, false, false, false)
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

#[test]
fn named_memberships_are_independent_of_controllers_and_each_other() {
    run(|t| {
        for path in ["/tmp/a", "/tmp/b", "/tmp/c", "/tmp/m"] {
            t.mkdir(path);
        }
        let subsystems = t.read("/proc/cgroups");
        assert_eq!(t.mount("/tmp/a", "cgroup", "none,name=app.test-1_A"), 0);
        assert!(!t.v.cgroup_memory_active());
        assert_eq!(t.read("/proc/cgroups"), subsystems);
        assert!(
            t.read("/proc/mounts")
                .contains(" /tmp/a cgroup rw,name=app.test-1_A ")
        );
        assert!(
            t.read("/proc/self/mountinfo")
                .contains(" - cgroup cgroup rw,name=app.test-1_A\n")
        );
        assert_eq!(t.open("/tmp/a/cpuset.cpus", 0), -2);
        assert_eq!(t.open("/tmp/a/memory.stat", 0), -2);
        assert_eq!(t.mount("/tmp/m", "cgroup", "memory"), 0);
        assert_eq!(t.mount("/tmp/c", "cgroup", "cpuset,clone_children"), 0);
        let subsystems = t.read("/proc/cgroups");
        assert_eq!(t.mount("/tmp/b", "cgroup", "name=jobs,none"), 0);
        assert_eq!(t.read("/proc/cgroups"), subsystems);
        for path in ["/tmp/a/one", "/tmp/b/two", "/tmp/c/cpu", "/tmp/m/mem"] {
            t.mkdir(path);
            assert_eq!(t.write(&format!("{path}/cgroup.procs"), "0"), 1);
        }
        let paths = t.read("/proc/self/cgroup");
        assert_eq!(paths.lines().count(), 4);
        for suffix in [
            ":name=app.test-1_A:/one",
            ":name=jobs:/two",
            ":cpuset:/cpu",
            ":memory:/mem",
        ] {
            assert!(paths.lines().any(|line| line.ends_with(suffix)), "{paths}");
        }
        t.v.clone_files(11, 11, 12, true, true, true).unwrap();
        assert_eq!(t.write("/tmp/a/tasks", "12"), 2);
        assert_eq!(t.read("/tmp/a/one/tasks"), "11\n");
        assert_eq!(t.read("/tmp/b/two/tasks"), "11\n12\n");
        t.v.clone_files(11, 12, 13, false, false, false).unwrap();
        assert!(t.read("/proc/13/cgroup").contains(":name=app.test-1_A:/\n"));
        assert_eq!(t.read("/tmp/b/two/cgroup.procs"), "11\n13\n");
        assert_eq!(t.rmdir("/tmp/a/one"), -16);
        assert_eq!(t.write("/tmp/a/cgroup.procs", "12"), 2);
        assert_eq!(t.rmdir("/tmp/a/one"), 0);
        assert_eq!(t.read("/tmp/c/cpu/tasks"), "11\n12\n13\n");
        assert_eq!(t.read("/tmp/m/mem/tasks"), "11\n12\n13\n");
        assert_eq!(t.read("/tmp/b/two/tasks"), "11\n12\n13\n");
    });
}

#[test]
fn legacy_notify_is_inherited_at_creation_and_rejects_invalid_writes() {
    run(|t| {
        t.unified();
        assert_eq!(t.open("/tmp/cg/notify_on_release", 0), -2);
        t.mkdir("/tmp/n");
        assert_eq!(t.mount("/tmp/n", "cgroup", "none,name=work"), 0);
        assert_eq!(t.read("/tmp/n/notify_on_release"), "0\n");
        assert_eq!(t.write("/tmp/n/notify_on_release", "1\n"), 2);
        t.mkdir("/tmp/n/sub");
        assert_eq!(t.write("/tmp/n/notify_on_release", "0"), 1);
        assert_eq!(t.read("/tmp/n/sub/notify_on_release"), "1\n");
        for bad in ["2", "-1", "true", "\n", "1 0"] {
            assert_eq!(t.write("/tmp/n/sub/notify_on_release", bad), -22);
        }
        t.mkdir("/tmp/n/sub/child");
        assert_eq!(t.read("/tmp/n/sub/child/notify_on_release"), "1\n");
        assert_eq!(t.read("/tmp/n/sub/child/cgroup.clone_children"), "0\n");
        assert_eq!(t.rmdir("/tmp/n/sub"), -16);
        assert_eq!(t.write("/tmp/n/sub/child/tasks", "0"), 1);
        assert_eq!(t.rmdir("/tmp/n/sub/child"), -16);
        assert_eq!(t.write("/tmp/n/tasks", "0"), 1);
        let stale = t.open("/tmp/n/sub/child/notify_on_release", 2);
        assert!(stale >= 3);
        assert_eq!(t.rmdir("/tmp/n/sub/child"), 0);
        assert_eq!(t.write_fd(stale, "1"), -19);
        t.close(stale);
        assert_eq!(t.rmdir("/tmp/n/sub"), 0);
        assert_eq!(t.read("/tmp/cg/cgroup.controllers"), "cpuset memory\n");
        assert_eq!(t.read("/tmp/cg/cgroup.procs"), "11\n");
    });
}

// 连续使用同一环境提交非法选项，随后再创建合法层级。失败路径遗留的
// 名字或层级槽会影响后续创建，即使每次错误码都正确。
#[test]
fn named_mount_validation_leaves_no_partial_hierarchy() {
    run(|t| {
        t.mkdir("/tmp/n");
        t.mkdir("/tmp/other");
        for options in [
            "none",
            "name=missing",
            "none,name",
            "none,name=",
            "none,name=a,name=b",
            "none,name=bad:name",
            "name=bad/name,none",
            "none,name=a b",
            "none,name=非",
            "none,none,name=a",
            "none,name=a,cpuset",
            "memory,none,name=b",
            "all,none,name=c",
            "none,name=a,all",
            "all,memory,name=test",
        ] {
            assert_eq!(t.mount("/tmp/n", "cgroup", options), -22, "{options}");
        }
        assert_eq!(
            t.mount("/tmp/n", "cgroup", &format!("none,name={}", "a".repeat(64))),
            -22
        );
        assert_eq!(t.mount("/tmp/n", "cgroup2", "none,name=a"), -22);
        assert_eq!(t.mount("/tmp/n", "cgroup", "none,name=a,bogus"), -2);
        assert_eq!(t.read("/proc/self/cgroup"), "");
        assert!(!t.v.cgroup_memory_active());
        let name = "a".repeat(63);
        assert_eq!(t.mount("/tmp/n", "cgroup", &format!("none,name={name}")), 0);
        assert_eq!(
            t.mount("/tmp/other", "cgroup", &format!("memory,name={name}")),
            -16
        );
        assert_eq!(t.mount("/tmp/other", "cgroup", "memory,name=accounting"), 0);
        assert!(
            t.read("/proc/self/cgroup")
                .contains(":memory,name=accounting:/\n")
        );
        assert!(
            t.read("/proc/mounts")
                .contains("rw,memory,name=accounting ")
        );
    });
}

#[test]
fn named_aliases_share_namespace_paths_until_the_last_unmount() {
    run(|t| {
        t.mkdir("/tmp/n");
        t.mkdir("/tmp/view");
        assert_eq!(t.mount("/tmp/n", "cgroup", "none,name=svc"), 0);
        t.mkdir("/tmp/n/sub");
        assert_eq!(t.write("/tmp/n/sub/tasks", "0"), 1);
        let before = t.read("/proc/self/cgroup");
        assert_eq!(t.mount("/tmp/view", "cgroup", "name=svc"), 0);
        assert_eq!(t.read("/tmp/view/sub/tasks"), "11\n");
        assert_eq!(t.read("/proc/self/cgroup"), before);
        t.v.fork_process(11, 12).unwrap();
        t.v.cgroup_new_namespace(12).unwrap();
        assert_eq!(t.write("/tmp/view/tasks", "0"), 1);
        t.v.select_process(12).unwrap();
        assert!(t.read("/proc/self/cgroup").contains(":name=svc:/\n"));
        assert!(t.read("/proc/11/cgroup").contains(":name=svc:/..\n"));
        text(16, "/tmp/n");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/view/sub/tasks"), "12\n");
        assert!(
            t.read("/proc/self/mountinfo")
                .contains(" /tmp/view rw - cgroup cgroup rw,name=svc\n")
        );
        text(16, "/tmp/view");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/proc/self/cgroup"), "");
        assert_eq!(t.mount("/tmp/n", "cgroup", "none,name=new"), 0);
        assert_eq!(t.read("/tmp/n/tasks"), "11\n12\n");
        assert!(t.read("/proc/self/cgroup").contains(":name=new:/\n"));
        assert_eq!(t.open("/tmp/n/sub", 0), -2);
    });
}

#[test]
fn lazy_unmount_releases_the_covered_dir_before_the_last_cgroup_fd() {
    run(|t| {
        t.unified();
        let fd = t.open("/tmp/cg/cgroup.procs", 0);
        assert!(fd >= 3);
        text(16, "/tmp/cg");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), -16);
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        assert_eq!(t.rmdir("/tmp/cg"), 0);
        assert_eq!(t.syscall(63, [fd as usize, 256, 16, 0, 0, 0]), 3);
        USER.with_borrow(|b| assert_eq!(&b[256..259], b"11\n"));
        t.close(fd);
        assert!(!t.v.cgroup_memory_active());
        t.unified();
        assert_eq!(t.read("/tmp/cg/cgroup.procs"), "11\n");
    });
}

#[test]
fn mount_and_cgroup_namespaces_have_independent_proc_views_and_lifetimes() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/sub");
        assert_eq!(t.write("/tmp/cg/sub/cgroup.procs", "0"), 1);
        t.v.clone_process_files(11, 11, 12, false, false, false, true)
            .unwrap();
        t.v.cgroup_new_namespace(12).unwrap();
        t.v.select_process(12).unwrap();
        assert_eq!(t.read("/proc/self/cgroup"), "0::/\n");
        text(16, "/proc/11/ns/mnt");
        text(64, "/proc/self/ns/mnt");
        let n = t.syscall(78, [CWD, 16, 256, 64, 0, 0]);
        let m = t.syscall(78, [CWD, 64, 320, 64, 0, 0]);
        assert!(n > 0 && m > 0);
        USER.with_borrow(|b| assert_ne!(&b[256..256 + n as usize], &b[320..320 + m as usize]));
        text(16, "/tmp/cg");
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        assert!(!t.read("/proc/self/mountinfo").contains(" /tmp/cg "));
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        assert_eq!(t.read("/proc/self/cgroup"), "0::/sub\n");
        assert_eq!(t.read("/tmp/cg/sub/cgroup.procs"), "11\n");
        assert!(
            t.read("/proc/self/mountinfo")
                .contains(" /tmp/cg rw - cgroup2 ")
        );
    });
}

#[test]
fn private_job_mounts_survive_the_leader_and_release_the_controller_on_last_exit() {
    run(|t| {
        t.mkdir("/tmp/owned");
        t.mkdir("/tmp/common");
        assert_eq!(t.mount("/tmp/common", "tmpfs", ""), 0);
        assert_eq!(t.write("/tmp/common/data", "shared"), 6);
        let baseline = t.v.mount_resources();
        for _ in 0..24 {
            t.v.clone_process_files(11, 11, 12, false, false, false, true)
                .unwrap();
            t.v.select_process(12).unwrap();
            assert_eq!(t.mount("/tmp/owned", "cgroup", "memory"), 0);
            t.v.fork_process(12, 13).unwrap();
            t.v.exit_process(12);
            t.v.select_process(11).unwrap();
            assert!(!t.read("/proc/mounts").contains(" /tmp/owned "));
            t.v.select_process(13).unwrap();
            assert!(t.read("/proc/mounts").contains(" /tmp/owned cgroup "));
            assert_eq!(t.read("/tmp/common/data"), "shared");
            t.v.exit_process(13);
            t.v.select_process(11).unwrap();
            assert!(!t.v.cgroup_memory_active());
            assert_eq!(t.read("/tmp/common/data"), "shared");
            assert_eq!(t.v.mount_resources(), baseline);
        }
        t.unified();
        assert_eq!(t.read("/tmp/cg/cgroup.controllers"), "cpuset memory\n");
    });
}

#[test]
fn lazy_unmount_32_rounds_remount_fork_mmap_and_bind_aliases() {
    run(|t| {
        let baseline = t.v.mount_resources();
        t.mkdir("/tmp/m");
        t.mkdir("/tmp/alias");
        // Verify ordinary umount returns EBUSY for fd, cwd, and mmap,
        // while MNT_DETACH hides path, preserves old fd/cwd/mmap, and allows remount.
        assert_eq!(t.mount("/tmp/m", "tmpfs", ""), 0);
        assert_eq!(t.write("/tmp/m/data", "old"), 3);
        t.mkdir("/tmp/m/sub");
        let fd = t.open("/tmp/m/data", 0);
        let dir_fd = t.open("/tmp/m/sub", 0o200000);
        assert!(fd >= 3 && dir_fd >= 3);
        let mapped = t.v.map_source(&mut t.fs, fd as usize, true, false).unwrap();
        // Bind alias keeps backend alive even if primary is detached and reaped.
        text(16, "/tmp/m");
        text(64, "/tmp/alias");
        assert_eq!(t.syscall(40, [16, 64, 0, 4096, 0, 0]), 0); // MS_BIND
        // Ordinary unmount must return EBUSY while fd/dir_fd/mmap exist.
        text(16, "/tmp/m");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), -16);
        // Move cwd into /tmp/m/sub and fork a child sharing the open fd.
        text(16, "/tmp/m/sub");
        assert_eq!(t.syscall(49, [16, 0, 0, 0, 0, 0]), 0); // chdir
        t.v.fork_process(11, 12).unwrap();
        // Lazy detach /tmp/m.
        text(16, "/tmp/m");
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        assert_eq!(t.open("/tmp/m/data", 0), -2);
        // Remount a fresh tmpfs at /tmp/m with distinct content.
        assert_eq!(t.mount("/tmp/m", "tmpfs", ""), 0);
        assert_eq!(t.write("/tmp/m/data", "new"), 3);
        assert_eq!(t.read("/tmp/m/data"), "new");
        // Old fd, mmap, and bind alias still observe the old instance.
        assert_eq!(t.syscall(63, [fd as usize, 256, 8, 0, 0, 0]), 3);
        USER.with_borrow(|b| assert_eq!(&b[256..259], b"old"));
        let mut page = [0u8; 4096];
        mapped
            .read_page(0, &mut page, |_, _, _| unreachable!())
            .unwrap();
        assert_eq!(&page[..3], b"old");
        assert_eq!(t.read("/tmp/alias/data"), "old");
        // Release parent's fd, dir_fd, cwd, and mmap; child 12 still holds old instance.
        t.close(fd);
        t.close(dir_fd);
        text(16, "/");
        assert_eq!(t.syscall(49, [16, 0, 0, 0, 0, 0]), 0);
        t.v.release_mapping(&mapped);
        // Child 12 can still read old fd (at offset 0 via pread64) before exiting.
        t.v.select_process(12).unwrap();
        assert_eq!(t.syscall(67, [fd as usize, 256, 8, 0, 0, 0]), 3);
        USER.with_borrow(|b| assert_eq!(&b[256..259], b"old"));
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        // Alias still works after detached primary instance is reaped.
        assert_eq!(t.read("/tmp/alias/data"), "old");
        text(16, "/tmp/alias");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        text(16, "/tmp/m");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.v.mount_resources(), baseline);

        // 32 consecutive rounds of mount -> open -> MNT_DETACH -> close must not leak.
        for round in 0..32u32 {
            assert_eq!(t.mount("/tmp/m", "tmpfs", ""), 0, "round {round}");
            let payload = format!("round-{round}");
            assert_eq!(t.write("/tmp/m/f", &payload), payload.len() as isize);
            let f = t.open("/tmp/m/f", 0);
            assert!(f >= 3);
            text(16, "/tmp/m");
            assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), -16);
            assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
            assert_eq!(t.open("/tmp/m/f", 0), -2);
            let n = t.syscall(63, [f as usize, 256, 32, 0, 0, 0]);
            assert_eq!(n as usize, payload.len());
            USER.with_borrow(|b| assert_eq!(&b[256..256 + payload.len()], payload.as_bytes()));
            t.close(f);
            assert_eq!(t.v.mount_resources(), baseline, "leak at round {round}");
        }
    });
}

// 两个分离挂载的最后一个引用来源不同。关闭普通文件可回收其中一个，
// 另一个要等到 loop 设备解除绑定。
#[test]
fn reap_detached_skips_loop_pinned_mount_and_reclaims_on_loop_clear() {
    run(|t| {
        t.v.start_rv_case(&mut t.fs, 2, None, || None, None, None)
            .unwrap();
        t.v.select_process(11).unwrap();
        let baseline = t.v.mount_resources();
        t.mkdir("/tmp/ta");
        t.mkdir("/tmp/tb");
        assert_eq!(t.mount("/tmp/ta", "tmpfs", ""), 0);
        assert_eq!(t.mount("/tmp/tb", "tmpfs", ""), 0);
        assert_eq!(t.write("/tmp/ta/a", "aaa"), 3);
        assert_eq!(t.write("/tmp/tb/img", "bbbb"), 4);
        let fa = t.open("/tmp/ta/a", 0);
        let fb = t.open("/tmp/tb/img", 2);
        let loop_fd = t.open("/dev/loop0", 2);
        assert!(fa >= 3 && fb >= 3 && loop_fd >= 3);
        assert_eq!(
            t.syscall(29, [loop_fd as usize, 0x4c00, fb as usize, 0, 0, 0]),
            0
        ); // LOOP_SET_FD
        t.close(fb);
        // Detach both: /tmp/tb is later in instances and pinned only by loop0.
        text(16, "/tmp/ta");
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        text(16, "/tmp/tb");
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        assert_eq!(t.rmdir("/tmp/ta"), 0);
        assert_eq!(t.rmdir("/tmp/tb"), 0);
        // Closing fa must reap /tmp/ta even though /tmp/tb stays pinned by loop0.
        t.close(fa);
        assert_eq!(t.v.mount_resources().1, baseline.1 + 1);
        assert_eq!(t.v.mount_resources().2, baseline.2 + 1);
        // Clearing loop0 must reap /tmp/tb immediately back to baseline.
        assert_eq!(t.syscall(29, [loop_fd as usize, 0x4c01, 0, 0, 0, 0]), 0); // LOOP_CLR_FD
        t.close(loop_fd);
        assert_eq!(t.v.mount_resources(), baseline);
    });
}

#[test]
fn lazy_unmount_overlay_releases_covered_dir_before_last_fd_closes() {
    run(|t| {
        let baseline = t.v.mount_resources();
        for dir in ["/tmp/ovl_l", "/tmp/ovl_u", "/tmp/ovl_w", "/tmp/ovl_m"] {
            t.mkdir(dir);
        }
        assert_eq!(t.write("/tmp/ovl_l/f", "ovl"), 3);
        assert_eq!(
            t.mount(
                "/tmp/ovl_m",
                "overlay",
                "lowerdir=/tmp/ovl_l,upperdir=/tmp/ovl_u,workdir=/tmp/ovl_w"
            ),
            0
        );
        let fd = t.open("/tmp/ovl_m/f", 0);
        assert!(fd >= 3);
        text(16, "/tmp/ovl_m");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), -16);
        assert_eq!(t.syscall(39, [16, 2, 0, 0, 0, 0]), 0);
        assert_eq!(t.rmdir("/tmp/ovl_m"), 0);
        assert_eq!(t.syscall(63, [fd as usize, 256, 8, 0, 0, 0]), 3);
        USER.with_borrow(|b| assert_eq!(&b[256..259], b"ovl"));
        t.close(fd);
        assert_eq!(t.v.mount_resources(), baseline);
    });
}

#[test]
fn memcg_accounts_ram_pagecache_once_across_write_mmap_fork_truncate_and_release() {
    run(|t| {
        t.unified();
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        t.mkdir("/tmp/cg/a");
        t.mkdir("/tmp/cg/b");
        // Idle baseline must be 0.
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 0\nfile 0\n");

        // Move process 11 into /tmp/cg/a and publish zero anon/image RSS.
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
        t.v.cgroup_set_memory(11, 0, 0);
        t.v.mark_proc_fresh();
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");

        // Write 3 pages (offsets 0, 4096, 8192) to an unmapped RAM file: must charge 12288 to file.
        let fd = t.open("/tmp/memcg-file", 0o102);
        assert!(fd >= 3);
        text(256, "page-data");
        for page_off in [0usize, 4096, 8192] {
            assert_eq!(t.syscall(68, [fd as usize, 256, 9, page_off, 0, 0]), 9);
        }
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "12288\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 0\nfile 12288\n");

        // Extend file logically to 5 pages (hole at pages 3..4): no pages allocated yet.
        assert_eq!(t.syscall(46, [fd as usize, 20480, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "12288\n");

        // Shared mapping (two aliases + fork) must charge page 3 ONCE on first fault,
        // never double-counting aliases or forked children.
        let map1 = t.v.map_source(&mut t.fs, fd as usize, true, true).unwrap();
        let map2 = t.v.map_source(&mut t.fs, fd as usize, true, true).unwrap();
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "12288\n"); // still unallocated
        let p3_a = map1.pin_page(12288, |_, _, _| unreachable!()).unwrap();
        let p3_b = map2.pin_page(12288, |_, _, _| unreachable!()).unwrap();
        assert_eq!(p3_a.address(), p3_b.address());
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "16384\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 0\nfile 16384\n");

        // Fork child 12 in the same cgroup; shared file pages do not double.
        t.v.fork_process(11, 12).unwrap();
        t.v.cgroup_set_memory(12, 4096, 0);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "20480\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 4096\nfile 16384\n");
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "16384\n");

        // Truncate down to 1 page (4096): unpinned pages 1 & 2 free immediately (8192 freed),
        // pinned page 3 frees once pins drop.
        assert_eq!(t.syscall(46, [fd as usize, 4096, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "8192\n"); // page 0 + pinned retired page 3
        map1.release_page(p3_a);
        map2.release_page(p3_b);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "4096\n"); // only page 0 remains

        // Migrate process 11 to /tmp/cg/b: existing page 0 stays charged to /tmp/cg/a,
        // new file written in /tmp/cg/b charges /tmp/cg/b.
        assert_eq!(t.write("/tmp/cg/b/cgroup.procs", "0"), 1);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "4096\n");
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "0\n");
        assert_eq!(t.write("/tmp/memcg-b", "hello"), 5);
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "4096\n");

        // Release mappings, close and unlink files: both cgroups return to 0.
        t.v.release_mapping(&map1);
        t.v.release_mapping(&map2);
        t.close(fd);
        text(16, "/tmp/memcg-file");
        assert_eq!(t.syscall(35, [CWD, 16, 0, 0, 0, 0]), 0);
        text(16, "/tmp/memcg-b");
        assert_eq!(t.syscall(35, [CWD, 16, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "0\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 0\nfile 0\n");
    });
}

#[test]
fn cpuset_v1_v2_mount_reuse_and_exclusive_control_semantics() {
    run(|t| {
        let baseline = t.v.mount_resources();
        // 1. cgroup v2 must NOT expose v1-only cpuset.cpu_exclusive/mem_exclusive/sched_load_balance,
        //    and mounting cgroup2 a second time reuses the unified hierarchy.
        t.unified();
        t.mkdir("/tmp/cg2");
        assert_eq!(t.mount("/tmp/cg2", "cgroup2", ""), 0);
        t.mkdir("/tmp/cg/child");
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+cpuset"), 7);
        assert_eq!(t.read("/tmp/cg/child/cpuset.cpus.effective"), "0\n");
        assert_eq!(t.read("/tmp/cg2/child/cpuset.mems.effective"), "0\n");
        assert_eq!(t.open("/tmp/cg/cpuset.cpu_exclusive", 0), -2);
        assert_eq!(t.open("/tmp/cg/child/cpuset.cpu_exclusive", 0), -2);
        assert_eq!(t.open("/tmp/cg/child/cpuset.mem_exclusive", 0), -2);
        assert_eq!(t.open("/tmp/cg/child/cpuset.sched_load_balance", 0), -2);
        // Unmounting first v2 view keeps the second view alive until last unmount.
        text(16, "/tmp/cg");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg2/child/cpuset.cpus.effective"), "0\n");
        assert_eq!(t.rmdir("/tmp/cg2/child"), 0);
        text(16, "/tmp/cg2");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.v.mount_resources(), baseline);

        // 2. cgroup v1 cpuset exposes cpu_exclusive, mem_exclusive, sched_load_balance
        //    with real validation, reuses exact same controller mask, and rejects conflicts.
        t.mkdir("/tmp/c1");
        t.mkdir("/tmp/c2");
        t.mkdir("/tmp/c3");
        assert_eq!(t.mount("/tmp/c1", "cgroup", "cpuset"), 0);
        assert_eq!(t.mount("/tmp/c2", "cgroup", "cpuset"), 0);
        assert_eq!(t.mount("/tmp/c3", "cgroup", "cpuset,memory"), -16); // conflicting controller set
        assert_eq!(t.read("/tmp/c1/cpuset.cpu_exclusive"), "1\n");
        assert_eq!(t.read("/tmp/c1/cpuset.mem_exclusive"), "1\n");
        assert_eq!(t.read("/tmp/c1/cpuset.sched_load_balance"), "1\n");
        assert_eq!(t.write("/tmp/c1/cpuset.cpu_exclusive", "0"), -22); // root stays exclusive
        assert_eq!(t.write("/tmp/c1/cpuset.cpu_exclusive", "1"), 1);
        assert_eq!(t.write("/tmp/c1/cpuset.sched_load_balance", "2"), -22);
        assert_eq!(t.write("/tmp/c1/cpuset.sched_load_balance", "0"), 1);
        assert_eq!(t.read("/tmp/c2/cpuset.sched_load_balance"), "0\n");

        // Regression scenario: create testdir, set cpu_exclusive=1 before setting cpus=0.
        t.mkdir("/tmp/c1/testdir");
        t.mkdir("/tmp/c1/other");
        assert_eq!(t.read("/tmp/c1/testdir/cpuset.cpu_exclusive"), "0\n");
        assert_eq!(t.write("/tmp/c1/testdir/cpuset.cpu_exclusive", "1"), 1);
        assert_eq!(t.read("/tmp/c1/testdir/cpuset.cpu_exclusive"), "1\n");
        assert_eq!(t.write("/tmp/c1/testdir/cpuset.cpus", "0"), 1);
        assert_eq!(t.read("/tmp/c1/testdir/cpuset.cpus"), "0\n");
        // Exclusive sibling owns CPU 0, so another sibling cannot also claim CPU 0.
        assert_eq!(t.write("/tmp/c1/other/cpuset.cpus", "0"), -22);
        // Clearing exclusive while a grandchild is exclusive returns EBUSY.
        t.mkdir("/tmp/c1/testdir/sub");
        assert_eq!(t.write("/tmp/c1/testdir/sub/cpuset.cpu_exclusive", "1"), 1);
        assert_eq!(t.write("/tmp/c1/testdir/cpuset.cpu_exclusive", "0"), -16);
        assert_eq!(t.rmdir("/tmp/c1/testdir/sub"), 0);
        // Once exclusive is cleared, sibling can share CPU 0.
        assert_eq!(t.write("/tmp/c1/testdir/cpuset.cpu_exclusive", "0"), 1);
        assert_eq!(t.write("/tmp/c1/other/cpuset.cpus", "0"), 1);
        // Cannot set exclusive when sibling already overlaps CPU 0.
        assert_eq!(t.write("/tmp/c1/other/cpuset.cpu_exclusive", "1"), -22);
        // Cleanup and verify unmount frees all control files and instances.
        assert_eq!(t.rmdir("/tmp/c1/testdir"), 0);
        assert_eq!(t.rmdir("/tmp/c1/other"), 0);
        text(16, "/tmp/c1");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/c2/cpuset.cpu_exclusive"), "1\n");
        text(16, "/tmp/c2");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.v.mount_resources(), baseline);
    });
}

#[test]
fn loop_file_aliases_and_pressure_preserve_data_and_exclude_backing_charges() {
    run(|t| {
        t.v.start_rv_case(&mut t.fs, 2, None, || None, None, None)
            .unwrap();
        t.v.select_process(11).unwrap();
        let image = super::fat_image().0;
        let backing = usize::try_from(t.open("/tmp/backing", 0o102)).unwrap();
        assert_eq!(t.syscall(46, [backing, image.len(), 0, 0, 0, 0]), 0);
        // Only the boot sector and the start of the FAT are nonzero.
        for pos in [0, 32 * 512] {
            HostUser::store(256, &image[pos..pos + 512]).unwrap();
            assert_eq!(t.syscall(68, [backing, 256, 512, pos, 0, 0]), 512);
        }
        let mut loops = [0; 2];
        for (idx, fd) in loops.iter_mut().enumerate() {
            *fd = usize::try_from(t.open(&format!("/dev/loop{idx}"), 2)).unwrap();
            assert_eq!(t.syscall(29, [*fd, 0x4c00, backing, 0, 0, 0]), 0);
        }
        t.close(loops[0] as isize);
        t.mkdir("/tmp/m");
        text(16, "/dev/loop0");
        text(64, "/tmp/m");
        text(128, "vfat");
        assert_eq!(t.syscall(40, [16, 64, 128, 0, 0, 0]), 0);
        t.unified();
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        t.mkdir("/tmp/cg/a");
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
        t.v.cgroup_set_memory(11, 0, 0);
        t.v.mark_proc_fresh();

        // A raw write allocates real backing storage, never a buffered file page.
        HostUser::store(256, &[0x33; 512]).unwrap();
        let before = t.v.memory().free;
        assert_eq!(
            t.syscall(68, [loops[1], 256, 512, image.len() - 512, 0, 0]),
            512
        );
        assert_eq!(t.v.memory().free + 1, before);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");

        let file = usize::try_from(t.open("/tmp/m/data", 0o102)).unwrap();
        HostUser::store(256, &[0x41; 512]).unwrap();
        for pos in (0..8192).step_by(512) {
            assert_eq!(t.syscall(68, [file, 256, 512, pos, 0, 0]), 512);
        }
        // No pinned disk mappings here. Any extra disk pages must be
        // reclaimable, and each charged page must have a physical slot.
        let m = t.v.memory();
        let clean = m.cached - m.shared;
        assert!(clean <= 2);
        assert_eq!(
            t.read("/tmp/cg/a/memory.current"),
            format!("{}\n", clean * 4096)
        );
        let check = |t: &mut Test<'_>, byte| {
            assert_eq!(t.syscall(67, [file, 256, 1, 4096, 0, 0]), 1);
            USER.with_borrow(|b| assert_eq!(b[256], byte));
        };
        check(t, 0x41);
        // Cluster 2 is the root directory. Data starts at cluster 3.
        let pos = (32 + 512 + 1) * 512 + 4096;
        for (fd, byte) in [(loops[1], 0x42), (backing, 0x43)] {
            HostUser::store(256, &[byte]).unwrap();
            assert_eq!(t.syscall(68, [fd, 256, 1, pos, 0, 0]), 1);
            check(t, byte);
        }
        let map = t.v.map_source(&mut t.fs, backing, true, true).unwrap();
        let pin = map.pin_page(pos & !4095, |_, _, _| unreachable!()).unwrap();
        // SAFETY: the test mutex serializes this store and the pin keeps the page live.
        unsafe { (pin.address() as *mut u8).add(pos % 4096).write(0x44) };
        check(t, 0x44);
        map.release_page(pin);
        t.v.release_mapping(&map);

        // Repopulate after mapping invalidation, before exhausting the page pool.
        HostUser::store(256, &[0x45; 512]).unwrap();
        for pos in (0..8192).step_by(512) {
            assert_eq!(t.syscall(68, [file, 256, 512, pos, 0, 0]), 512);
        }
        let fill = usize::try_from(t.open("/tmp/fill", 0o102)).unwrap();
        let m = t.v.memory();
        let room = (m.free + m.cached - m.shared) * 4096;
        assert_eq!(t.syscall(47, [fill, 0, 0, room, 0, 0]), 0);
        assert_eq!(t.v.memory().free, 0);
        check(t, 0x45);
        assert_eq!(t.syscall(46, [fill, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.syscall(46, [file, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
    });
}

#[test]
fn anonymous_pipe_reuses_pages_under_ram_file_pressure() {
    run(|t| {
        t.unified();
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        t.mkdir("/tmp/cg/a");
        assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
        t.v.cgroup_set_memory(11, 0, 0);
        t.v.mark_proc_fresh();

        let fill = usize::try_from(t.open("/tmp/fill", 0o102)).unwrap();
        let m = t.v.memory();
        let room = (m.free + m.cached - m.shared) * 4096;
        assert!(room >= 4096);
        assert_eq!(t.syscall(47, [fill, 0, 0, room, 0, 0]), 0);
        let check_pressure = |t: &mut Test<'_>| {
            assert_eq!(t.v.memory().free, 0);
            // Force a physical allocation beyond EOF, not a logical reservation.
            HostUser::store(512, &[0xa5]).unwrap();
            assert_eq!(t.syscall(68, [fill, 512, 1, room, 0, 0]), -28); // ENOSPC
            assert_eq!(t.syscall(67, [fill, 512, 1, room, 0, 0]), 0);
            assert_eq!(t.read("/tmp/cg/a/memory.current"), format!("{room}\n"));
            assert_eq!(
                t.read("/tmp/cg/a/memory.stat"),
                format!("anon 0\nfile {room}\n")
            );
        };
        check_pressure(t);

        // Exceed the 16-page reserve even if only the final close leaks a page.
        for round in 0..17u8 {
            assert_eq!(t.syscall(59, [128, 0, 0, 0, 0, 0]), 0);
            let [reader, writer] = USER.with_borrow(|b| {
                [128, 132].map(|i| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as usize)
            });
            // HostUser has 1 KiB. Queue a full page before reading any of it.
            for chunk in 0..8 {
                HostUser::store(512, &[1 + round * 8 + chunk; 512]).unwrap();
                assert_eq!(
                    t.syscall(64, [writer, 512, 512, 0, 0, 0]),
                    512,
                    "round {round}"
                );
            }
            check_pressure(t);
            for chunk in 0..8 {
                HostUser::store(512, &[0; 512]).unwrap();
                assert_eq!(t.syscall(63, [reader, 512, 512, 0, 0, 0]), 512);
                USER.with_borrow(|b| assert_eq!(&b[512..], &[1 + round * 8 + chunk; 512]));
            }
            // Leave data queued so close must reclaim a page independently of read.
            HostUser::store(512, &[0xff]).unwrap();
            assert_eq!(t.syscall(64, [writer, 512, 1, 0, 0, 0]), 1);
            t.close(writer as isize);
            t.close(reader as isize);
        }
        check_pressure(t);
        for pos in [0, room - 512] {
            HostUser::store(512, &[0xff; 512]).unwrap();
            assert_eq!(t.syscall(67, [fill, 512, 512, pos, 0, 0]), 512);
            USER.with_borrow(|b| assert_eq!(&b[512..], &[0; 512]));
        }
        assert_eq!(t.syscall(46, [fill, 0, 0, 0, 0, 0]), 0);
        t.close(fill as isize);
        assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
        assert_eq!(t.read("/tmp/cg/a/memory.stat"), "anon 0\nfile 0\n");
    });
}

#[test]
fn self_propagated_move_unmount_releases_parent_peer_chain() {
    run(|t| {
        const MS_BIND: usize = 4096;
        const MS_MOVE: usize = 8192;
        const MS_REC: usize = 16384;
        const MS_PRIVATE: usize = 1 << 18;
        const MS_SHARED: usize = 1 << 20;
        let baseline = t.v.mount_resources();
        t.mkdir("/tmp/sb");
        text(16, "/tmp/sb");
        assert_eq!(t.syscall(40, [16, 16, 0, MS_BIND, 0, 0]), 0);
        assert_eq!(t.syscall(40, [0, 16, 0, MS_PRIVATE, 0, 0]), 0);
        t.mkdir("/tmp/sb/d1");
        t.mkdir("/tmp/sb/d1/a");
        t.mkdir("/tmp/sb/p1");
        t.mkdir("/tmp/sb/p2");
        text(16, "/tmp/sb/d1");
        text(48, "/tmp/sb/p1");
        assert_eq!(t.syscall(40, [16, 48, 0, MS_BIND, 0, 0]), 0);
        assert_eq!(t.syscall(40, [0, 48, 0, MS_SHARED | MS_REC, 0, 0]), 0);
        text(80, "/tmp/sb/p2");
        assert_eq!(t.syscall(40, [48, 80, 0, MS_BIND, 0, 0]), 0);
        // Move p1 onto p2/a -> propagates to p2/a/a (parent/child peer chain).
        text(112, "/tmp/sb/p2/a");
        assert_eq!(t.syscall(40, [48, 112, 0, MS_MOVE, 0, 0]), 0);
        // Unmounting p2/a/a must also release its parent peer p2/a.
        text(144, "/tmp/sb/p2/a/a");
        assert_eq!(t.syscall(39, [144, 0, 0, 0, 0, 0]), 0);
        // Now p2 and sb must unmount cleanly with zero leftover mounts.
        assert_eq!(t.syscall(39, [80, 0, 0, 0, 0, 0]), 0);
        text(16, "/tmp/sb");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.v.mount_resources(), baseline);
    });
}

#[test]
fn sparse_loop_reservation_and_raw_zero_writes_do_not_allocate_file_pages() {
    // As on the runners, enable the logical fallocate budget. Serialize the
    // shared RAM store with the host suite's normal lock.
    static VM: std::sync::Mutex<vfs::FileState> = std::sync::Mutex::new(
        vfs::FileState::new(&super::RAM).with_vm_memory(vfs::memory::MemoryPages::default),
    );
    let _guard = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = VM.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    state
        .start_rv_case(&mut fs, 2, None, || None, None, None)
        .unwrap();
    state.select_process(11).unwrap();
    let mut t = Test { v: &mut state, fs };
    t.unified();
    assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
    t.mkdir("/tmp/cg/a");
    assert_eq!(t.write("/tmp/cg/a/cgroup.procs", "0"), 1);
    t.v.cgroup_set_memory(11, 0, 0);
    t.v.mark_proc_fresh();
    let free = t.v.memory().free;
    let backing = usize::try_from(t.open("/tmp/spare", 0o102)).unwrap();
    let size = 300 << 20;
    assert_eq!(t.syscall(47, [backing, 0, 0, size, 0, 0]), 0);
    let dev = usize::try_from(t.open("/dev/loop0", 2)).unwrap();
    assert_eq!(t.syscall(29, [dev, 0x4c00, backing, 0, 0, 0]), 0);
    HostUser::store(256, &[0; 512]).unwrap();
    for offset in (size - 4096..size).step_by(512) {
        assert_eq!(t.syscall(68, [dev, 256, 512, offset, 0, 0]), 512);
    }
    assert_eq!(t.v.memory().free, free);
    assert_eq!(t.read("/tmp/cg/a/memory.current"), "0\n");
    assert_eq!(t.syscall(29, [dev, 0x4c01, 0, 0, 0, 0]), 0);
    t.close(dev as isize);
    t.close(backing as isize);
}

fn check_loop_file_pages(kind: &str, image: &[u8]) {
    run(|t| {
        t.v.start_rv_case(&mut t.fs, 2, None, || None, None, None)
            .unwrap();
        t.v.select_process(11).unwrap();
        let backing = usize::try_from(t.open("/tmp/image", 0o102)).unwrap();
        assert_eq!(t.syscall(46, [backing, image.len(), 0, 0, 0, 0]), 0);
        for (sector, bytes) in image.chunks_exact(512).enumerate() {
            if bytes.iter().any(|&b| b != 0) {
                HostUser::store(256, bytes).unwrap();
                assert_eq!(t.syscall(68, [backing, 256, 512, sector * 512, 0, 0]), 512);
            }
        }
        let dev = usize::try_from(t.open("/dev/loop0", 2)).unwrap();
        assert_eq!(t.syscall(29, [dev, 0x4c00, backing, 0, 0, 0]), 0);
        t.close(dev as isize);
        t.mkdir("/tmp/vol");
        text(16, "/dev/loop0");
        text(64, "/tmp/vol");
        text(128, kind);
        assert_eq!(t.syscall(40, [16, 64, 128, 0, 0, 0]), 0);
        t.unified();
        assert_eq!(t.write("/tmp/cg/cgroup.subtree_control", "+memory"), 7);
        t.mkdir("/tmp/cg/p");
        assert_eq!(t.write("/tmp/cg/p/cgroup.subtree_control", "+memory"), 7);
        t.mkdir("/tmp/cg/p/a");
        t.mkdir("/tmp/cg/b");
        assert_eq!(t.write("/tmp/cg/p/a/cgroup.procs", "0"), 1);
        t.v.cgroup_set_memory(11, 0, 0);
        t.v.mark_proc_fresh();
        let file = usize::try_from(t.open("/tmp/vol/payload", 0o102)).unwrap();
        // Extending the file and zeroing a new cluster are not file writes.
        assert_eq!(t.syscall(46, [file, 12288, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/p/a/memory.current"), "0\n");
        let clean = |t: &Test<'_>| {
            let m = t.v.memory();
            m.cached - m.shared
        };
        assert_eq!(clean(t), 0);
        let write_page = |t: &mut Test<'_>, pos| {
            HostUser::store(256, &[0; 512]).unwrap();
            for off in (pos..pos + 4096).step_by(512) {
                assert_eq!(t.syscall(68, [file, 256, 512, off, 0, 0]), 512);
            }
        };
        if kind == "vfat" {
            // In this synthetic volume cluster 2 is the root. Cluster 3
            // starts the file. Repopulate the cache before each alias write.
            let pos = (32 + 512 + 1) * 512;
            let alias = usize::try_from(t.open("/dev/loop1", 2)).unwrap();
            assert_eq!(t.syscall(29, [alias, 0x4c00, backing, 0, 0, 0]), 0);
            let check_byte = |t: &mut Test<'_>, expected| {
                assert_eq!(t.syscall(67, [file, 256, 1, 0, 0, 0]), 1);
                USER.with_borrow(|user| assert_eq!(user[256], expected));
            };
            for (fd, byte) in [(alias, 0x31), (backing, 0x32)] {
                write_page(t, 0);
                assert_eq!(clean(t), 1);
                check_byte(t, 0);
                HostUser::store(256, &[byte]).unwrap();
                assert_eq!(t.syscall(68, [fd, 256, 1, pos, 0, 0]), 1);
                assert_eq!(clean(t), 0);
                check_byte(t, byte);
            }
            write_page(t, 0);
            let map = t.v.map_source(&mut t.fs, backing, true, true).unwrap();
            assert_eq!(clean(t), 0);
            let pin = map.pin_page(pos & !4095, |_, _, _| unreachable!()).unwrap();
            write_page(t, 0);
            assert_eq!(clean(t), 0);
            // SAFETY: the test holds the shared workspace lock and a live pin.
            unsafe { (pin.address() as *mut u8).add(pos % 4096).write(0x33) };
            check_byte(t, 0x33);
            map.release_page(pin);
            t.v.release_mapping(&map);
            t.close(alias as isize);
        }
        let before = t.v.memory();
        write_page(t, 8192);
        write_page(t, 0);
        let after = t.v.memory();
        assert_eq!(clean(t), 2);
        assert_eq!(before.free - after.free, after.shared - before.shared + 2);
        assert_eq!(t.read("/tmp/cg/p/a/memory.current"), "8192\n");
        assert_eq!(t.read("/tmp/cg/p/a/memory.stat"), "anon 0\nfile 8192\n");
        assert_eq!(t.write("/tmp/cg/b/cgroup.procs", "0"), 1);
        write_page(t, 0);
        write_page(t, 4096);
        assert_eq!(t.read("/tmp/cg/p/a/memory.current"), "8192\n");
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "4096\n");
        assert_eq!(t.rmdir("/tmp/cg/p/a"), 0);
        t.mkdir("/tmp/cg/p/a");
        assert_eq!(t.read("/tmp/cg/p/a/memory.current"), "0\n");
        assert_eq!(t.read("/tmp/cg/p/memory.current"), "8192\n");
        assert_eq!(t.syscall(46, [file, 512, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/p/memory.current"), "4096\n");
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "0\n");
        t.close(file as isize);
        text(16, "/tmp/vol/payload");
        assert_eq!(t.syscall(35, [CWD, 16, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/p/memory.current"), "0\n");
        assert_eq!(clean(t), 0);
        assert_eq!(t.write("/tmp/vol/another", "new"), 3);
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "4096\n");
        text(16, "/tmp/vol");
        assert_eq!(t.syscall(39, [16, 0, 0, 0, 0, 0]), 0);
        assert_eq!(t.read("/tmp/cg/b/memory.current"), "0\n");
        assert_eq!(clean(t), 0);
        t.close(backing as isize);
    });
}

#[test]
fn vfat_zero_pages_follow_first_writer_and_are_reclaimed() {
    check_loop_file_pages("vfat", &super::fat_image().0);
}

#[test]
fn ext2_zero_pages_follow_first_writer_and_are_reclaimed() {
    let path = std::env::temp_dir().join(format!("ext2-loop-{}.img", std::process::id()));
    let file = std::fs::File::create_new(&path).unwrap();
    file.set_len(4 << 20).unwrap();
    assert!(
        std::process::Command::new("/usr/sbin/mke2fs")
            .args(["-t", "ext2", "-b", "1024", "-q", "-F"])
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let image = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    check_loop_file_pages("ext2", &image);
}

#[test]
fn child_joins_only_a_delegated_unified_directory_before_first_run() {
    run(|t| {
        t.unified();
        t.mkdir("/tmp/cg/sub");
        t.mkdir("/tmp/old");
        assert_eq!(t.mount("/tmp/old", "cgroup", "none,name=jobs"), 0);
        let dir = t.open("/tmp/cg/sub", 0x200000);
        let old = t.open("/tmp/old", 0);
        let file = t.open("/tmp/cg/sub/cgroup.procs", 0);
        assert!(dir >= 3 && old >= 3 && file >= 3);
        let mut nobody = Credentials::ROOT;
        nobody.uid.fs = 65534;
        nobody.uid.effective = 65534;
        nobody.effective = 0;
        for (fd, who, err) in [
            (-1, Credentials::ROOT, -9),
            (file, Credentials::ROOT, -9),
            (old, Credentials::ROOT, -95),
            (dir, nobody, -13),
        ] {
            t.v.fork_process(11, 12).unwrap();
            assert_eq!(t.v.cgroup_move_child(12, fd as usize, who), Err(err));
            t.v.exit_process(12);
            t.v.select_task(11, 11).unwrap();
            assert_eq!(t.read("/tmp/cg/sub/cgroup.procs"), "");
            assert_eq!(t.read("/tmp/cg/cgroup.procs"), "11\n");
        }
        t.v.fork_process(11, 12).unwrap();
        t.v.cgroup_move_child(12, dir as usize, Credentials::ROOT)
            .unwrap();
        assert_eq!(t.read("/tmp/cg/sub/cgroup.procs"), "12\n");
        assert_eq!(t.read("/tmp/cg/cgroup.procs"), "11\n");
        t.v.exit_process(12);
        t.v.select_task(11, 11).unwrap();
        assert_eq!(t.read("/tmp/cg/sub/cgroup.procs"), "");
        for fd in [dir, old, file] {
            t.close(fd);
        }
        assert_eq!(t.rmdir("/tmp/cg/sub"), 0);
    });
}

// 父进程退出后仍由后代使用临时挂载。分别检查中途可用性与末次退出
// 后的资源计数，防止只验证清理结果而漏掉提前回收。
#[test]
fn supervised_scratch_survives_parent_and_reclaims_abandoned_loop_on_last_exit() {
    static VM: std::sync::Mutex<vfs::FileState> = std::sync::Mutex::new(
        vfs::FileState::new(&super::RAM).with_vm_memory(vfs::memory::MemoryPages::default),
    );
    let _guard = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = VM.lock().unwrap_or_else(|e| e.into_inner());
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    state
        .start_rv_case(&mut fs, 2, None, || None, None, None)
        .unwrap();
    state.select_process(11).unwrap();
    let mut t = Test { v: &mut state, fs };
    let big = 300 << 20;
    let keep = t.open("/tmp/keep", 0o102);
    assert!(keep >= 3);
    t.close(keep);
    for round in 0..5 {
        t.v.clone_process_files(11, 11, 12, false, false, false, true)
            .unwrap();
        t.v.begin_scratch(12);
        t.v.select_process(12).unwrap();
        assert_eq!(t.v.take_scratch(true).as_deref(), Some("TMPDIR=/tmp/jc"));
        assert!(t.v.take_scratch(true).is_none());
        t.mkdir("/tmp/jc/data");
        let fd = t.open("/tmp/jc/data/image", 0o102);
        assert!(fd >= 3);
        assert_eq!(
            t.syscall(47, [fd as usize, 0, 0, big, 0, 0]),
            0,
            "round {round}"
        );
        let dev = t.open("/dev/loop0", 2);
        assert!(dev >= 3);
        assert_eq!(
            t.syscall(29, [dev as usize, 0x4c00, fd as usize, 0, 0, 0]),
            0
        );
        t.close(fd);
        t.close(dev);
        t.v.fork_process(12, 13).unwrap();
        t.v.exit_process(12);
        t.v.select_process(13).unwrap();
        let held = t.open("/tmp/jc/data/image", 0);
        assert!(held >= 3);
        let check = t.open("/dev/loop0", 2);
        assert_eq!(t.syscall(29, [check as usize, 0x4c05, 256, 0, 0, 0]), 0);
        t.v.exit_process(13);
        t.v.select_process(11).unwrap();
        assert_eq!(t.open("/tmp/jc", 0), -2);
        let check = t.open("/dev/loop0", 2);
        assert_eq!(t.syscall(29, [check as usize, 0x4c05, 256, 0, 0, 0]), -6);
        t.close(check);
    }
    assert!(t.open("/tmp/keep", 0) >= 3);
}

#[test]
fn job_temp_does_not_adopt_existing_or_reused_paths() {
    run(|t| {
        t.mkdir("/tmp/jc");
        t.v.fork_process(11, 12).unwrap();
        t.v.begin_scratch(12);
        t.v.select_process(12).unwrap();
        assert!(t.v.take_scratch(true).is_none());
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        assert_eq!(t.rmdir("/tmp/jc"), 0);
        t.v.fork_process(11, 12).unwrap();
        t.v.begin_scratch(12);
        t.v.select_process(12).unwrap();
        assert!(t.v.take_scratch(true).is_some());
        assert_eq!(t.rmdir("/tmp/jc"), 0);
        t.mkdir("/tmp/jc");
        let f = t.open("/tmp/jc/survives", 0o102);
        assert!(f >= 3);
        t.close(f);
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        assert!(t.open("/tmp/jc/survives", 0) >= 3);
    });
}

#[test]
fn moving_an_existing_tree_into_scratch_does_not_transfer_ownership() {
    run(|t| {
        t.mkdir("/tmp/before");
        let fd = t.open("/tmp/before/data", 0o102);
        assert!(fd >= 3);
        t.close(fd);
        t.v.fork_process(11, 12).unwrap();
        t.v.begin_scratch(12);
        t.v.select_process(12).unwrap();
        assert!(t.v.take_scratch(true).is_some());
        text(16, "/tmp/before");
        text(128, "/tmp/jc/moved");
        assert_eq!(t.syscall(276, [CWD, 16, CWD, 128, 0, 0]), 0);
        t.v.exit_process(12);
        t.v.select_process(11).unwrap();
        assert!(t.open("/tmp/jc/moved/data", 0) >= 3);
    });
}
