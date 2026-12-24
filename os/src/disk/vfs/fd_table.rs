// SPDX-License-Identifier: GPL-3.0-only
//! Each task selects a process, an FS context and an fd table independently.
//! Table references count tasks, OpenFile references count
//! descriptor entries, even when several tasks share those entries.
use super::{EINVAL, FdTable, FileState, ProcessFiles, Result, UNBOUND_PID};

#[cfg(target_arch = "loongarch64")]
pub(super) const TASKS: usize = crate::la_user_cpu::SUITE_TASKS;
#[cfg(not(target_arch = "loongarch64"))]
pub(super) const TASKS: usize = super::MAX_FILE_TABLES;

#[derive(Clone, Copy)]
pub(super) struct TaskFiles {
    pub(super) tid: usize,
    pub(super) process: usize,
    pub(super) groups: [u32; super::cgroup::SLOTS],
    fs: usize,
    table: usize,
    pub(super) mnt_ns: u32,
}

impl TaskFiles {
    pub(super) const EMPTY: Self = Self {
        tid: 0,
        process: 0,
        groups: [0; super::cgroup::SLOTS],
        fs: 0,
        table: 0,
        mnt_ns: 0,
    };
}

pub(super) struct SharedTable {
    pub(super) entries: FdTable,
    pub(super) closed: u64,
    pub(super) users: usize,
}

impl SharedTable {
    pub(super) const EMPTY: Self = Self {
        entries: FdTable::EMPTY,
        closed: 0,
        users: 0,
    };
}

/// A fallible snapshot with no live descriptor references until commit.
/// Failed exec drops only its private storage and keeps the original sharing.
pub(crate) struct ExecFiles(Option<FdTable>);

impl FileState {
    pub(super) fn init_tables(&mut self) {
        self.tasks.fill(TaskFiles::EMPTY);
        self.task_end = 1;
        self.process_end = 1;
        self.current = 0;
        self.tasks[0].tid = UNBOUND_PID;
        self.tasks[0].mnt_ns = 1;
        for table in &mut self.tables {
            if table.users != 0 {
                table.entries.reset();
                table.users = 0;
            }
        }
        self.tables[0].users = 1;
        self.sync_memcg();
    }

    pub(super) fn table_id(&self) -> usize {
        self.tasks[self.current].table
    }

    pub(super) fn table(&self) -> &SharedTable {
        &self.tables[self.table_id()]
    }

    pub(super) fn table_mut(&mut self) -> &mut SharedTable {
        &mut self.tables[self.tasks[self.current].table]
    }

    // Look up the sleeper's current descriptor table without switching the
    // active VFS context. A worker may have unshared its leader's table.
    #[cfg(target_arch = "loongarch64")]
    pub(super) fn table_for_waiter(&self, tid: usize) -> Option<usize> {
        self.tasks[..self.task_end]
            .iter()
            .find(|task| task.tid == tid && tid != 0 && tid != UNBOUND_PID)
            .map(|task| task.table)
    }

    // /proc/<tgid>/fd refers to the leader, even when a worker has unshared.
    pub(super) fn leader_table(&self, process: usize) -> Option<&SharedTable> {
        let pid = self.processes[process].pid;
        self.tasks
            .iter()
            .find(|t| t.tid == pid && t.process == process && pid != 0)
            .map(|t| &self.tables[t.table])
    }

    #[cfg(any(test, target_arch = "loongarch64"))]
    pub(crate) fn select_process(&mut self, pid: usize) -> Result<()> {
        self.select_task(pid, pid)
    }

    // A read-only query may use the already selected description table.
    // A switch, exec or shared-table replacement must be observed at once.
    #[cfg(any(target_arch = "riscv64", test))]
    pub(crate) fn selected_task(&self, tgid: usize, tid: usize) -> bool {
        let current = self.tasks[self.current];
        current.tid == tid
            && current.process == self.active
            && self.processes[self.active].pid == tgid
    }

