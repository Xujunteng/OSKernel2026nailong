// SPDX-License-Identifier: GPL-3.0-only
//! Shared single-CPU cgroup filesystem. Directory and attribute lifetimes use
//! the RAM namespace. Control data never comes from ordinary backing pages.
//! Only domain cgroups on v2. No swap, reclaim or memory limits.
use super::{
    Access, Credentials, EBUSY, EEXIST, EINVAL, ENODEV, ENOENT, ENOMEM, EPROC_STALE, FIRST_INODE,
    FileState, IO_BYTES, O_TRUNC, Result, UNBOUND_PID, User, fs_context::TmpfsOptions,
    lease::SignalTarget, mount::MS_RDONLY, procfs::ProcOutput,
};
use alloc::{string::String, vec::Vec};
use core::fmt::Write;

const CPUSET: u8 = 1;
const MEMORY: u8 = 2;
const CONTROLLERS: &[(u8, &str)] = &[(CPUSET, "cpuset"), (MEMORY, "memory")];
const ESRCH: isize = -3;
const EACCES: isize = -13;
const ENOSPC: isize = -28;
const ENODATA: isize = -61;

// Slot zero is reserved for v2. Each v1 filesystem consumes one RAM mount
// and one independent membership, even if it has no controllers.
pub(super) const SLOTS: usize = 1 + super::mount::TMPFS_MOUNTS;
const MAX_NAME: usize = 63;

struct LegacyOptions<'a> {
    // None means look up an existing hierarchy by name alone. An explicit
    // "none" selects an empty controller set and permits creating it.
    mask: Option<u8>,
    name: Option<&'a str>,
    clone_children: bool,
}

fn legacy_options(options: &str) -> Result<LegacyOptions<'_>> {
    let mut mask = 0;
    let mut name = None;
    let mut none = false;
    let mut all = false;
    let mut clone_children = false;
    for word in options.split(',').filter(|w| !w.is_empty()) {
        match word {
            "memory" => mask |= MEMORY,
            "cpuset" => mask |= CPUSET,
            "all" => all = true,
            "none" if !none => none = true,
            "none" | "name" => return Err(EINVAL),
            "clone_children" => clone_children = true,
            _ => {
                let value = word.strip_prefix("name=").ok_or(ENOENT)?;
                if name.is_some()
                    || value.is_empty()
                    || value.len() > MAX_NAME
                    || !value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    return Err(EINVAL);
                }
                name = Some(value);
            }
        }
    }
    if (none && (all || mask != 0 || name.is_none())) || (all && mask != 0) {
        return Err(EINVAL);
    }
    if all || (mask == 0 && name.is_none()) {
        mask = CPUSET | MEMORY;
    }
    Ok(LegacyOptions {
        mask: (none || mask != 0).then_some(mask),
        name,
        clone_children,
    })
}

#[derive(Clone, Copy)]
pub(super) struct Hierarchy {
    slot: u8,
    root: u32,
    id: u32,
    mask: u8,
}

impl Hierarchy {
    fn unified(self) -> bool {
        self.id == 0
    }

    fn slot(self) -> usize {
        self.slot as usize
    }

