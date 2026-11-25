//! Read the historical contest program through guest PCI/EXT4 and execute those same bytes.
use core::ptr::addr_of_mut;

use crate::{console, la_disk, la_user_cpu, sha256};

const WRITE_SIZE: usize = 60_224;
// C's pre-20250615 /musl/basic/write, recorded in tools/loongarch-firstcase-fixture.json.
// The minimal loader enters this self-contained PIE without a userspace dynamic linker.
const WRITE_SHA256: [u8; 32] = [
    0x2c, 0x8f, 0x2f, 0x4e, 0xc7, 0xc5, 0xe0, 0xd8, 0xa9, 0x88, 0x90, 0x01, 0xd7, 0x38, 0xd8, 0xdc,
    0x74, 0x5e, 0xe1, 0x1e, 0x77, 0x8f, 0x3b, 0x98, 0x44, 0xe3, 0x77, 0x9c, 0x2c, 0x7c, 0xd8, 0x46,
];
static mut DISK_ELF: [u8; WRITE_SIZE] = [0; WRITE_SIZE];

pub fn run() -> ! {
    // SAFETY: called once on the sole boot CPU before user entry. This private BSS
    // buffer stays in kernel memory, and is never used as a guest DMA ring.
    let buffer = unsafe { &mut *addr_of_mut!(DISK_ELF) };
    let size = la_disk::read_write(buffer).expect("cannot read /musl/basic/write from EXT4");
    let elf = &buffer[..size];
    let digest = sha256::digest(elf);
    console::print(format_args!(
        "[la-firstcase] loaded path=/musl/basic/write bytes={size} sha256="
    ));
    for byte in digest {
        console::print(format_args!("{byte:02x}"));
    }
    crate::println!("");
    assert!(
        size == WRITE_SIZE && digest == WRITE_SHA256,
        "disk ELF differs from fixture"
    );
    la_user_cpu::run(elf)
}