    pub(crate) fn select_task(&mut self, tgid: usize, tid: usize) -> Result<()> {
        if tid == 0 || tid == UNBOUND_PID || tgid == 0 || tgid == UNBOUND_PID {
            return Err(-3);
        }
        if self.processes[0].pid == UNBOUND_PID && tgid == tid {
            self.processes[0].pid = tgid;
            self.tasks[0].tid = tid;
            self.proc.bind_executable(0, tgid);
        }
        let matches = |t: &TaskFiles| t.tid == tid && self.processes[t.process].pid == tgid;
        if !matches(&self.tasks[self.current]) {
            self.current = self.tasks[..self.task_end]
                .iter()
                .position(matches)
                .ok_or(-3isize)?;
        }
        self.active = self.tasks[self.current].process;
        self.fs_index = self.tasks[self.current].fs;
        self.sync_memcg();
        Ok(())
    }

    // At most one distinct table per live task. A free task slot or a shared
    // source table guarantees a spare table, including on the exec commit path.
    fn install_copy(&mut self, entries: FdTable) -> usize {
        let dst = self
            .tables
            .iter()
            .position(|t| t.users == 0)
            .expect("reserved fd table");
        entries.for_each_open(|_, fd| {
            self.files[fd.slot()]
                .as_mut()
                .expect("open description")
                .references += 1;
        });
        self.tables[dst].entries = entries;
        self.tables[dst].users = 1;
        dst
    }

    pub(crate) fn prepare_exec_files(&self) -> Result<ExecFiles> {
        let table = self.table();
        Ok(ExecFiles(
            (table.users > 1)
                .then(|| table.entries.try_clone())
                .transpose()?,
        ))
    }

    pub(super) fn detach_prepared(&mut self, prepared: ExecFiles) {
        let old = self.table_id();
        // Exec may already have retired the only other users (siblings).
        if let Some(entries) = prepared.0
            && self.tables[old].users > 1
        {
            let private = self.install_copy(entries);
            self.tables[old].users -= 1;
            self.tasks[self.current].table = private;
        }
    }

    pub(super) fn unshare_files(&mut self) -> Result<()> {
        let prepared = self.prepare_exec_files()?;
        self.detach_prepared(prepared);
        Ok(())
    }

