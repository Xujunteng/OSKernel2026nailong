//! Run the selected contest cases in order using one read-only EXT4 mount.
use core::ptr::addr_of_mut;

#[cfg(not(feature = "la-suite"))]
use crate::{console, sha256};
use crate::{la_disk, la_user_cpu, platform};

#[cfg(not(feature = "la-suite"))]
struct Case {
    path: &'static str,
    size: usize,
    sha256: [u8; 32],
}

// Original on-disk ELF identities, measured on the host (see tools/*case-fixture.json).
#[cfg(not(feature = "la-suite"))]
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

#[cfg(not(feature = "la-suite"))]
static mut DISK_ELF: [u8; 64 * 1024] = [0; 64 * 1024];

#[cfg(not(feature = "la-suite"))]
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

#[cfg(feature = "la-suite")]
static mut SUITE_FILE_PAGES: crate::vfs::FilePages = crate::vfs::FilePages::new();

// SAFETY: the static pool is exclusively assigned to this FileState at
// initialization and is never borrowed independently by the suite.
#[cfg(feature = "la-suite")]
static SUITE_RAM: crate::vfs::RamStorage =
    unsafe { crate::vfs::RamStorage::new(&mut *addr_of_mut!(SUITE_FILE_PAGES)) };

#[cfg(feature = "la-suite")]
static mut SUITE_FILES: crate::vfs::FileState =
    crate::vfs::FileState::new(&SUITE_RAM).with_vm_memory(crate::la_user_cpu::suite_vm::memory);

#[cfg(feature = "la-suite")]
static mut SUITE_ELF: [u8; crate::suite::MAX_ELF_BYTES] = [0; crate::suite::MAX_ELF_BYTES];

#[cfg(feature = "la-suite")]
pub fn run() -> ! {
    use crate::suite::{self, Outcome};
    let mut disk = la_disk::Disk::open().expect("cannot open read-only virtio-blk-pci");
    let mut fs = disk.mount().expect("cannot mount EXT4");
    // SAFETY: sole boot CPU, one program at a time, buffer never mapped into PLV3.
    let buffer = unsafe { &mut *addr_of_mut!(SUITE_ELF) };
    assert!(
        crate::vfs::FileState::supports(&fs),
        "EXT4 inode range overlaps workspace"
    );
    // SAFETY: same single-hart ownership as the ELF buffer.
    let files = unsafe { &mut *addr_of_mut!(SUITE_FILES) };
    files
        .attach_rtc(&mut fs, crate::la::rtc::read_time)
        .expect("attach LoongArch RTC");
    files.attach_entropy(Some(read_entropy as crate::vfs::EntropySource));
    #[cfg(feature = "official")]
    let scripts = suite::official::discover(&mut fs).expect("scan EXT4 for contest scripts");
    let mut supervisor = la_user_cpu::SuiteSupervisor::new();
    let execute = |case: &suite::Case<'_>| {
        let (inode, size) = match fs.read_file(case.path, buffer) {
            Ok(file) => file,
            Err(error) => {
                suite::reportln!("[c-suite] disk error {:?}", error);
                return Outcome::Load("disk read");
            }
        };
        #[cfg(not(feature = "official"))]
        if let Err(error) = suite::verify(case, &buffer[..size]) {
            return error;
        }
        let cwd = match fs.resolve(crate::ext4::ROOT, case.cwd, true) {
            Ok(cwd) if cwd.is_directory() => cwd,
            _ => return Outcome::Load("cannot open case cwd"),
        };
        if let Err(error) = files.start_case(&mut fs, cwd.inode, case.workspace) {
            crate::suite::reportln!("[c-suite] workspace: {:?}", error);
            return Outcome::Load("cannot prepare case workspace");
        }
        let buf_len = buffer.len();
        let mut suite_files = la_user_cpu::SuiteFiles {
            descriptors: files,
            disk: &mut fs,
            elf_buffer: buffer,
            cached_exec: Some((inode, size)),
            exec_cache: crate::linux_exec::ExecBufferCache::seeded(Some((inode, size)), buf_len),
            user_timeout_ms: case.user_timeout_ms,
            #[cfg(feature = "ltp-target-timeout")]
            target_seconds: case.target_seconds,
        };
        match supervisor.run_child(size, case.path, case.args, &mut suite_files) {
            Ok(la_user_cpu::Stop::Exit(code)) => Outcome::Exit(code),
            Ok(la_user_cpu::Stop::Fault) => Outcome::Fault,
            Ok(la_user_cpu::Stop::Timeout) => Outcome::Timeout,
            Err(reason) => Outcome::Load(reason),
        }
    };
    #[cfg(feature = "official")]
    let failed = suite::official::run(&scripts, execute);
    #[cfg(not(feature = "official"))]
    let failed = suite::run(execute);
    platform::shutdown(failed)
}

#[cfg(feature = "la-suite")]
fn read_entropy(output: &mut [u8]) -> Result<usize, isize> {
    use crate::la::entropy::{Error, fill};
    // The suite dispatches syscalls on the boot hart after PLV3 returns to
    // the interrupt-masked platform context. No other caller shares the queue.
    match unsafe { fill(output) } {
        Ok(n) => Ok(n),
        Err(Error::Unavailable) => crate::la::entropy::read_boot_random(output),
        Err(Error::TimedOut) => Err(-110),
        Err(Error::Setup | Error::InvalidCompletion) => Err(-5),
    }
}
