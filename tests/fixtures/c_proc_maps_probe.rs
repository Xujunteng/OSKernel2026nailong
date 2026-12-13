// SPDX-License-Identifier: GPL-3.0-only
//! Inspect real mmap and mprotect state through procfs on both disk-suite kernels.
#![no_std]
#![no_main]

use core::arch::asm;
use core::fmt::{self, Write};

fn syscall(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: the probe passes Linux userspace syscall arguments.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => result,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") f,
             options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => result,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack));
    }
    result
}

fn finish(code: usize) -> ! {
    syscall(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn require(condition: bool, step: usize) {
    if !condition {
        finish(step);
    }
}

fn open(name: &[u8], step: usize) -> usize {
    let fd = syscall(
        56,
        [(-100isize) as usize, name.as_ptr() as usize, 0, 0, 0, 0],
    );
    require(fd >= 0, step);
    fd as usize
}

fn load_maps(name: &[u8], out: &mut [u8], step: usize) -> usize {
    let fd = open(name, step);
    let mut count = 0;
    loop {
        require(count < out.len(), step);
        let read = syscall(
            63,
            [
                fd,
                out.as_mut_ptr() as usize + count,
                97.min(out.len() - count),
                0,
                0,
                0,
            ],
        );
        require(read >= 0, step);
        if read == 0 {
            break;
        }
        count += read as usize;
    }
    require(syscall(57, [fd, 0, 0, 0, 0, 0]) == 0, step);
    count
}

struct Text([u8; 100], usize);

impl Text {
    fn new() -> Self {
        Self([0; 100], 0)
    }

    fn bytes(&self) -> &[u8] {
        &self.0[..self.1]
    }
}

impl Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.1 + text.len();
        self.0
            .get_mut(self.1..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.1 = end;
        Ok(())
    }
}

fn entry(out: &[u8], start: usize, mode: &str, offset: usize, path: &[u8]) -> bool {
    let mut prefix = Text::new();
    write!(
        prefix,
        "{start:08x}-{:08x} {mode} {offset:08x} ",
        start + 4096
    )
    .unwrap();
    out.split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(prefix.bytes()) && line.ends_with(path))
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    let fd = open(b"/payload\0", 1);
    let file = syscall(222, [0, 4096, 1, 1, fd, 4096]);
    require(file > 0, 2);
    require(syscall(57, [fd, 0, 0, 0, 0, 0]) == 0, 3);
    let anon = syscall(222, [0, 4096, 3, 0x22, usize::MAX, 0]);
    require(anon > 0, 4);
    let (file, anon) = (file as usize, anon as usize);

    let mut out = [0; 4096];
    let len = load_maps(b"/proc/self/maps\0", &mut out, 5);
    require(entry(&out[..len], file, "r--s", 4096, b"/payload"), 6);
    require(entry(&out[..len], anon, "rw-p", 0, b" 0"), 7);
    require(
        out[..len]
            .split(|byte| *byte == b'\n')
            .any(|line| line.ends_with(b"/c_proc_maps_probe")),
        8,
    );
    require(out[..len].windows(7).any(|bytes| bytes == b"[stack]"), 9);

    let mut pipe = [0i32; 2];
    require(
        syscall(59, [pipe.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
        10,
    );
    let child = syscall(220, [17, 0, 0, 0, 0, 0]);
    require(child >= 0, 11);
    if child == 0 {
        require(syscall(226, [anon, 4096, 0, 0, 0, 0]) == 0, 12);
        let byte = [1u8];
        require(
            syscall(64, [pipe[1] as usize, byte.as_ptr() as usize, 1, 0, 0, 0]) == 1,
            13,
        );
        // Wait for the parent to read this task's address space.
        let pending = [10isize, 0];
        syscall(101, [pending.as_ptr() as usize, 0, 0, 0, 0, 0]);
        finish(14);
    }
    let mut ready = [0u8];
    require(
        syscall(
            63,
            [pipe[0] as usize, ready.as_mut_ptr() as usize, 1, 0, 0, 0],
        ) == 1,
        15,
    );
    let mut name = Text::new();
    write!(name, "/proc/{child}/maps\0").unwrap();
    let len = load_maps(name.bytes(), &mut out, 16);
    require(entry(&out[..len], anon, "---p", 0, b" 0"), 17);
    require(entry(&out[..len], file, "r--s", 4096, b"/payload"), 18);
    require(syscall(129, [child as usize, 9, 0, 0, 0, 0]) == 0, 19);
    let mut status = 0i32;
    require(
        syscall(
            260,
            [child as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
        ) == child,
        20,
    );
    require(status == 9, 21);
    require(syscall(215, [anon, 4096, 0, 0, 0, 0]) == 0, 22);
    let len = load_maps(b"/proc/self/maps\0", &mut out, 23);
    require(!entry(&out[..len], anon, "rw-p", 0, b" 0"), 24);
    let marker = b"proc maps verified live file offsets permissions and child mappings\n";
    syscall(64, [1, marker.as_ptr() as usize, marker.len(), 0, 0, 0]);
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