    pub(super) fn unshare_fs(&mut self) -> Result<()> {
        let old = self.fs_index;
        if self.paths[old].users <= 1 {
            return Ok(());
        }
        let slot = self
            .paths
            .iter()
            .position(|p| p.users == 0)
            .ok_or(-11isize)?;
        self.paths[slot] = super::FsPaths {
            users: 1,
            ..self.paths[old]
        };
        self.paths[old].users -= 1;
        self.tasks[self.current].fs = slot;
        if self.tasks[self.current].tid == self.processes[self.active].pid {
            self.processes[self.active].fs = slot;
        }
        self.fs_index = slot;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn fork_process(&mut self, parent: usize, child: usize) -> Result<()> {
        self.clone_files(parent, parent, child, false, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn clone_process_files(
        &mut self,
        parent: usize,
        tid: usize,
        child: usize,
        share_files: bool,
        share_fs: bool,
        new_net: bool,
        new_mnt: bool,
    ) -> Result<()> {
        if new_mnt && share_fs {
            return Err(EINVAL);
        }
        // Reserve before mutating descriptor or directory reference counts.
        let net = if new_net {
            Some(self.free_network()?)
        } else {
            None
        };
        self.clone_files(parent, tid, child, false, share_files, share_fs)?;
        if let Some(net) = net {
            self.networks[net] = super::procfs::NetConfig::EMPTY;
            let slot = self
                .processes
                .iter_mut()
                .find(|p| p.pid == child)
                .expect("new process");
            slot.net = net;
        }
        if new_mnt {
            let parent_ns = self.tasks[self.current].mnt_ns.max(1);
            let (new_ns, id_map) = match self.clone_mount_ns(parent_ns) {
                Ok(res) => res,
                Err(error) => {
                    self.exit_process(child);
                    let _ = self.select_task(parent, tid);
                    return Err(error);
                }
            };
            let remap = |mount: u32| {
                id_map
                    .iter()
                    .find(|&&(old, _)| old == mount)
                    .map_or(mount, |&(_, new)| new)
            };
            let proc_slot = self
                .processes
                .iter()
                .position(|p| p.pid == child)
                .expect("new process");
            let fs_slot = self.processes[proc_slot].fs;
            self.paths[fs_slot].cwd.mount = remap(self.paths[fs_slot].cwd.mount);
            self.paths[fs_slot].root.mount = remap(self.paths[fs_slot].root.mount);
            self.processes[proc_slot].mnt_ns = new_ns;
            if let Some(task_slot) = self.tasks.iter_mut().find(|t| t.tid == child) {
                task_slot.mnt_ns = new_ns;
            }
        }
        Ok(())
    }

    // 先按父进程和发起线程选定文件视图。共享文件表、共享工作目录和加入
    // 同一线程组是不同选择，不能用其中一个标志推断另外两个。
    pub(crate) fn clone_files(
        &mut self,
        parent_tgid: usize,
        parent_tid: usize,
        child_tid: usize,
        thread: bool,
        share_files: bool,
        share_fs: bool,
    ) -> Result<()> {
        self.select_task(parent_tgid, parent_tid)?;
        if child_tid == 0
            || child_tid == UNBOUND_PID
            || self.tasks[..self.task_end]
                .iter()
                .any(|t| t.tid == child_tid)
            || self.processes[..self.process_end]
                .iter()
                .any(|p| p.pid == child_tid)
        {
            return Err(EINVAL);
        }
        let index = self.tasks.iter().position(|t| t.tid == 0).ok_or(-11isize)?;
        let process = if thread {
            self.active
        } else {
            self.processes
                .iter()
                .position(|p| p.pid == 0)
                .ok_or(-11isize)?
        };
        // Reserve before touching reference counts. The caller may be a
        // worker with a private cwd, not the thread group leader.
        let fs = if share_fs {
            self.fs_index
        } else {
            self.paths
                .iter()
                .position(|p| p.users == 0)
                .ok_or(-11isize)?
        };
        let source = self.table_id();
        let table = if share_files {
            self.tables[source].users += 1;
            source
        } else {
            let entries = self.tables[source].entries.try_clone()?;
            self.install_copy(entries)
        };
        if share_fs {
            self.paths[fs].users += 1;
        } else {
            self.paths[fs] = super::FsPaths {
                users: 1,
                ..self.paths[self.fs_index]
            };
        }
        let parent_ns = self.tasks[self.current].mnt_ns.max(1);
        if !thread {
            self.process_end = self.process_end.max(process + 1);
            self.processes[process] = ProcessFiles {
                #[cfg(any(test, feature = "ltp-job-groups"))]
                scratch: self.processes[self.active].scratch,
                pid: child_tid,
                resident: None,
                cgroup_ns: self.processes[self.active].cgroup_ns,
                net: self.processes[self.active].net,
                fs,
                mnt_ns: parent_ns,
            };
            self.proc
                .inherit_executable(self.active, process, child_tid);
        }
        self.task_end = self.task_end.max(index + 1);
        self.tasks[index] = TaskFiles {
            tid: child_tid,
            groups: self.tasks[self.current].groups,
            process,
            fs,
            table,
            mnt_ns: parent_ns,
        };
        Ok(())
    }

    // A leader can exit before its siblings. The process context remains
    // live until the process teardown, independently of the leader's fds.
    pub(crate) fn exit_task(&mut self, tid: usize) {
        if tid != 0
            && let Some(index) = self.tasks[..self.task_end]
                .iter()
                .position(|t| t.tid == tid)
        {
            self.release_task(index);
        }
    }

    fn release_task(&mut self, index: usize) {
        let task = self.tasks[index];
        self.cancel_fanotify_read(task.tid);
        self.active = task.process;
        self.fs_index = task.fs;
        self.current = index;
        let table = &mut self.tables[task.table];
        table.users -= 1;
        if table.users == 0 {
            self.dnotifies.remove_table(task.table);
            let mut start = 0;
            while let Some((fd, _)) = self.tables[task.table].entries.next_open_from(start) {
                self.close(fd).expect("live descriptor");
                start = fd + 1;
            }
            let released = &mut self.tables[task.table];
            released.entries.reset();
            // Even an empty table may have a queued waiter when the slot is reused.
            released.closed = released.closed.wrapping_add(1);
        }
        self.tasks[index] = TaskFiles::EMPTY;
        while self.task_end > 0 && self.tasks[self.task_end - 1].tid == 0 {
            self.task_end -= 1;
        }
        if task.tid != self.processes[task.process].pid {
            self.release_paths(task.fs);
            self.release_mount_ns(task.mnt_ns);
        }
    }

    pub(super) fn release_process_tables(&mut self) {
        let process = self.active;
        for slot in 0..self.task_end {
            if self.tasks[slot].tid != 0 && self.tasks[slot].process == process {
                self.release_task(slot);
            }
        }
    }
}
