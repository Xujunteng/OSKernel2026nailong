//! GPL-3.0-only. Export raw disk bytes for independent host comparison.
use core::ptr::addr_of_mut;

use super::{
    Disk,
    ext4::{Error, ReadAt},
};
use crate::console;

const LBA: u64 = 2;
const SECTOR_BYTES: usize = 512;
const MISSING: &str = "/musl/__nailong_missing_file__";
const FILES: [(&str, &str); 3] = [
    ("script", "/musl/basic_testcode.sh"),
    ("write", "/musl/basic/write"),
    ("getpid", "/musl/basic/getpid"),
];

static mut FILE_BUFFER: [u8; 64 * 1024] = [0; 64 * 1024];

// Use the RV disk probe's record format so the same host decoder checks both.
fn export_bytes(label: &str, bytes: &[u8]) {
    crate::println!("[disk] {} begin len={}", label, bytes.len());
    for (index, chunk) in bytes.chunks(32).enumerate() {
        console::print(format_args!(
            "[disk] {label} hex offset={:08x} ",
            index * 32
        ));
        for byte in chunk {
            console::print(format_args!("{byte:02x}"));
        }
        crate::println!("");
    }
    crate::println!("[disk] {} end", label);
}

pub(crate) fn run() {
    let mut disk = Disk::open().expect("cannot open virtio-blk-pci for disk probe");
    let mut sector = [0; SECTOR_BYTES];
    disk.read_at(LBA * SECTOR_BYTES as u64, &mut sector)
        .expect("cannot read LBA 2");
    export_bytes("sector", &sector);

    let mut fs = disk.mount().expect("cannot mount EXT4 for disk probe");
    // SAFETY: only the boot hart enters the probe once. This BSS buffer is
    // separate from the driver's DMA storage.
    let bytes = unsafe { &mut *addr_of_mut!(FILE_BUFFER) };
    for (label, path) in FILES {
        let (inode, length) = fs
            .read_file(path, bytes)
            .unwrap_or_else(|error| panic!("cannot read {path}: {error:?}"));
        crate::println!(
            "[disk] read_file path={} inode={} len={}",
            path,
            inode,
            length
        );
        export_bytes(label, &bytes[..length]);
    }
    let missing = fs.read_file(MISSING, bytes);
    assert_eq!(missing, Err(Error::NotFound), "lookup of {MISSING}");
    crate::println!("[disk] missing path rejected: NotFound path={}", MISSING);
    crate::println!("[disk] LA sample export complete");
}
