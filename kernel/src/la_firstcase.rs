//! Run the selected contest cases in order using one read-only EXT4 mount.
use core::ptr::addr_of_mut;

use crate::{console, la_disk, la_user_cpu, platform, sha256};

struct Case {
    path: &'static str,
    size: usize,
    sha256: [u8; 32],
}

// Original on-disk ELF identities, measured on the host (see tools/*case-fixture.json).
const CASES: &[Case] = &[
    Case {
        path: "/musl/basic/write",
        size: 60_224,
        sha256: [
            0x2c, 0x8f, 0x2f, 0x4e, 0xc7, 0xc5, 0xe0, 0xd8, 0xa9, 0x88, 0x90, 0x01, 0xd7, 0x38,
            0xd8, 0xdc, 0x74, 0x5e, 0xe1, 0x1e, 0x77, 0x8f, 0x3b, 0x98, 0x44, 0xe3, 0x77, 0x9c,
            0x2c, 0x7c, 0xd8, 0x46,
        ],
    },
    #[cfg(feature = "la-two-cases")]
    Case {
        path: "/musl/basic/getpid",
        size: 60_064,
        sha256: [
            0x87, 0x35, 0xf3, 0xf5, 0x1a, 0xbe, 0xc6, 0x34, 0x53, 0xf7, 0x12, 0x05, 0x6b, 0xd6,
            0xc4, 0x90, 0x5e, 0x16, 0x58, 0x0a, 0xb0, 0x77, 0x86, 0x38, 0x09, 0x44, 0x2d, 0x95,
            0x16, 0x75, 0x68, 0xce,
        ],
    },
];

static mut DISK_ELF: [u8; 64 * 1024] = [0; 64 * 1024];

pub fn run() -> ! {
    let mut disk = la_disk::Disk::open().expect("cannot open read-only virtio-blk-pci");
    let mut fs = disk.mount().expect("cannot mount EXT4");
    // SAFETY: sole boot CPU, one synchronous runner. PLV3 only receives
    // copies in separate user pages, and never sees this reusable buffer.
    let buffer = unsafe { &mut *addr_of_mut!(DISK_ELF) };
    let mut statuses = [0; CASES.len()];
    #[cfg(feature = "la-two-cases")]
    crate::println!("#### OS COMP TEST GROUP START basic-musl ####");
    for (index, case) in CASES.iter().enumerate() {
        let (_, size) = fs
            .read_file(case.path, buffer)
            .unwrap_or_else(|error| panic!("cannot read {}: {error:?}", case.path));
        let elf = &buffer[..size];
        let digest = sha256::digest(elf);
        console::print(format_args!(
            "[la-firstcase] loaded path={} bytes={size} sha256=",
            case.path
        ));
        for byte in digest {
            console::print(format_args!("{byte:02x}"));
        }
        crate::println!("");
        assert!(
            size == case.size && digest == case.sha256,
            "disk ELF differs for {}",
            case.path
        );

        let pid = index + 1;
        let status = la_user_cpu::run(elf, case.path, pid);
        statuses[index] = status;
        #[cfg(feature = "la-two-cases")]
        crate::println!(
            "[la-batch] reaped pid={} path={} code={}",
            pid,
            case.path,
            status
        );
    }
    #[cfg(feature = "la-two-cases")]
    {
        crate::println!("#### OS COMP TEST GROUP END basic-musl ####");
        crate::println!("[la-batch] shutdown after {} cases", statuses.len());
    }
    platform::shutdown(statuses.iter().any(|&code| code != 0))
}