    pub(super) fn kind(self) -> &'static [u8] {
        if self.unified() {
            b"cgroup2"
        } else {
            b"cgroup"
        }
    }

    pub(super) fn magic(self) -> u64 {
        if self.unified() {
            0x6367_7270
        } else {
            0x0027_e0eb
        }
    }

    pub(super) fn options(self, state: &State, out: &mut ProcOutput<'_>) {
        if !self.unified() {
            for &(bit, name) in CONTROLLERS {
                if self.mask & bit != 0 {
                    write!(out, ",{name}").unwrap();
                }
            }
            let name = &state.names[self.slot()];
            if !name.is_empty() {
                write!(out, ",name={name}").unwrap();
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Group {
    hierarchy: Hierarchy,
    dir: u32,
    parent: u32,
    available: u8,
    enabled: u8,
    clone_children: bool,
    notify_on_release: bool,
    cpus: bool,
    mems: bool,
    cpu_exclusive: bool,
    mem_exclusive: bool,
    sched_load_balance: bool,
}

const BASE: &[&[u8]] = &[b"cgroup.procs"];
const LEGACY: &[&[u8]] = &[b"tasks", b"cgroup.clone_children", b"notify_on_release"];
const UNIFIED: &[&[u8]] = &[
    b"cgroup.controllers",
    b"cgroup.subtree_control",
    b"cgroup.threads",
];
const DOMAIN: &[&[u8]] = &[b"cgroup.events", b"cgroup.kill"];
const CPU_FILES: &[&[u8]] = &[b"cpuset.cpus", b"cpuset.mems"];
const CPU_V1_FILES: &[&[u8]] = &[
    b"cpuset.cpu_exclusive",
    b"cpuset.mem_exclusive",
    b"cpuset.sched_load_balance",
];
const EFFECTIVE: &[&[u8]] = &[b"cpuset.cpus.effective", b"cpuset.mems.effective"];
const RSS_V1: &[&[u8]] = &[
    b"memory.stat",
    b"memory.usage_in_bytes",
    b"memory.use_hierarchy",
];
const RSS_V2: &[&[u8]] = &[b"memory.stat", b"memory.current"];

impl Group {
    fn controls(self) -> impl Iterator<Item = &'static [u8]> {
        let unified = self.hierarchy.unified();
        let root = self.parent == 0;
        let cpuset = self.available & CPUSET != 0;
        let memory = self.available & MEMORY != 0;
        [
            (true, BASE),
            (!unified, LEGACY),
            (unified, UNIFIED),
            (unified && !root, DOMAIN),
            (cpuset && (!unified || !root), CPU_FILES),
            (cpuset && !unified, CPU_V1_FILES),
            (cpuset && unified, EFFECTIVE),
            (memory && !unified, RSS_V1),
            (memory && unified && !root, RSS_V2),
        ]
        .into_iter()
        .filter(|(present, _)| *present)
        .flat_map(|(_, names)| names.iter().copied())
    }

    fn mode(self, name: &[u8]) -> u16 {
        match name {
            b"cgroup.procs"
            | b"tasks"
            | b"cgroup.subtree_control"
            | b"cgroup.clone_children"
            | b"notify_on_release"
            | b"cpuset.cpu_exclusive"
            | b"cpuset.mem_exclusive"
            | b"cpuset.sched_load_balance" => 0o644,
            b"cpuset.cpus" | b"cpuset.mems" if self.parent != 0 => 0o644,
            b"cgroup.kill" => 0o200,
            _ => 0o444,
        }
    }
}

#[derive(Clone, Copy)]
struct Opener {
    slot: usize,
    credentials: Credentials,
    unified_root: u32,
}

pub(super) struct State {
    groups: Vec<Group>,
    // Store names once per hierarchy, not in every copied Group.
    names: [String; SLOTS],
    // Only writable control descriptions need credentials. dup, fork and
    // SCM_RIGHTS retain the opener even if the writer has changed identity.
    openers: Vec<Opener>,
}

impl State {
    pub(super) const fn new() -> Self {
        Self {
            groups: Vec::new(),
            names: [const { String::new() }; SLOTS],
            openers: Vec::new(),
        }
    }

    pub(super) fn hierarchy(&self, root: u32) -> Option<Hierarchy> {
        self.groups
            .iter()
            .find(|g| g.dir == root && g.parent == 0)
            .map(|g| g.hierarchy)
    }

    fn group(&self, dir: u32) -> Result<Group> {
        self.groups
            .iter()
            .find(|g| g.dir == dir)
            .copied()
            .ok_or(ENODEV)
    }

    fn roots(&self) -> impl Iterator<Item = Hierarchy> + '_ {
        self.groups
            .iter()
            .filter(|g| g.parent == 0)
            .map(|g| g.hierarchy)
    }

    // 祖先判断包含目录本身。名字相同的组可能属于不同分支，沿父编号上溯
    // 才能判断一个组是否位于当前命名空间允许观察的子树内。
    fn inside(&self, mut dir: u32, ancestor: u32) -> bool {
        while dir != 0 {
            if dir == ancestor {
                return true;
            }
            let Ok(g) = self.group(dir) else {
                return false;
            };
            dir = g.parent;
        }
        false
    }

    pub(super) fn open(&mut self, slot: usize, credentials: Credentials, unified_root: u32) {
        self.openers.push(Opener {
            slot,
            credentials,
            unified_root,
        });
    }

    pub(super) fn close(&mut self, slot: usize) {
        if let Some(i) = self.openers.iter().position(|o| o.slot == slot) {
            self.openers.swap_remove(i);
        }
    }
}

type Time = Option<(i64, u32)>;

impl FileState {
    /// Snapshot the child's inherited memberships at CLONE_NEWCGROUP.
    /// The clone caller validates CAP_SYS_ADMIN before creating a process.
    /// A namespace changes the proc path origin, not inherited mount paths.
    #[allow(dead_code)] // Called from the architecture-specific clone hooks.
    pub(crate) fn cgroup_new_namespace(&mut self, child_tgid: usize) -> Result<()> {
        let child = self
            .tasks
            .iter()
            .find(|t| {
                live(t.tid) && t.tid == child_tgid && self.processes[t.process].pid == child_tgid
            })
            .ok_or(ESRCH)?;
        self.processes[child.process].cgroup_ns = child.groups;
        Ok(())
    }

    pub(super) fn is_cgroup(&self, inode: u32) -> bool {
        inode >= FIRST_INODE
            && !self.cgroups.groups.is_empty()
            && self
                .cgroups
                .hierarchy(self.ram.borrow().mount_root(inode))
                .is_some()
    }

    pub(super) fn mount_cgroup<U: User>(
        &mut self,
        covered: u32,
        flags: usize,
        options: &str,
        mut source: Option<Vec<u8>>,
        unified: bool,
        id: u32,
    ) -> Result<(u32, bool)> {
        let busy = self.cgroups.roots().fold(0, |mask, h| mask | h.mask);
        let mut saved_name = String::new();
        let (slot, mask, clone_children) = if unified {
            if options.split(',').any(|w| !w.is_empty()) {
                return Err(EINVAL);
            }
            if let Some(h) = self.cgroups.roots().find(|h| h.unified()) {
                return Ok((h.root, true));
            }
            (0, (CPUSET | MEMORY) & !busy, false)
        } else {
            let opts = legacy_options(options)?;
            if let Some(name) = opts.name {
                if let Some(h) = self
                    .cgroups
                    .roots()
                    .find(|h| self.cgroups.names[h.slot()] == name)
                {
                    if opts.mask.is_some_and(|mask| mask != h.mask) {
                        return Err(EBUSY);
                    }
                    return Ok((h.root, true));
                }
                saved_name
                    .try_reserve_exact(name.len())
                    .map_err(|_| ENOMEM)?;
                saved_name.push_str(name);
            }
            let mask = opts.mask.ok_or(EINVAL)?;
            if opts.name.is_none()
                && let Some(h) = self.cgroups.roots().find(|h| {
                    !h.unified() && self.cgroups.names[h.slot()].is_empty() && h.mask == mask
                })
            {
                return Ok((h.root, true));
            }
            if mask & busy != 0 {
                return Err(EBUSY);
            }
            let slot = (1..SLOTS)
                .find(|&slot| !self.cgroups.roots().any(|h| h.slot() == slot))
                .ok_or(ENOSPC)?;
            (slot, mask, opts.clone_children)
        };
        self.cgroups.groups.try_reserve(1).map_err(|_| ENOMEM)?;
        let params = TmpfsOptions {
            mode: 0o755,
            ..Default::default()
        };
        let root = self.create_tmpfs::<U>(covered, flags & MS_RDONLY != 0, params, &mut source)?;
        let hierarchy = Hierarchy {
            slot: slot as u8,
            root,
            id: if unified { 0 } else { id },
            mask,
        };
        let group = Group {
            hierarchy,
            dir: root,
            parent: 0,
            available: mask,
            enabled: if unified { 0 } else { mask },
            clone_children,
            notify_on_release: false,
            cpus: true,
            mems: true,
            cpu_exclusive: true,
            mem_exclusive: true,
            sched_load_balance: true,
        };
        if let Err(e) = self.cgroup_populate(group, U::realtime()) {
            self.ram.borrow_mut().remove_mount(root);
            self.tmpfs.pop();
            return Err(e);
        }
        self.cgroups.names[slot] = saved_name;
        self.cgroups.groups.push(group);
        for task in &mut self.tasks {
            if task.tid != 0 {
                task.groups[hierarchy.slot()] = root;
            }
        }
        self.sync_memcg();
        Ok((root, false))
    }

    pub(super) fn unmount_cgroup(&mut self, root: u32) {
        if let Some(h) = self.cgroups.hierarchy(root) {
            self.cgroups.groups.retain(|g| g.hierarchy.root != root);
            self.cgroups.names[h.slot()] = String::new();
            for p in &mut self.processes {
                p.cgroup_ns[h.slot()] = 0;
                if h.mask & MEMORY != 0 {
                    p.resident = None;
                }
            }
            if h.mask & MEMORY != 0 {
                self.ram.borrow_mut().clear_memcg();
            }
            if h.unified() {
                for f in &mut self.cgroups.openers {
                    f.unified_root = 0;
                }
            }
            for task in &mut self.tasks {
                task.groups[h.slot()] = 0;
            }
            self.sync_memcg();
        }
    }

    fn cgroup_add_control(&self, g: Group, name: &[u8], now: Time) -> Result<u32> {
        let mut ram = self.ram.borrow_mut();
        let dir = ram.metadata(g.dir)?;
        if ram.child(g.dir, name).is_some() {
            return Err(EEXIST);
        }
        let inode = ram.add(g.dir, name, 0o100000 | g.mode(name), now)?;
        // Domain resource controls remain owned by root under delegation.
        if !g.hierarchy.unified()
            || matches!(
                name,
                b"cgroup.procs" | b"cgroup.subtree_control" | b"cgroup.threads"
            )
        {
            ram.initialize_owner(inode, dir.uid, dir.gid);
        }
        Ok(inode)
    }

    fn cgroup_detach(&mut self, inode: u32) {
        let mut ram = self.ram.borrow_mut();
        let entry = ram.primary_entry(inode).expect("installed control entry");
        ram.detach(entry).expect("linked control entry");
        drop(ram);
        self.collect(inode);
    }

    fn cgroup_populate(&mut self, group: Group, now: Time) -> Result<()> {
        for name in group.controls() {
            if let Err(err) = self.cgroup_add_control(group, name, now) {
                self.cgroup_clear(group);
                return Err(err);
            }
        }
        Ok(())
    }

    fn cgroup_clear(&mut self, group: Group) {
        for name in group.controls() {
            let inode = self.ram.borrow().child(group.dir, name);
            if let Some(inode) = inode {
                self.cgroup_detach(inode);
            }
        }
    }

    pub(super) fn cgroup_mkdir(
        &mut self,
        parent: u32,
        name: &[u8],
        mode: u16,
        gid: u32,
        now: Time,
    ) -> Result<u32> {
        let p = self.cgroups.group(parent)?;
        self.cgroups.groups.try_reserve(1).map_err(|_| ENOMEM)?;
        let dir = self.ram.borrow_mut().add(parent, name, mode, now)?;
        self.ram
            .borrow_mut()
            .initialize_owner(dir, self.credentials.uid.fs, gid);
        let g = Group {
            dir,
            parent,
            hierarchy: p.hierarchy,
            available: p.enabled,
            enabled: if p.hierarchy.unified() { 0 } else { p.enabled },
            clone_children: p.clone_children,
            notify_on_release: p.notify_on_release,
            cpus: p.clone_children && p.cpus,
            mems: p.clone_children && p.mems,
            cpu_exclusive: false,
            mem_exclusive: false,
            sched_load_balance: true,
        };
        if let Err(e) = self.cgroup_populate(g, now) {
            self.cgroup_detach(dir);
            return Err(e);
        }
        self.cgroups.groups.push(g);
        Ok(dir)
    }

    pub(super) fn cgroup_rmdir(&mut self, dir: u32) -> Result<()> {
        let g = self.cgroups.group(dir)?;
        if g.parent == 0
            || self.cgroup_occupied(g)
            // Keep namespace origins pinned while referenced, including
            // through shared fds after the opening process has exited.
            || self.processes.iter().any(|p| p.cgroup_ns[g.hierarchy.slot()] == dir)
            || self.cgroups.openers.iter().any(|o| o.unified_root == dir)
            || self.cgroups.groups.iter().any(|child| child.parent == dir)
        {
            return Err(EBUSY);
        }
        for name in g.controls() {
            if let Some(node) = self.ram.borrow().child(dir, name) {
                self.check_unmounted(node)?;
            }
        }
        self.cgroup_clear(g);
        if g.hierarchy.mask & MEMORY != 0 {
            self.ram.borrow_mut().reparent_memcg(dir, g.parent);
        }
        self.cgroups.groups.retain(|item| item.dir != dir);
        Ok(())
    }

    fn cgroup_occupied(&self, g: Group) -> bool {
        self.tasks
            .iter()
            .any(|t| live(t.tid) && t.groups[g.hierarchy.slot()] == g.dir)
    }

    // 先在局部副本上解释这一整行控制器变更。若后面的项目无效，
    // 不能让前面已经解析的开关单独生效。
    fn cgroup_subtree(&mut self, g: Group, text: &str, now: Time) -> Result<()> {
        let mut enabled = g.enabled;
        if text.is_empty() {
            return Err(EINVAL);
        }
        for item in text.split_ascii_whitespace() {
            let Some((&op, name)) = item.as_bytes().split_first() else {
                return Err(EINVAL);
            };
            let bit = CONTROLLERS
                .iter()
                .find(|(_, n)| n.as_bytes() == name)
                .ok_or(EINVAL)?
                .0;
            match op {
                b'+' if g.available & bit == 0 => return Err(ENOENT),
                b'+' => enabled |= bit,
                b'-' => enabled &= !bit,
                _ => return Err(EINVAL),
            }
        }
        if enabled == g.enabled {
            return Ok(());
        }
        if enabled != 0 && g.parent != 0 && self.cgroup_occupied(g) {
            return Err(EBUSY);
        }
        // Install additions first. Roll them all back if any directory ran
        // out of space or contains a conflicting name. Existing fds survive.
        let mut added = Vec::new();
        let result = (|| {
            for child in self
                .cgroups
                .groups
                .iter()
                .filter(|c| c.parent == g.dir)
                .copied()
            {
                if child.enabled & !enabled != 0 {
                    return Err(EBUSY);
                }
                let next = Group {
                    available: enabled,
                    ..child
                };
                for name in next
                    .controls()
                    .filter(|n| !child.controls().any(|old| old == *n))
                {
                    added.try_reserve(1).map_err(|_| ENOMEM)?;
                    added.push(self.cgroup_add_control(next, name, now)?);
                }
                for name in child
                    .controls()
                    .filter(|n| !next.controls().any(|new| new == *n))
                {
                    if let Some(node) = self.ram.borrow().child(child.dir, name) {
                        self.check_unmounted(node)?;
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            for node in added {
                self.cgroup_detach(node);
            }
            return Err(e);
        }
        for i in 0..self.cgroups.groups.len() {
            let prev = self.cgroups.groups[i];
            if prev.dir == g.dir {
                self.cgroups.groups[i].enabled = enabled;
            }
            if prev.parent != g.dir {
                continue;
            }
            let next = &mut self.cgroups.groups[i];
            next.available = enabled;
            if enabled & CPUSET == 0 {
                next.cpus = false;
                next.mems = false;
            }
            let next = *next;
            for name in prev
                .controls()
                .filter(|n| !next.controls().any(|new| new == *n))
            {
                let inode = self.ram.borrow().child(prev.dir, name);
                if let Some(inode) = inode {
                    self.cgroup_detach(inode);
                }
            }
        }
        self.sync_memcg();
        Ok(())
    }

    fn cgroup_control(&self, inode: u32) -> Result<(Group, &'static [u8])> {
        let ram = self.ram.borrow();
        let name = ram.linked_name(inode).map_err(|_| ENODEV)?;
        let g = self.cgroups.group(ram.parent(inode)?)?;
        let control = g.controls().find(|n| *n == name).ok_or(ENODEV)?;
        Ok((g, control))
    }

    pub(super) fn cgroup_prepare_open(&mut self, inode: u32, flags: usize) -> Result<()> {
        let (g, name) = self.cgroup_control(inode)?;
        let mode = g.mode(name);
        if (flags & 3 != 1 && mode & 0o444 == 0)
            || (flags & (3 | O_TRUNC) != 0 && mode & 0o222 == 0)
        {
            return Err(EACCES);
        }
        if flags & 3 != 0 {
            self.cgroups.openers.try_reserve(1).map_err(|_| ENOMEM)?;
        }
        Ok(())
    }

    pub(super) fn cgroup_io<U: User>(
        &mut self,
        slot: usize,
        inode: u32,
        position: u64,
        ptr: usize,
        len: usize,
        write: bool,
    ) -> Result<usize> {
        if len == 0 {
            return Ok(0);
        }
        if !write {
            if !self.proc_fresh
                && matches!(
                    self.cgroup_control(inode)?.1,
                    b"memory.current" | b"memory.stat" | b"memory.usage_in_bytes"
                )
            {
                // Do not reuse an older sample if the next publisher cannot
                // measure a process (e.g. during exec or teardown).
                for p in &mut self.processes {
                    p.resident = None;
                }
                return Err(EPROC_STALE);
            }
            let mut buffer = self.io_scratch.borrow_mut();
            let n = self.cgroup_read(inode, position, &mut buffer[..len.min(IO_BYTES)])?;
            if n != 0 {
                U::store(ptr, &buffer[..n])?;
            }
            return Ok(n);
        }
        self.cgroup_write::<U>(slot, inode, core::iter::once((ptr, len)))
    }

    /// A single writev is one control operation. In particular, a failed
    /// trailing iovec cannot leave a valid prefix applied to the hierarchy.
    pub(super) fn cgroup_write<U: User>(
        &mut self,
        slot: usize,
        inode: u32,
        segments: impl Iterator<Item = (usize, usize)>,
    ) -> Result<usize> {
        self.check_tmpfs_writable(inode)?;
        let (group, name) = self.cgroup_control(inode)?;
        let mut buf = [0u8; 256];
        let mut len = 0;
        for (ptr, n) in segments {
            if n == 0 {
                continue;
            }
            let bytes = buf[len..].get_mut(..n).ok_or(super::E2BIG)?;
            U::load(ptr, bytes)?;
            len += n;
        }
        if len == 0 {
            return Ok(0);
        }
        let text = core::str::from_utf8(&buf[..len])
            .map_err(|_| EINVAL)?
            .trim_ascii();
        match name {
            b"cgroup.procs" | b"tasks" => {
                if !self.proc_fresh {
                    return Err(EPROC_STALE);
                }
                let pid = text
                    .parse::<u32>()
                    .ok()
                    .filter(|&p| p <= i32::MAX as u32)
                    .ok_or(EINVAL)?;
                let opener = self
                    .cgroups
                    .openers
                    .iter()
                    .find(|o| o.slot == slot)
                    .copied()
                    .ok_or(EACCES)?;
                self.cgroup_migrate(group, pid as usize, name == b"tasks", &opener)?;
            }
            b"cgroup.kill" => {
                if text != "1" {
                    return Err(EINVAL);
                }
                self.cgroup_kill(group)?;
            }
            b"cgroup.subtree_control" => self.cgroup_subtree(group, text, U::realtime())?,
            b"cpuset.cpus"
            | b"cpuset.mems"
            | b"cpuset.cpu_exclusive"
            | b"cpuset.mem_exclusive"
            | b"cpuset.sched_load_balance"
            | b"cgroup.clone_children"
            | b"notify_on_release" => self.cgroup_configure(group, name, text)?,
            _ => return Err(EACCES),
        }
        Ok(len)
    }

    fn cgroup_configure(&mut self, group: Group, name: &[u8], text: &str) -> Result<()> {
        let mut new = group;
        if matches!(
            name,
            b"cgroup.clone_children"
                | b"notify_on_release"
                | b"cpuset.cpu_exclusive"
                | b"cpuset.mem_exclusive"
                | b"cpuset.sched_load_balance"
        ) {
            let enabled = match text {
                "0" => false,
                "1" => true,
                _ => return Err(EINVAL),
            };
            match name {
                b"notify_on_release" => {
                    // Only the inherited setting is supported. No userspace helper.
                    new.notify_on_release = enabled;
                }
                b"cgroup.clone_children" => {
                    new.clone_children = enabled;
                }
                b"cpuset.sched_load_balance" => {
                    new.sched_load_balance = enabled;
                }
                b"cpuset.cpu_exclusive" | b"cpuset.mem_exclusive" => {
                    let cpu = name == b"cpuset.cpu_exclusive";
                    if group.parent == 0 {
                        // Root cpuset is always exclusive on Linux v1.
                        if !enabled {
                            return Err(EINVAL);
                        }
                    } else if enabled {
                        let parent = self.cgroups.group(group.parent)?;
                        if !(if cpu {
                            parent.cpu_exclusive
                        } else {
                            parent.mem_exclusive
                        }) {
                            return Err(EINVAL);
                        }
                        let owns = if cpu { group.cpus } else { group.mems };
                        if owns
                            && self.cgroups.groups.iter().any(|s| {
                                s.parent == group.parent
                                    && s.dir != group.dir
                                    && if cpu { s.cpus } else { s.mems }
                            })
                        {
                            return Err(EINVAL);
                        }
                    } else if self.cgroups.groups.iter().any(|c| {
                        c.parent == group.dir
                            && if cpu {
                                c.cpu_exclusive
                            } else {
                                c.mem_exclusive
                            }
                    }) {
                        return Err(EBUSY);
                    }
                    if cpu {
                        new.cpu_exclusive = enabled;
                    } else {
                        new.mem_exclusive = enabled;
                    }
                }
                _ => unreachable!(),
            }
        } else {
            // There is one online logical CPU and one allocation node. Empty
            // v2 masks inherit their parent's effective mask. Empty v1 masks
            // cannot accept tasks, or remove resources used by a child.
            let set = match text {
                "" => false,
                "0" | "0-0" => true,
                _ => return Err(EINVAL),
            };
            let cpu = name == b"cpuset.cpus";
            if !group.hierarchy.unified() {
                let parent = self.cgroups.group(group.parent)?;
                if set && !(if cpu { parent.cpus } else { parent.mems }) {
                    return Err(EACCES);
                }
                if set {
                    let self_excl = if cpu {
                        group.cpu_exclusive
                    } else {
                        group.mem_exclusive
                    };
                    let conflict = self.cgroups.groups.iter().any(|s| {
                        s.parent == group.parent
                            && s.dir != group.dir
                            && if cpu {
                                s.cpus && (self_excl || s.cpu_exclusive)
                            } else {
                                s.mems && (self_excl || s.mem_exclusive)
                            }
                    });
                    if conflict {
                        return Err(EINVAL);
                    }
                }
                if !set
                    && (self.cgroup_occupied(group)
                        || self
                            .cgroups
                            .groups
                            .iter()
                            .any(|c| c.parent == group.dir && if cpu { c.cpus } else { c.mems }))
                {
                    return Err(EBUSY);
                }
            }
            if cpu {
                new.cpus = set;
            } else {
                new.mems = set;
            }
        }
        let old = self
            .cgroups
            .groups
            .iter_mut()
            .find(|g| g.dir == group.dir)
            .ok_or(ENODEV)?;
        *old = new;
        Ok(())
    }

    /// Move a newly cloned process before it can execute user code. The
    /// selected descriptor table and delegation root still belong to the caller.
    pub(crate) fn cgroup_move_child(
        &mut self,
        child: usize,
        fd: usize,
        credentials: Credentials,
    ) -> Result<()> {
        let (slot, file) = self.open_file(fd)?;
        let super::Object::Node(dir) = file.object else {
            return Err(super::EBADF);
        };
        let dest = self.cgroups.group(dir).map_err(|_| super::EBADF)?;
        if !dest.hierarchy.unified() {
            return Err(-95);
        }
        self.check_mount_write(file.mount)?;
        self.check_tmpfs_writable(dir)?;
        {
            let ram = self.ram.borrow();
            let meta = ram.metadata(ram.child(dir, b"cgroup.procs").ok_or(ENODEV)?)?;
            if !credentials.allows(Access::Filesystem, meta.uid, meta.gid, meta.mode, 2) {
                return Err(EACCES);
            }
        }
        let opener = Opener {
            slot,
            credentials,
            unified_root: self.processes[self.active].cgroup_ns[0],
        };
        self.cgroup_migrate(dest, child, false, &opener)
    }

    fn cgroup_migrate(
        &mut self,
        dest: Group,
        pid: usize,
        thread: bool,
        opener: &Opener,
    ) -> Result<()> {
        let tid = if pid == 0 {
            self.tasks[self.current].tid
        } else {
            pid
        };
        let Some(target) = self
            .tasks
            .iter()
            .find(|t| live(t.tid) && t.tid == tid)
            .copied()
        else {
            return Err(ESRCH);
        };
        let h = dest.hierarchy;
        let slot = h.slot();
        // 目标任务决定从哪个组迁出，打开控制文件时保存的凭据决定迁移权限。
        // 描述符可以传递，因此不能直接以本次 write 调用者代替打开者。
        let source = target.groups[slot];
        let caller = &opener.credentials;
        if h.unified() {
            if opener.unified_root != 0
                && (!self.cgroups.inside(source, opener.unified_root)
                    || !self.cgroups.inside(dest.dir, opener.unified_root))
            {
                return Err(ENOENT);
            }
            // File-open credentials must permit delegation at the common
            // ancestor, even after the fd is passed to a privileged process.
            let mut common = dest;
            while !self.cgroups.inside(source, common.dir) {
                common = self.cgroups.group(common.parent)?;
            }
            let ram = self.ram.borrow();
            let meta = ram.metadata(ram.child(common.dir, b"cgroup.procs").ok_or(ENODEV)?)?;
            if !caller.allows(Access::Filesystem, meta.uid, meta.gid, meta.mode, 2) {
                return Err(EACCES);
            }
            if dest.parent != 0 && dest.enabled != 0 {
                return Err(EBUSY);
            }
        } else {
            if caller.uid.effective != 0 {
                let tgid = self.processes[target.process].pid as u32;
                let owner = self.cgroup_target_uid(tgid).ok_or(ESRCH)?;
                if !owner.contains(&caller.uid.effective) {
                    return Err(EACCES);
                }
            }
            if h.mask & CPUSET != 0 && !(dest.cpus && dest.mems) {
                return Err(ENOSPC);
            }
        }
        for task in &mut self.tasks {
            if live(task.tid) && task.process == target.process && (!thread || task.tid == tid) {
                task.groups[slot] = dest.dir;
            }
        }
        self.sync_memcg();
        Ok(())
    }

    fn cgroup_kill(&mut self, group: Group) -> Result<()> {
        // Queue one signal per live process for the runners' existing signal
        // delivery path. Membership changes only when tasks actually exit.
        let mut victims = Vec::new();
        for (index, p) in self.processes.iter().enumerate() {
            if live(p.pid)
                && self.tasks.iter().any(|t| {
                    live(t.tid) && t.process == index && self.cgroups.inside(t.groups[0], group.dir)
                })
            {
                victims.try_reserve(1).map_err(|_| ENOMEM)?;
                victims.push(p.pid);
            }
        }
        self.leases.reserve_signals(victims.len())?;
        for pid in victims {
            self.leases.push_signal(SignalTarget::Pid(pid), 9);
        }
        Ok(())
    }

    /// Keep RAM file-page memcg charging aligned with the active task.
    pub(super) fn sync_memcg(&self) {
        let dir = self
            .cgroups
            .roots()
            .find(|h| h.mask & MEMORY != 0)
            .and_then(|h| {
                let task = self.tasks.get(self.current)?;
                live(task.tid).then_some(task.groups[h.slot()])
            })
            .unwrap_or(0);
        // A v2 root without a delegated memory controller has no file
        // counter. Descendants can still contribute to an enabled ancestor.
        let mut at = dir;
        let mut enabled = false;
        while at != 0 {
            let Ok(group) = self.cgroups.group(at) else {
                break;
            };
            if group.available & MEMORY != 0 && (!group.hierarchy.unified() || group.parent != 0) {
                enabled = true;
                break;
            }
            at = group.parent;
        }
        let mut ram = self.ram.borrow_mut();
        ram.set_current_memcg(dir);
        ram.set_loop_cache_enabled(enabled);
    }

    /// Called by the runners before publishing a fresh proc snapshot.
    pub(crate) fn cgroup_memory_active(&self) -> bool {
        self.cgroups.roots().any(|h| h.mask & MEMORY != 0)
    }

    /// Replace a TGID's absolute resident sample. An unmeasured process is
    /// distinct from an address space with zero resident pages.
    #[allow(dead_code)] // The architecture's proc publisher supplies the sample.
    pub(crate) fn cgroup_set_memory(&mut self, tgid: usize, anon_bytes: usize, file_bytes: usize) {
        if live(tgid)
            && self.cgroup_memory_active()
            && let Some(p) = self.processes.iter_mut().find(|p| p.pid == tgid)
        {
            p.resident = Some((anon_bytes, file_bytes));
        }
    }

    fn cgroup_process_dir(&self, process: usize, slot: usize) -> Option<u32> {
        let leader = self.processes[process].pid;
        let mut member = None;
        for task in self
            .tasks
            .iter()
            .filter(|t| live(t.tid) && t.process == process)
        {
            if task.tid == leader {
                return Some(task.groups[slot]);
            }
            member = Some(task.groups[slot]);
        }
        member
    }

    fn cgroup_memory(&self, group: Group, name: &[u8], out: &mut ProcOutput<'_>) -> Result<()> {
        if !self.proc_fresh {
            return Err(EPROC_STALE);
        }
        // Charge each thread group's process RSS exactly once, to its
        // leader's group on v1 if tasks are split. These are RSS sums, not
        // physical-page ownership or a promise to enforce a charge limit.
        let (mut anon, mut file) = (0usize, 0usize);
        let (mut total_anon, mut total_file) = (0usize, 0usize);
        // Add RAM and disk-mapped file pages charged once per physical slot
        // in ram::PagePool, avoiding double-counting across fork or aliases.
        let (cached_file, total_cached_file) = self
            .ram
            .borrow()
            .memcg_bytes(group.dir, |d| self.cgroups.inside(d, group.dir));
        file = file.saturating_add(cached_file);
        total_file = total_file.saturating_add(total_cached_file);
        for (index, p) in self.processes.iter().enumerate() {
            if !live(p.pid) {
                continue;
            }
            let Some(dir) = self.cgroup_process_dir(index, group.hierarchy.slot()) else {
                continue;
            };
            if !self.cgroups.inside(dir, group.dir) {
                continue;
            }
            let (a, f) = p.resident.ok_or(ENODATA)?;
            total_anon = total_anon.saturating_add(a);
            total_file = total_file.saturating_add(f);
            if dir == group.dir {
                anon = anon.saturating_add(a);
                file = file.saturating_add(f);
            }
        }
        if name != b"memory.stat" {
            writeln!(out, "{}", total_anon.saturating_add(total_file)).unwrap();
        } else if group.hierarchy.unified() {
            writeln!(out, "anon {total_anon}\nfile {total_file}").unwrap();
        } else {
            writeln!(
                out,
                "cache {file}\nrss {anon}\ntotal_cache {total_file}\ntotal_rss {total_anon}"
            )
            .unwrap();
        }
        Ok(())
    }

    pub(super) fn cgroup_read(&self, inode: u32, offset: u64, output: &mut [u8]) -> Result<usize> {
        let (g, name) = self.cgroup_control(inode)?;
        let mut out = ProcOutput {
            output,
            offset,
            len: 0,
        };
        let slot = g.hierarchy.slot();
        match name {
            b"cgroup.procs" => {
                for (i, p) in self.processes.iter().enumerate() {
                    if live(p.pid)
                        && self
                            .tasks
                            .iter()
                            .any(|t| live(t.tid) && t.process == i && t.groups[slot] == g.dir)
                    {
                        writeln!(out, "{}", p.pid).unwrap();
                    }
                }
            }
            b"tasks" | b"cgroup.threads" => {
                for t in self
                    .tasks
                    .iter()
                    .filter(|t| live(t.tid) && t.groups[slot] == g.dir)
                {
                    writeln!(out, "{}", t.tid).unwrap();
                }
            }
            b"cgroup.controllers" => write_controllers(&mut out, g.available, b" "),
            b"cgroup.subtree_control" => write_controllers(&mut out, g.enabled, b" "),
            b"cgroup.clone_children" => writeln!(out, "{}", u8::from(g.clone_children)).unwrap(),
            b"notify_on_release" => writeln!(out, "{}", u8::from(g.notify_on_release)).unwrap(),
            b"cgroup.events" => {
                let populated = self
                    .tasks
                    .iter()
                    .any(|t| live(t.tid) && self.cgroups.inside(t.groups[slot], g.dir));
                writeln!(out, "populated {}", u8::from(populated)).unwrap();
            }
            b"cpuset.cpus" if !g.cpus => out.append(b"\n"),
            b"cpuset.mems" if !g.mems => out.append(b"\n"),
            b"cpuset.cpus"
            | b"cpuset.mems"
            | b"cpuset.cpus.effective"
            | b"cpuset.mems.effective" => out.append(b"0\n"),
            b"cpuset.cpu_exclusive" => writeln!(out, "{}", u8::from(g.cpu_exclusive)).unwrap(),
            b"cpuset.mem_exclusive" => writeln!(out, "{}", u8::from(g.mem_exclusive)).unwrap(),
            b"cpuset.sched_load_balance" => {
                writeln!(out, "{}", u8::from(g.sched_load_balance)).unwrap()
            }
            b"memory.use_hierarchy" => out.append(b"1\n"),
            b"memory.stat" | b"memory.usage_in_bytes" | b"memory.current" => {
                self.cgroup_memory(g, name, &mut out)?
            }
            _ => return Err(EACCES),
        }
        Ok(out.len)
    }

    pub(super) fn cgroup_proc(
        &self,
        pid: Option<u32>,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        let mut out = ProcOutput {
            output,
            offset,
            len: 0,
        };
        if let Some(pid) = pid {
            let process = self.process_table_for_pid(pid).ok_or(ESRCH)?;
            for h in self.cgroups.roots() {
                let mut dir = self.cgroup_process_dir(process, h.slot()).ok_or(ESRCH)?;
                write!(out, "{}:", h.id).unwrap();
                if !h.unified() {
                    write_controllers(&mut out, h.mask, b",");
                    let name = &self.cgroups.names[h.slot()];
                    if !name.is_empty() {
                        if h.mask != 0 {
                            out.append(b",");
                        }
                        write!(out, "name={name}").unwrap();
                    }
                }
                out.append(b":");
                let ram = self.ram.borrow();
                let origin = self.processes[self.active].cgroup_ns[h.slot()];
                let mut common = if origin == 0 { h.root } else { origin };
                let mut path = Vec::new();
                while !self.cgroups.inside(dir, common) {
                    out.append(b"/..");
                    common = self.cgroups.group(common)?.parent;
                }
                while dir != common {
                    path.try_reserve(1).map_err(|_| ENOMEM)?;
                    path.push(ram.linked_name(dir)?);
                    dir = ram.parent(dir)?;
                }
                if path.is_empty() && (origin == 0 || common == origin) {
                    out.append(b"/");
                }
                for name in path.into_iter().rev() {
                    out.append(b"/");
                    out.append(name);
                }
                out.append(b"\n");
            }
        } else {
            out.append(b"#subsys_name\thierarchy\tnum_cgroups\tenabled\n");
            for &(bit, name) in CONTROLLERS {
                let h = self.cgroups.roots().find(|h| h.mask & bit != 0);
                let id = h.map_or(0, |h| h.id);
                let count = h.map_or(1, |h| {
                    self.cgroups
                        .groups
                        .iter()
                        .filter(|g| g.hierarchy.root == h.root && g.available & bit != 0)
                        .count()
                });
                writeln!(out, "{name}\t{id}\t{count}\t1").unwrap();
            }
        }
        Ok(out.len)
    }
}

fn live(pid: usize) -> bool {
    pid != 0 && pid != UNBOUND_PID
}

fn write_controllers(out: &mut ProcOutput<'_>, mask: u8, sep: &[u8]) {
    let mut first = true;
    for &(bit, name) in CONTROLLERS {
        if mask & bit != 0 {
            if !first {
                out.append(sep);
            }
            first = false;
            out.append(name.as_bytes());
        }
    }
    if sep == b" " {
        out.append(b"\n");
    }
}
