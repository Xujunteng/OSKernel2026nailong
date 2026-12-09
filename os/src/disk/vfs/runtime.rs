// SPDX-License-Identifier: GPL-3.0-only
//! Expose split runtime directories through the normal file namespace.
use super::{Ext4, FileState, Metadata, ReadAt, ext4, fat};

const LP64D_NAME: &[u8] = b"ld-musl-riscv64.so.1";
const LA_LP64D_NAME: &[u8] = b"ld-musl-loongarch-lp64d.so.1";
const LIBGCC_NAME: &[u8] = b"libgcc_s.so.1";
const GLIBC_UNWIND: usize = 0;
const MUSL_LP64D: usize = 1;
const LA_MUSL_LP64D: usize = 2;
pub(super) const NAMES: [&[u8]; 3] = [LIBGCC_NAME, LP64D_NAME, LA_LP64D_NAME];
pub(super) const SLOTS: usize = NAMES.len();
pub(super) const FIRST_INODE: u32 = fat::FIRST - SLOTS as u32;

/// Read-only boot runtime. Its contents stay in kernel rodata, outside the
/// writable workspace; a regular file mapping uses the immutable page cache.
#[derive(Clone, Copy)]
pub(super) struct RuntimeFile {
    pub(super) parent: u32,
    bytes: &'static [u8],
}

impl RuntimeFile {
    pub(super) fn read(self, offset: u64, output: &mut [u8]) -> usize {
        let data = self.bytes.get(offset as usize..).unwrap_or_default();
        let count = output.len().min(data.len());
        output[..count].copy_from_slice(&data[..count]);
        count
    }

    pub(super) fn metadata(self, inode: u32) -> Metadata {
        Metadata {
            inode,
            mode: 0o100555,
            size: self.bytes.len() as u64,
            uid: 0,
            gid: 0,
            rdev: 0,
            links: 1,
            blocks: self.bytes.len().div_ceil(512) as u64,
            atime: (0, 0),
            mtime: (0, 0),
            ctime: (0, 0),
        }
    }
}

const EM_RISCV: u16 = 243;
const EM_LOONGARCH: u16 = 258;
const EF_RISCV_FLOAT_ABI: u32 = 6;

/// Identify an executable ELF64 little-endian shared object for this machine.
fn loader_flags<R: ReadAt>(
    fs: &mut Ext4<'_, R>,
    node: Metadata,
    machine: u16,
) -> Result<Option<u32>, ext4::Error> {
    let mut hdr = [0; 64];
    if !node.is_file()
        || node.mode & 0o111 == 0
        || fs.read_file_at(node.inode, 0, &mut hdr)? != hdr.len()
        || &hdr[..7] != b"\x7fELF\x02\x01\x01"
        || u16::from_le_bytes([hdr[16], hdr[17]]) != 3 // ET_DYN
        || u16::from_le_bytes([hdr[18], hdr[19]]) != machine
    {
        return Ok(None);
    }
    Ok(Some(u32::from_le_bytes(hdr[48..52].try_into().unwrap())))
}

impl FileState {
    pub(super) fn runtime_file(&self, inode: u32) -> Option<RuntimeFile> {
        let slot = inode.checked_sub(FIRST_INODE)? as usize;
        self.runtimes.get(slot).copied().flatten()
    }

