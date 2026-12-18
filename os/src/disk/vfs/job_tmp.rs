// SPDX-License-Identifier: GPL-3.0-only
//! A supervised job may keep its scratch directory until the last descendant
//! exits. This uses the ordinary RAM workspace, with its existing filesystem,
//! page pool, allocation limits and mount rules.
use super::{FileState, ext4, ram};
use alloc::{string::String, vec::Vec};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Scratch {
    #[default]
    Inactive,
    Pending,
    Directory {
        root: u32,
        generation: u32,
        owner: usize,
    },
}

impl FileState {
    pub(crate) fn begin_scratch(&mut self, pid: usize) {
        if let Some(child) = self.processes.iter_mut().find(|p| p.pid == pid) {
            child.scratch = Scratch::Pending;
        }
    }

    /// Only the first direct job exec may request an environment default.
    /// Do not overmount /tmp or adopt a pre-existing directory.
    pub(crate) fn take_scratch(&mut self, allow: bool) -> Option<String> {
        let proc = &mut self.processes[self.active];
        if proc.scratch != Scratch::Pending {
            return None;
        }
        proc.scratch = Scratch::Inactive;
        if !allow {
            return None;
        }
        let owner = proc.pid;
        let mut ram = self.ram.borrow_mut();
        let tmp = ram.child(ext4::ROOT, b"tmp")?;
        let name = alloc::format!("j{owner:x}");
        if ram.child(tmp, name.as_bytes()).is_some() {
            return None;
        }
        let root = ram.add(tmp, name.as_bytes(), 0o041777, None).ok()?;
        let generation = ram.node_generation(root).ok()?;
        proc.scratch = Scratch::Directory {
            root,
            generation,
            owner,
        };
        Some(alloc::format!("TMPDIR=/tmp/{name}"))
    }

    pub(super) fn finish_scratch(&mut self, scratch: Scratch) {
        let Scratch::Directory {
            root,
            generation,
            owner,
        } = scratch
        else {
            return;
        };
        if self.processes.iter().any(|p| p.scratch == scratch) {
            return;
        }
        {
            let ram = self.ram.borrow();
            let Some(tmp) = ram.child(ext4::ROOT, b"tmp") else {
                return;
            };
            let name = alloc::format!("j{owner:x}");
            if ram.node_generation(root) != Ok(generation)
                || ram.child(tmp, name.as_bytes()) != Some(root)
            {
                return;
            }
        }
        // Walk real RAM dentries only, never following symlinks or mounts.
        // Dentries precede descendants in the work list so unlink in reverse.
        let mut list = Vec::new();
        {
            let ram = self.ram.borrow();
            if self.overlay_uses_inode(root) {
                return;
            }
            let Ok(first) = ram.primary_entry(root) else {
                return;
            };
            if list.try_reserve(1).is_err() {
                return;
            }
            list.push((first, root, true));
            let mut cursor = 0;
            while cursor < list.len() {
                let (_, dir, descend) = list[cursor];
                cursor += 1;
                if !descend {
                    continue;
                }
                for (_, inode, kind, name) in ram.children(dir, 0) {
                    // Reject imported entries, aliases and any overlay backing.
                    // An external rename must never transfer cleanup ownership.
                    if !ram.owned_scratch(inode, root, generation) || self.overlay_uses_inode(inode)
                    {
                        return;
                    }
                    let Some(entry) = ram.entry(dir, name) else {
                        return;
                    };
                    if list.len() >= ram::SLOTS || list.try_reserve(1).is_err() {
                        return;
                    }
                    list.push((entry, inode, kind == 4));
                }
            }
        }
        let inside = |inode| self.ram.borrow().in_subtree(root, inode);
        if self
            .instances
            .iter()
            .any(|i| inside(i.root) || inside(i.covered.inode))
            || self.mount_busy_except_loops(inside)
        {
            return;
        }
        self.retire_scratch_loops(scratch, root);
        if self
            .loops
            .uses_any(|inode| self.ram.borrow().in_subtree(root, inode))
        {
            return;
        }
        for (entry, inode, _) in list.into_iter().rev() {
            if self.ram.borrow_mut().detach(entry).is_err() {
                return;
            }
            self.collect_dentry(Some(entry), inode);
        }
    }
}
