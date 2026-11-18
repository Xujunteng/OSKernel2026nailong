//! Synthetic layouts test parser failure boundaries independently of QEMU.
#[macro_export]
macro_rules! println {
    ($($args:tt)*) => { std::println!($($args)*) };
}
#[path = "../os/src/disk/ext4.rs"]
mod ext4;
use ext4::{Error, Ext4, ReadAt};

struct Image(Vec<u8>);
impl ReadAt for Image {
    fn size_bytes(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let end = start.checked_add(out.len()).ok_or(Error::Io)?;
        out.copy_from_slice(self.0.get(start..end).ok_or(Error::Io)?);
        Ok(())
    }
}
fn put16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn sample() -> Image {
    let mut data = vec![0; 16 * 4096];
    let sb = &mut data[1024..2048];
    for (offset, value) in [
        (0, 8),
        (4, 16),
        (0x18, 2),
        (0x20, 16),
        (0x28, 8),
        (0x4c, 1),
        (0x60, 0x42),
    ] {
        put32(sb, offset, value);
    }
    for (offset, value) in [(0x38, 0xef53), (0x3a, 1), (0x58, 256)] {
        put16(sb, offset, value);
    }
    put32(&mut data, 4096 + 8, 2); // Group 0 inode table.
    for (number, mode, size, block, length) in [(2, 0x4000, 4096, 3, 1), (3, 0x8000, 5000, 4, 2)] {
        let inode = &mut data[8192 + (number - 1) * 256..8192 + number * 256];
        put16(inode, 0, mode);
        put32(inode, 4, size);
        put32(inode, 0x20, 0x80000);
        put16(inode, 0x28, 0xf30a);
        put16(inode, 0x2a, 1);
        put16(inode, 0x2c, 4);
        put16(inode, 0x38, length);
        put32(inode, 0x3c, block);
    }
    put32(&mut data, 3 * 4096, 3);
    put16(&mut data, 3 * 4096 + 4, 4096);
    data[3 * 4096 + 6] = 4;
    data[3 * 4096 + 7] = 1;
    data[3 * 4096 + 8..3 * 4096 + 12].copy_from_slice(b"file");
    for i in 0..5000 {
        data[4 * 4096 + i] = (i % 251) as u8;
    }
    Image(data)
}

#[test]
fn reads_multiple_blocks_and_stops_at_eof() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut bytes = [0xa5; 6000];
    assert_eq!(fs.read_file("/file", &mut bytes), Ok((3, 5000)));
    for (i, byte) in bytes[..5000].iter().enumerate() {
        assert_eq!(*byte, (i % 251) as u8);
    }
    assert!(bytes[5000..].iter().all(|byte| *byte == 0xa5));
}

#[test]
fn path_and_buffer_errors_are_distinct() {
    let mut image = sample();
    let mut fs = Ext4::open(&mut image).unwrap();
    let mut bytes = [0; 6000];
    assert_eq!(fs.read_file("/missing", &mut bytes), Err(Error::NotFound));
    assert_eq!(
        fs.read_file("/file/child", &mut bytes),
        Err(Error::NotDirectory)
    );
    assert_eq!(
        fs.read_file("/file", &mut bytes[..100]),
        Err(Error::BufferTooSmall)
    );
    for path in ["relative", "/../file", "/./file", "//file", "/file/"] {
        assert_eq!(fs.read_file(path, &mut bytes), Err(Error::InvalidPath));
    }
}

#[test]
fn rejects_recovery_unsupported_features_and_bad_checksum() {
    for (offset, value, expected) in [
        (0x60, 0x46, Error::DirtyFilesystem),
        (0x60, 0x1042, Error::UnsupportedFeatures),
        (0x64, 0x400, Error::Checksum),
    ] {
        let mut image = sample();
        put32(&mut image.0, 1024 + offset, value);
        assert!(matches!(Ext4::open(&mut image), Err(error) if error == expected));
    }
}

#[test]
fn rejects_bad_directory_and_extent_bounds() {
    for bad_directory in [true, false] {
        let mut image = sample();
        if bad_directory {
            put16(&mut image.0, 3 * 4096 + 4, 0);
        } else {
            put32(&mut image.0, 8192 + 2 * 256 + 0x3c, 16);
        }
        let mut fs = Ext4::open(&mut image).unwrap();
        assert_eq!(
            fs.read_file("/file", &mut [0; 6000]),
            Err(Error::CorruptMetadata)
        );
    }
}