    /// Expose a split musl installation at its conventional interpreter and
    /// library search paths. All links live in the case's volatile namespace.
    pub(super) fn install_split_musl<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        machine: u16,
        lp64d: Option<&'static [u8]>,
    ) -> core::result::Result<(), ext4::Error> {
        use ext4::Error::{NotDirectory, NotFound};
        let missing_dir = |fs: &mut Ext4<'_, R>, name: &[u8]| match fs.child(ext4::ROOT, name) {
            Ok(_) => Ok(false),
            Err(NotFound) => Ok(true),
            Err(error) => Err(error),
        };
        let need_lib = missing_dir(fs, b"lib")?;
        let need_lib64 = machine == EM_LOONGARCH && missing_dir(fs, b"lib64")?;
        if !need_lib && !need_lib64 && lp64d.is_none() {
            return Ok(());
        }
        let lib = match fs.resolve(ext4::ROOT, "/musl/lib", true) {
            Ok(dir) if dir.is_directory() => dir,
            Ok(_) | Err(NotFound | NotDirectory) => return Ok(()),
            Err(error) => return Err(error),
        };
        let libc = match fs.resolve(lib.inode, "libc.so", true) {
            Ok(file) => file,
            Err(NotFound | NotDirectory) => return Ok(()),
            Err(error) => return Err(error),
        };
        let Some(flags) = loader_flags(fs, libc, machine)? else {
            return Ok(());
        };
        let loader: &[u8] = match machine {
            EM_RISCV if flags & EF_RISCV_FLOAT_ABI == 0 => b"ld-musl-riscv64-sf.so.1",
            EM_RISCV if flags & EF_RISCV_FLOAT_ABI == 4 => LP64D_NAME,
            EM_LOONGARCH if flags == 0x43 => LA_LP64D_NAME,
            _ => return Ok(()),
        };
        if need_lib || need_lib64 {
            match fs.child(lib.inode, loader) {
                Ok(_) => (),
                Err(NotFound) if need_lib64 && lp64d.is_some() => {
                    self.runtimes[LA_MUSL_LP64D] = lp64d.map(|bytes| RuntimeFile {
                        parent: lib.inode,
                        bytes,
                    });
                }
                Err(NotFound) => {
                    self.add_symlink(lib.inode, loader, "libc.so")
                        .map_err(|_| ext4::Error::Io)?;
                }
                Err(error) => return Err(error),
            }
        }
        if need_lib {
            self.add_symlink(ext4::ROOT, b"lib", "/musl/lib")
                .map_err(|_| ext4::Error::Io)?;
        }
        if need_lib64 {
            self.add_symlink(ext4::ROOT, b"lib64", "/musl/lib")
                .map_err(|_| ext4::Error::Io)?;
        }
        // Install the supplementary runtime only for a split RV musl root.
        // Preserve every existing dentry, even a dangling interpreter symlink.
        if machine == EM_RISCV
            && loader != LP64D_NAME
            && let Some(bytes) = lp64d
        {
            let directory = if need_lib {
                lib
            } else {
                match fs.resolve(ext4::ROOT, "/lib", true) {
                    Ok(dir) if dir.is_directory() => dir,
                    Ok(_) | Err(NotFound | NotDirectory | ext4::Error::SymlinkLoop) => {
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            };
            match fs.child(directory.inode, LP64D_NAME) {
                Err(NotFound) => {
                    self.runtimes[MUSL_LP64D] = Some(RuntimeFile {
                        parent: directory.inode,
                        bytes,
                    })
                }
                Ok(_) => (),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn install_glibc_unwind<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        unwind: Option<&'static [u8]>,
    ) -> Result<(), ext4::Error> {
        if let Some(bytes) = unwind {
            let parent = fs.resolve(ext4::ROOT, "/glibc/lib", true)?.inode;
            match fs.child(parent, LIBGCC_NAME) {
                Err(ext4::Error::NotFound) => {
                    self.runtimes[GLIBC_UNWIND] = Some(RuntimeFile { parent, bytes })
                }
                Ok(_) => (),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The LA musl loader needs /lib64 for PT_INTERP and /lib for DSOs.
    /// The glibc loader shares the interpreter directory but searches /usr/lib64.
    #[cfg(any(target_arch = "loongarch64", test))]
    pub(crate) fn install_la_runtimes<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        musl: &'static [u8],
        unwind: Option<&'static [u8]>,
    ) -> Result<(), ext4::Error> {
        use ext4::Error::{NotDirectory, NotFound, SymlinkLoop};
        const LOADER: &[u8] = b"ld-linux-loongarch-lp64d.so.1";
        const LOADER_PATH: &str = "/glibc/lib/ld-linux-loongarch-lp64d.so.1";
        self.install_split_musl(fs, EM_LOONGARCH, Some(musl))?;
        // A native interpreter directory (including a dangling entry) belongs
        // to the disk. Only supply paths for the split installation.
        match fs.child(ext4::ROOT, b"lib64") {
            Ok(_) => return Ok(()),
            Err(NotFound) => (),
            Err(error) => return Err(error),
        }
        let loader = match fs.resolve(ext4::ROOT, LOADER_PATH, true) {
            Ok(node) => node,
            Err(NotFound | NotDirectory | SymlinkLoop) => return Ok(()),
            Err(error) => return Err(error),
        };
        if loader_flags(fs, loader, EM_LOONGARCH)? != Some(0x43) {
            return Ok(());
        }
        self.install_glibc_unwind(fs, unwind)?;
        if self.ram.borrow().child(ext4::ROOT, b"lib64").is_some() {
            let musl = fs.resolve(ext4::ROOT, "/musl/lib", true)?;
            match fs.child(musl.inode, LOADER) {
                Ok(_) => (),
                Err(NotFound) => {
                    self.add_symlink(musl.inode, LOADER, LOADER_PATH)
                        .map_err(|_| ext4::Error::Io)?;
                }
                Err(error) => return Err(error),
            }
        } else {
            self.add_symlink(ext4::ROOT, b"lib64", "/glibc/lib")
                .map_err(|_| ext4::Error::Io)?;
        }

        let usr = match fs.child(ext4::ROOT, b"usr") {
            Ok(_) => match fs.resolve(ext4::ROOT, "/usr", true) {
                Ok(dir) if dir.is_directory() => dir.inode,
                Ok(_) | Err(NotFound | NotDirectory | SymlinkLoop) => return Ok(()),
                Err(error) => return Err(error),
            },
            Err(NotFound) => self
                .ram
                .borrow_mut()
                .add(ext4::ROOT, b"usr", 0o040755, None)
                .map_err(|_| ext4::Error::Io)?,
            Err(error) => return Err(error),
        };
        // lookup retains existing lower entries (including links) and sees
        // volatile entries too, e.g. when /usr is a disk symlink to /.
        match self.lookup(fs, usr, b"lib64") {
            Ok(_) => (),
            Err(super::ENOENT) => {
                self.add_symlink(usr, b"lib64", "/glibc/lib")
                    .map_err(|_| ext4::Error::Io)?;
            }
            Err(_) => return Err(ext4::Error::Io),
        }
        Ok(())
    }

    /// A split glibc install uses the standard RV interpreter and multiarch
    /// paths. Its loader searches the multiarch directory before /lib. Keep
    /// unversioned musl libraries and libc-specific dlopen objects distinct.
    #[cfg(any(target_arch = "riscv64", test))]
    pub(super) fn install_split_rv_glibc<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        unwind: Option<&'static [u8]>,
    ) -> Result<(), ext4::Error> {
        use ext4::Error::{NotDirectory, NotFound, SymlinkLoop};
        const LOADER: &[u8] = b"ld-linux-riscv64-lp64d.so.1";
        const LOADER_PATH: &str = "/glibc/lib/ld-linux-riscv64-lp64d.so.1";
        // Any existing lower /lib, even a dangling symlink, belongs to the disk.
        match fs.child(ext4::ROOT, b"lib") {
            Ok(_) => return Ok(()),
            Err(NotFound) => (),
            Err(error) => return Err(error),
        }
        let loader = match fs.resolve(ext4::ROOT, LOADER_PATH, true) {
            Ok(node) => node,
            Err(NotFound | NotDirectory | SymlinkLoop) => return Ok(()),
            Err(error) => return Err(error),
        };
        if !loader_flags(fs, loader, EM_RISCV)?.is_some_and(|flags| flags & EF_RISCV_FLOAT_ABI == 4)
        {
            return Ok(());
        }
        // Keep disk-supplied libraries and symlinks, including dangling ones.
        // Install only in this ABI's lower directory. Both glibc aliases below
        // resolve to the same inode; musl retains its own library directory.
        self.install_glibc_unwind(fs, unwind)?;
        // install_split_musl has already populated /lib if it found a musl
        // installation. Otherwise glibc can own the whole conventional path.
        if self.ram.borrow().child(ext4::ROOT, b"lib").is_none() {
            self.add_symlink(ext4::ROOT, b"lib", "/glibc/lib")
                .map_err(|_| ext4::Error::Io)?;
            return Ok(());
        }
        let musl = fs.resolve(ext4::ROOT, "/musl/lib", true)?;
        for (name, path) in [(LOADER, LOADER_PATH), (b"riscv64-linux-gnu", "/glibc/lib")] {
            match fs.child(musl.inode, name) {
                Ok(_) => (),
                Err(NotFound) => {
                    self.add_symlink(musl.inode, name, path)
                        .map_err(|_| ext4::Error::Io)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}
