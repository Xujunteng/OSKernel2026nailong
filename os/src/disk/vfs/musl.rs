// SPDX-License-Identifier: GPL-3.0-only
//! Resolve musl interpreter names through the normal file namespace.
use super::{Ext4, FileState, Metadata, ReadAt, ext4, fat};

pub(super) const LP64D_NAME: &[u8] = b"ld-musl-riscv64.so.1";
pub(super) const INODE: u32 = fat::FIRST - 1;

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

    pub(super) fn metadata(self) -> Metadata {
        Metadata {
            inode: INODE,
            mode: 0o100555,
            size: self.bytes.len() as u64,
            uid: 0,
            gid: 0,
            links: 1,
            blocks: self.bytes.len().div_ceil(512) as u64,
            atime: (0, 0),
            mtime: (0, 0),
            ctime: (0, 0),
        }
    }
}

impl FileState {
    /// Expose a split musl installation at its conventional interpreter and
    /// library search paths. All links live in the case's volatile namespace.
    pub(super) fn install_split_musl<R: ReadAt>(
        &mut self,
        fs: &mut Ext4<'_, R>,
        machine: u16,
        lp64d: Option<&'static [u8]>,
    ) -> core::result::Result<(), ext4::Error> {
        use ext4::Error::{NotDirectory, NotFound};
        const EM_RISCV: u16 = 243;
        const EM_LOONGARCH: u16 = 258;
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
            Ok(file) if file.is_file() && file.mode & 0o111 != 0 => file,
            Ok(_) | Err(NotFound | NotDirectory) => return Ok(()),
            Err(error) => return Err(error),
        };
        let mut hdr = [0; 64];
        // The split root must contain an executable libc matching this guest ABI.
        const ET_DYN: u16 = 3;
        const EF_RISCV_FLOAT_ABI: u8 = 6;
        if fs.read_file_at(libc.inode, 0, &mut hdr)? != hdr.len()
            || &hdr[..7] != b"\x7fELF\x02\x01\x01"
            || u16::from_le_bytes([hdr[16], hdr[17]]) != ET_DYN
            || u16::from_le_bytes([hdr[18], hdr[19]]) != machine
        {
            return Ok(());
        }
        let flags = u32::from_le_bytes(hdr[48..52].try_into().unwrap());
        let loader: &[u8] = match machine {
            EM_RISCV if hdr[48] & EF_RISCV_FLOAT_ABI == 0 => b"ld-musl-riscv64-sf.so.1",
            EM_RISCV if hdr[48] & EF_RISCV_FLOAT_ABI == 4 => LP64D_NAME,
            EM_LOONGARCH if flags == 0x43 => b"ld-musl-loongarch-lp64d.so.1",
            _ => return Ok(()),
        };
        if need_lib || need_lib64 {
            match fs.child(lib.inode, loader) {
                Ok(_) => (),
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
                    self.runtime = Some(RuntimeFile {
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
}
