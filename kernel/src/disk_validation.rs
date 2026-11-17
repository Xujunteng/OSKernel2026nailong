//! Explicit opt-in probes, run after the normal boot self-checks.
use crate::virtio_blk::BlockDevice;

pub fn export(label: &str, data: &[u8]) {
    crate::println!("[disk] {} begin len={}", label, data.len());
    for (index, chunk) in data.chunks(32).enumerate() {
        crate::console::print(format_args!(
            "[disk] {} hex offset={:08x} ",
            label,
            index * 32
        ));
        for byte in chunk {
            crate::console::print(format_args!("{:02x}", byte));
        }
        crate::println!("");
    }
    crate::println!("[disk] {} end", label);
}

pub fn run() {
    let mut disk = BlockDevice::discover().expect("read-only VirtIO block discovery");
    let mut sector = [0; 512];
    disk.read_sector(2, &mut sector).expect("read LBA 2");
    crate::println!("[disk] sector lba=2 offset=1024");
    export("sector", &sector);
    assert!(matches!(
        disk.read_sector(disk.capacity(), &mut sector),
        Err(crate::virtio_blk::Error::OutOfRange)
    ));
    crate::println!("[disk] out-of-range read rejected: OutOfRange");
    #[cfg(feature = "disk-readonly")]
    validate_file(&mut disk);
    crate::println!("[disk] validation complete");
}

#[cfg(feature = "disk-readonly")]
impl crate::ext4::ReadAt for BlockDevice {
    fn size_bytes(&self) -> u64 {
        self.capacity().saturating_mul(512)
    }

    fn read_at(&mut self, offset: u64, output: &mut [u8]) -> Result<(), crate::ext4::Error> {
        if offset
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.size_bytes())
        {
            return Err(crate::ext4::Error::Io);
        }
        let mut sector = [0; 512];
        let mut done = 0;
        while done < output.len() {
            let position = offset + done as u64;
            self.read_sector(position / 512, &mut sector)
                .map_err(|_| crate::ext4::Error::Io)?;
            let start = (position % 512) as usize;
            let count = core::cmp::min(512 - start, output.len() - done);
            output[done..done + count].copy_from_slice(&sector[start..start + count]);
            done += count;
        }
        Ok(())
    }
}

#[cfg(feature = "disk-readonly")]
fn validate_file(disk: &mut BlockDevice) {
    use crate::ext4::{Error, Ext4};
    const PATH: &str = "/musl/basic_testcode.sh";
    const MISSING: &str = "/musl/__nailong_missing_file__";
    let mut fs = Ext4::open(disk).expect("read-only EXT4 open");
    let mut bytes = [0; 4096];
    let (inode, size) = fs
        .read_file(PATH, &mut bytes)
        .expect("read target path from EXT4");
    crate::println!("[ext4] file path={} inode={} len={}", PATH, inode, size);
    export("file", &bytes[..size]);
    match fs.read_file(MISSING, &mut bytes) {
        Err(Error::NotFound) => {
            crate::println!("[ext4] error path={} error=NotFound expected=true", MISSING);
        }
        other => panic!("missing-path probe must return NotFound: {:?}", other),
    }
}
