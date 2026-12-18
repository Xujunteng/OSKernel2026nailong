// SPDX-License-Identifier: GPL-3.0-only
//! Validate LoongArch sched_attr and actual FIFO dispatch from PLV3.
#![no_main]
#![no_std]

use core::{
    arch::{asm, global_asm},
    ptr,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

const GET: usize = 275;
const SET: usize = 274;
const SIZE: usize = 56;

fn call(nr: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let ret;
    unsafe {
        asm!("syscall 0", in("$a7") nr, inlateout("$a0") a => ret,
             in("$a1") b, in("$a2") c, in("$a3") d, in("$a4") e, in("$a5") f,
             options(nostack))
    }
    ret
}

fn exit(code: usize) -> ! {
    call(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(ok: bool, code: usize) {
    if !ok {
        exit(code)
    }
}

fn set(tid: usize, priority: u32, flags: u64) -> isize {
    let mut b = [0; SIZE];
    b[..4].copy_from_slice(&(SIZE as u32).to_le_bytes());
    b[4..8].copy_from_slice(&u32::from(priority != 0).to_le_bytes());
    b[8..16].copy_from_slice(&flags.to_le_bytes());
    b[20..24].copy_from_slice(&priority.to_le_bytes());
    call(SET, [tid, b.as_ptr() as usize, 0, 0, 0, 0])
}

fn get(tid: usize, expected: u32, code: usize) {
    let mut b = [0; SIZE];
    check(
        call(GET, [tid, b.as_mut_ptr() as usize, SIZE, 0, 0, 0]) == 0,
        code,
    );
    check(
        u32::from_le_bytes(b[4..8].try_into().unwrap()) == u32::from(expected != 0),
        code,
    );
    check(
        u32::from_le_bytes(b[20..24].try_into().unwrap()) == expected,
        code,
    );
}

global_asm!(
    ".global start_fifo_worker",
    "start_fifo_worker:",
    "move $t0, $a0",
    "move $t3, $a2",
    "move $t4, $a3",
    "move $a2, $zero",
    "move $a3, $zero",
    "li.w $a0, 0x10f00",
    "li.w $a7, 220",
    "syscall 0",
    "bnez $a0, 1f",
    "beqz $t0, 2f",
    "li.w $t1, 1",
    // A tight identity loop must stay preemptible. Stop advancing the
    // counter on any PID/PPID/TID mix-up so the parent detects it.
    "0: li.w $a7, 172",
    "syscall 0",
    "bne $a0, $t3, 2f",
    "li.w $a7, 173",
    "syscall 0",
    "bne $a0, $t4, 2f",
    "li.w $a7, 178",
    "syscall 0",
    "beq $a0, $t3, 2f",
    "blez $a0, 2f",
    "amadd_db.w $t2, $t1, $t0",
    "b 0b",
    "1: ret",
    "2: b 2b",
);
unsafe extern "C" {
    fn start_fifo_worker(counter: usize, child_stack: usize, leader: usize, parent: usize)
    -> isize;
}

fn monotonic_ns() -> u64 {
    let mut t = [0u64; 2];
    check(call(113, [1, t.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0, 37);
    t[0] * 1_000_000_000 + t[1]
}

fn fork() -> isize {
    call(220, [17, 0, 0, 0, 0, 0])
}

fn wait(pid: isize, code: usize) {
    let mut status = -1i32;
    check(pid > 0, code);
    check(
        call(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == pid,
        code,
    );
    check(status == 0, code);
}

const FIFO_RAN: u32 = 4;

#[repr(C)]
struct RotationCounters {
    progress: [AtomicU32; 4],
    handoff: AtomicU32,
    repeated: AtomicU32,
    rotated: AtomicU32,
}

impl RotationCounters {
    fn count_forever(&self, index: usize) -> ! {
        let ordinary_id = index as u32 + 1;
        loop {
            if index == 2 {
                self.handoff.fetch_or(FIFO_RAN, Relaxed);
            } else {
                let previous = self.handoff.swap(ordinary_id, Relaxed);
                // Check the handoff at each FIFO-to-ordinary transition.
                // A later switch inside the window could mask a repeated turn.
                if previous > FIFO_RAN {
                    let count = if previous == FIFO_RAN | ordinary_id {
                        &self.repeated
                    } else {
                        &self.rotated
                    };
                    count.fetch_add(1, Relaxed);
                }
            }
            self.progress[index].fetch_add(1, Relaxed);
        }
    }

    fn sample(&self) -> [u32; 4] {
        self.progress
            .each_ref()
            .map(|counter| counter.load(Relaxed))
    }
}

fn check_ordinary_rotation(counters: &RotationCounters, with_local_worker: bool) {
    check(set(0, 50, 1) == 0, 57); // The two forked children start as SCHED_OTHER.
    let parent = call(172, [0; 6]) as usize;
    let mut pids = [0; 3];
    for index in 0..2 {
        pids[index] = fork();
        if pids[index] == 0 {
            counters.count_forever(index);
        }
        check(pids[index] > 0, 58);
        get(pids[index] as usize, 0, 67);
    }
    check(set(0, 20, 0) == 0, 59);
    pids[2] = fork(); // This child inherits FIFO and stays runnable.
    if pids[2] == 0 {
        if with_local_worker {
            let stack = call(222, [0, 4096, 3, 0x22, usize::MAX, 0]);
            check(stack > 0, 70);
            let counter = &counters.progress[3] as *const AtomicU32 as usize;
            let leader = call(178, [0; 6]) as usize;
            check(call(172, [0; 6]) as usize == leader, 74);
            check(call(173, [0; 6]) as usize == parent, 75);
            let worker =
                unsafe { start_fifo_worker(counter, stack as usize + 4096, leader, parent) };
            check(worker > 0 && set(worker as usize, 0, 0) == 0, 71);
            get(worker as usize, 0, 72);
        }
        counters.count_forever(2);
    }
    check(pids[2] > 0 && set(0, 50, 0) == 0, 60);
    get(pids[2] as usize, 20, 68);

    // The higher-priority observer can wake even when an ordinary child starves.
    // Step across the phases of the 20 ms period to avoid sampling only one phase.
    let pause = || {
        let interval = [0u64, 125_000_000];
        check(
            call(101, [interval.as_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
            61,
        );
    };
    pause();
    let mut previous = counters.sample();
    let repeated = counters.repeated.load(Relaxed);
    let rotated = counters.rotated.load(Relaxed);
    let mut advanced = [true; 4];
    for _ in 0..4 {
        pause();
        let current = counters.sample();
        for index in 0..advanced.len() {
            advanced[index] &= current[index] != previous[index];
        }
        previous = current;
    }
    let repeated = counters.repeated.load(Relaxed) - repeated;
    let rotated = counters.rotated.load(Relaxed) - rotated;

    for pid in pids {
        check(call(129, [pid as usize, 9, 0, 0, 0, 0]) == 0, 62);
    }
    for pid in pids {
        let mut status = -1i32;
        check(
            call(260, [pid as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == pid && status == 9,
            63,
        );
    }
    for (index, done) in advanced[..3].iter().enumerate() {
        check(*done, 64 + index);
    }
    let msg: &[u8] = if with_local_worker {
        check(advanced[3], 73);
        b"Both ordinary processes progressed with a FIFO-local ordinary thread\n"
    } else {
        // Allow occasional missed observations if a host timer expires before
        // a dispatched child executes. The next child should win across windows.
        check(rotated > repeated, 69);
        b"Both ordinary processes progressed alongside FIFO across windows\n"
    };
    call(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    get(0, 0, 1);
    check(call(GET, [0, 0, SIZE, 0, 0, 0]) == -22, 2);
    check(call(GET, [0, 1, SIZE, 0, 0, 0]) == -14, 3);
    check(call(GET, [0, 0x10, 47, 0, 0, 0]) == -22, 4);
    check(set(0, 100, 0) == -22, 5);
    check(set(0, 0, 1u64 << 63) == -22, 38);
    let mut old_attr = [0u8; 48];
    old_attr[..4].copy_from_slice(&48u32.to_le_bytes());
    old_attr[8] = 0x20;
    check(
        call(SET, [0, old_attr.as_ptr() as usize, 0, 0, 0, 0]) == -22,
        50,
    );
    let mut extra = [0xaau8; 64];
    let addr = extra.as_mut_ptr() as usize;
    check(call(GET, [0, addr, 48, 0, 0, 0]) == 0, 23);
    check(
        extra[..4] == 48u32.to_le_bytes() && extra[48..] == [0xaa; 16],
        24,
    );
    extra[..4].copy_from_slice(&64u32.to_le_bytes());
    check(call(SET, [0, addr, 0, 0, 0, 0]) == -7, 25);
    check(extra[..4] == (SIZE as u32).to_le_bytes(), 26);
    check(call(125, [1, 0, 0, 0, 0, 0]) == 99, 27);
    check(call(126, [1, 0, 0, 0, 0, 0]) == 1, 28);

    let address = call(222, [0, 4096, 3, 0x21, usize::MAX, 0]);
    check(address > 0, 6);
    let word = address as *mut u32;
    check(set(0, 10, 0) == 0, 7);
    let child = fork();
    if child == 0 {
        get(0, 10, 8);
        unsafe { ptr::write_volatile(word, 1) };
        exit(0);
    }
    check(child > 0 && unsafe { ptr::read_volatile(word) } == 0, 9);
    check(call(124, [0; 6]) == 0, 10);
    check(unsafe { ptr::read_volatile(word) } == 1, 11);
    wait(child, 12);

    let tid_word = unsafe { word.add(1) };
    let cloned = call(220, [17 | 0x0100_0000, 0, 0, tid_word as usize, 0, 0]);
    if cloned == 0 {
        let tid = call(178, [0; 6]);
        check(
            tid > 0 && unsafe { ptr::read_volatile(tid_word) } == tid as u32,
            29,
        );
        exit(0);
    }
    check(
        cloned > 0 && unsafe { ptr::read_volatile(tid_word) } == 0,
        30,
    );
    wait(cloned, 31);
    check(unsafe { ptr::read_volatile(tid_word) } == cloned as u32, 32);

    let higher = fork();
    if higher == 0 {
        get(0, 20, 13);
        unsafe { ptr::write_volatile(word, 2) };
        exit(0);
    }
    check(higher > 0 && unsafe { ptr::read_volatile(word) } == 1, 14);
    check(set(higher as usize, 20, 0) == 0, 15);
    check(unsafe { ptr::read_volatile(word) } == 2, 16);
    wait(higher, 17);

    let sleeping = fork();
    if sleeping == 0 {
        let request = [0u64, 2_000_000];
        unsafe { ptr::write_volatile(word, 3) };
        check(
            call(101, [request.as_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
            33,
        );
        unsafe { ptr::write_volatile(word, 4) };
        exit(0);
    }
    check(sleeping > 0 && set(sleeping as usize, 20, 0) == 0, 34);
    let start = monotonic_ns();
    while unsafe { ptr::read_volatile(word) } != 4 && monotonic_ns() - start < 200_000_000 {
        for _ in 0..1024 {
            core::hint::spin_loop();
        }
    }
    check(unsafe { ptr::read_volatile(word) } == 4, 35);
    wait(sleeping, 36);
    check(set(0, 10, 1) == 0, 18);
    let reset = fork();
    if reset == 0 {
        get(0, 0, 19);
        exit(0);
    }
    wait(reset, 20);
    check(set(0, 0, 0) == 0, 21);
    get(0, 0, 22);
    check(set(0, 30, 0) == 0, 39);
    let parent = call(178, [0; 6]) as usize;
    let leader = fork();
    if leader == 0 {
        let stack = call(222, [0, 4096, 3, 0x22, usize::MAX, 0]);
        check(stack > 0, 40);
        let tid = unsafe { start_fifo_worker(0, stack as usize + 4096, 0, 0) };
        check(tid > 0, 41);
        unsafe { ptr::write_volatile(word, tid as u32) };
        check(set(parent, 50, 0) == 0, 47);
        let request = [0u64, 1_000_000_000];
        call(101, [request.as_ptr() as usize, 0, 0, 0, 0, 0]);
        exit(42);
    }
    check(leader > 0 && set(leader as usize, 40, 0) == 0, 43);
    // The leader blocks, then its inherited FIFO worker spins in PLV3.
    // Keep a higher-priority parent runnable to send the fatal signal.
    // The parent is raised by the leader before the leader can block.
    check(unsafe { ptr::read_volatile(word) } > 4, 48);
    // Lower the leader's priority before signalling it. Its FIFO worker is
    // still queued ahead of it, but both must be reaped together.
    check(set(leader as usize, 0, 0) == 0, 49);
    check(call(129, [leader as usize, 9, 0, 0, 0, 0]) == 0, 44);
    let mut status = -1i32;
    check(
        call(
            260,
            [leader as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == leader,
        45,
    );
    check(status == 9, 46);
    check(set(0, 0, 0) == 0, 51);
    let busy = fork();
    if busy == 0 {
        check(set(0, 20, 0) == 0, 52);
        loop {
            core::hint::spin_loop();
        }
    }
    // The FIFO child never yields. The ordinary parent must still resume.
    check(busy > 0, 53);
    get(busy as usize, 20, 54);
    check(call(129, [busy as usize, 9, 0, 0, 0, 0]) == 0, 55);
    check(
        call(260, [busy as usize, (&raw mut status) as usize, 0, 0, 0, 0]) == busy && status == 9,
        56,
    );
    // The anonymous MAP_SHARED page starts zeroed. Use an untouched part of it
    // to exchange progress and handoff observations across address spaces.
    check_ordinary_rotation(unsafe { &*word.add(16).cast::<RotationCounters>() }, false);
    check_ordinary_rotation(unsafe { &*word.add(32).cast::<RotationCounters>() }, true);
    let msg = b"LA sched_attr, FIFO dispatch and reset-on-fork verified\n";
    call(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0, 0]);
    exit(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(100)
}
