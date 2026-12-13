// SPDX-License-Identifier: GPL-3.0-only
//! Format one process's live VM snapshot for procfs.
use super::{ENOENT, Ext4, FIRST_INODE, FileState, MAX_PATH, OpenName, ReadAt, Result, procfs};
#[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
use super::{MappingSource, Object};
use alloc::vec::Vec;
use core::fmt::Write;
use procfs::ProcOutput;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum MapObject {
    Anonymous,
    Heap,
    Stack,
    Executable,
    Interpreter,
    File { inode: u32, name: Option<usize> },
    Sysv { id: u32, key: u32 },
}

impl MapObject {
    fn has_offset(self) -> bool {
        matches!(
            self,
            Self::Executable | Self::Interpreter | Self::File { .. } | Self::Sysv { .. }
        )
    }
}

struct Mapping {
    start: usize,
    end: usize,
    prot: u8,
    shared: bool,
    offset: usize,
    object: MapObject,
}

#[derive(Default)]
pub(crate) struct ProcMaps {
    ranges: Vec<Mapping>,
    names: Vec<OpenName>,
}

impl ProcMaps {
    pub(crate) fn push(
        &mut self,
        start: usize,
        end: usize,
        prot: u8,
        shared: bool,
        offset: usize,
        object: MapObject,
    ) -> Result<()> {
        if let Some(last) = self.ranges.last_mut()
            && last.end == start
            && last.prot == prot
            && last.shared == shared
            && last.object == object
            && (!object.has_offset() || last.offset + (last.end - last.start) == offset)
        {
            last.end = end;
            return Ok(());
        }
        self.ranges.try_reserve(1).map_err(|_| -12isize)?;
        self.ranges.push(Mapping {
            start,
            end,
            prot,
            shared,
            offset,
            object,
        });
        Ok(())
    }

    pub(crate) fn sort(&mut self) {
        self.ranges.sort_unstable_by_key(|map| map.start);
    }

    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn mapped_file(&mut self, file: &MappingSource) -> Result<MapObject> {
        let inode = file.inode();
        let name = if inode >= FIRST_INODE || file.name.len == 0 {
            None
        } else if let Some(index) = self.names.iter().position(|name| *name == file.name) {
            Some(index)
        } else {
            self.names.try_reserve(1).map_err(|_| -12isize)?;
            let index = self.names.len();
            self.names.push(file.name);
            Some(index)
        };
        Ok(MapObject::File { inode, name })
    }
}

impl FileState {
    #[cfg(any(target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn proc_maps_request(&self, id: usize, args: [usize; 6]) -> Option<u32> {
        let fd = match id {
            63 | 65 | 67 | 69 | 76 | 285 | 286 => args[0],
            71 => args[1],
            _ => return None,
        };
        let Object::Node(inode) = self.open_file(fd).ok()?.1.object else {
            return None;
        };
        // The architecture has already published this syscall's snapshot.
        procfs::maps_pid(inode).filter(|&pid| self.can_read_maps(pid) == Ok(true))
    }

    #[cfg(any(test, target_arch = "riscv64", target_arch = "loongarch64"))]
    pub(crate) fn set_proc_maps(&mut self, pid: u32, maps: Result<ProcMaps>) {
        self.proc_maps = Some((pid, maps));
    }

    pub(super) fn read_proc_maps<R: ReadAt>(
        &self,
        fs: &mut Ext4<'_, R>,
        pid: u32,
        offset: u64,
        output: &mut [u8],
    ) -> Result<usize> {
        if !self.can_read_maps(pid)? {
            return Err(-13);
        }
        let table = self.process_table_for_pid(pid).ok_or(ENOENT)?;
        let Some((_, maps)) = self.proc_maps.as_ref().filter(|(owner, _)| *owner == pid) else {
            return Ok(0);
        };
        let maps = maps.as_ref().map_err(|&err| err)?;
        let mut out = ProcOutput {
            offset,
            output,
            len: 0,
        };
        let mut path = [0; MAX_PATH];
        for map in &maps.ranges {
            let image = self.proc.image_mapping(table, map.object);
            let inode = match map.object {
                MapObject::File { inode, .. } | MapObject::Sysv { id: inode, .. } => inode,
                _ => image.map_or(0, |image| image.inode),
            };
            let device = if matches!(map.object, MapObject::Sysv { .. }) {
                super::blocks::DeviceNumber { major: 0, minor: 0 }
            } else {
                self.stat_device(inode)
            };
            let mode = |bit, letter| if map.prot & bit != 0 { letter } else { '-' };
            write!(
                out,
                "{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {}",
                map.start,
                map.end,
                mode(1, 'r'),
                mode(2, 'w'),
                mode(4, 'x'),
                if map.shared { 's' } else { 'p' },
                map.offset,
                device.major,
                device.minor,
                inode,
            )
            .unwrap();
            match map.object {
                MapObject::Heap => out.append(b" [heap]"),
                MapObject::Stack => out.append(b" [stack]"),
                MapObject::Sysv { key, .. } => write!(out, " /SYSV{key:08x}").unwrap(),
                _ => {
                    let size = match (image, map.object) {
                        (Some(image), _) => self.exe_path(fs, image, &mut path),
                        (None, _) if inode >= FIRST_INODE => {
                            self.proc_ram_path(fs, inode, &mut path)
                        }
                        (
                            None,
                            MapObject::File {
                                name: Some(index), ..
                            },
                        ) => {
                            let name = &maps.names[index];
                            self.proc_open_name_path(fs, name, &mut path)
                        }
                        _ => Ok(0),
                    };
                    if let Ok(size @ 1..) = size {
                        out.append(b" ");
                        for byte in &path[..size] {
                            if *byte == b'\n' {
                                out.append(b"\\012");
                            } else {
                                out.append(core::slice::from_ref(byte));
                            }
                        }
                    }
                }
            }
            out.append(b"\n");
            if out.len == out.output.len() {
                break;
            }
        }
        Ok(out.len)
    }
}
