// SPDX-License-Identifier: GPL-3.0-only
//! RV64 userspace regression for non-PI robust futexes.
#![no_std]
#![no_main]
#![cfg_attr(exec_child, allow(dead_code))]

use core::arch::{asm, global_asm};
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::SeqCst};

const WAITERS: u32 = 1 << 31;
const OWNER_DIED: u32 = 1 << 30;
#[repr(C)]
struct Node {
    word: AtomicU32,
    next: AtomicUsize,
}

impl Node {
    const fn empty() -> Self {
        Self {
            word: AtomicU32::new(0),
            next: AtomicUsize::new(0),
        }
    }

    fn link(&self) -> usize {
        self.next.as_ptr() as usize
    }
}

// Offsets are measured from the link, not the start of the containing node.
#[repr(C)]
struct Head {
    next: AtomicUsize,
    offset: isize,
    pending: AtomicUsize,
}

impl Head {
    const fn empty() -> Self {
        Self {
            next: AtomicUsize::new(0),
            offset: -(offset_of!(Node, next) as isize),
            pending: AtomicUsize::new(0),
        }
    }
    fn address(&self) -> usize {
        self as *const Self as usize
    }
}

static LEADER: Head = Head::empty();
static WORKER: Head = Head::empty();
static LOCK: Node = Node::empty();
static FOREIGN: Node = Node::empty();
static PENDING: Node = Node::empty();
static READY: AtomicBool = AtomicBool::new(false);
static GATE: AtomicU32 = AtomicU32::new(0);

fn sys(n: usize, args: [usize; 5]) -> isize {
    let [a, b, c, d, e] = args;
    let ret: isize;
    // SAFETY: raw RV64 Linux syscall ABI. The guest validates user arguments.
    unsafe {
        asm!("ecall", in("a7") n, inlateout("a0") a => ret,
             in("a1") b, in("a2") c, in("a3") d, in("a4") e, in("a5") 0usize, options(nostack));
    }
    ret
}

fn exit(id: usize, status: usize) -> ! {
    sys(id, [status, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn check(valid: bool, step: usize) {
    if !valid {
        exit(94, step);
    }
}

fn registered(tid: usize) -> usize {
    let mut head = usize::MAX;
    let mut len = 0usize;
    check(
        sys(
            100,
            [tid, &raw mut head as usize, &raw mut len as usize, 0, 0],
        ) == 0,
        1,
    );
    check(len == size_of::<Head>(), 2);
    head
}

fn register(head: &Head) {
    check(
        sys(99, [head.address(), size_of::<Head>(), 0, 0, 0]) == 0,
        3,
    );
}

global_asm!(
    ".balign 4",
    ".globl start_worker",
    "start_worker:",
    "li a7, 220",
    "ecall",
    "beqz a0, worker",
    "ret"
);
unsafe extern "C" {
    fn start_worker(flags: usize, stack: usize) -> isize;
}

#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    check(registered(0) == 0, 4);
    let tid = sys(178, [0; 5]) as u32;
    LOCK.word.store(tid | WAITERS, SeqCst);
    FOREIGN.word.store(sys(172, [0; 5]) as u32, SeqCst);
    PENDING.word.store(tid, SeqCst);
    WORKER.next.store(LOCK.link(), SeqCst);
    LOCK.next.store(FOREIGN.link(), SeqCst);
    FOREIGN.next.store(WORKER.address(), SeqCst);
    WORKER.pending.store(PENDING.link(), SeqCst);
    register(&WORKER);
    READY.store(true, SeqCst);

    // Transfer one sleeping waiter to LOCK's wait queue. This acknowledges that
    // the leader has actually blocked before the lock owner exits.
    loop {
        let moved = sys(
            98,
            [GATE.as_ptr() as usize, 3, 0, 1, LOCK.word.as_ptr() as usize],
        );
        if moved == 1 {
            break;
        }
        check(moved == 0, 5);
        sys(124, [0; 5]);
    }
    exit(93, 0);
}

#[cfg(not(exec_child))]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(registered(0) == 0, 6);
    LEADER.next.store(LEADER.address(), SeqCst);
    register(&LEADER);
    check(
        sys(99, [0, 1, 0, 0, 0]) == -22 && registered(0) == LEADER.address(),
        7,
    );
    let mut size = 0usize;
    check(sys(100, [0, 0, &raw mut size as usize, 0, 0]) == -14, 8);
    check(sys(100, [0x7fff_ffff, 0, 0, 0, 0]) == -3, 9);
    let child = sys(220, [17, 0, 0, 0, 0]);
    check(child >= 0, 10);
    if child == 0 {
        check(registered(0) == 0, 11);
        exit(93, 0);
    }
    let mut status = -1i32;
    check(
        sys(260, [child as usize, &raw mut status as usize, 0, 0, 0]) == child && status == 0,
        12,
    );

    let page = sys(222, [0, 16384, 3, 0x22, usize::MAX]);
    check(page > 0, 13);
    // SAFETY: the child starts at its own aligned writable stack via assembly.
    let worker = unsafe { start_worker(0x1_0f00, page as usize + 16384) };
    check(worker > 0, 14);
    while !READY.load(SeqCst) {
        sys(124, [0; 5]);
    }
    check(
        registered(worker as usize) == WORKER.address() && registered(0) == LEADER.address(),
        15,
    );
    let timeout = [1usize, 0];
    check(
        sys(
            98,
            [GATE.as_ptr() as usize, 0, 0, timeout.as_ptr() as usize, 0],
        ) == 0,
        16,
    );
    check(LOCK.word.load(SeqCst) == WAITERS | OWNER_DIED, 17);
    check(PENDING.word.load(SeqCst) == OWNER_DIED, 18);
    check(FOREIGN.word.load(SeqCst) == sys(172, [0; 5]) as u32, 19);

    let path = c"/check-exec".as_ptr() as usize;
    let argv = [path, 0];
    let envp = [0usize];
    sys(
        221,
        [path, argv.as_ptr() as usize, envp.as_ptr() as usize, 0, 0],
    );
    exit(94, 20)
}

#[cfg(exec_child)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(registered(0) == 0, 21);
    let msg = b"robust-list ABI, owner death, wake and exec verified\n";
    check(
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0]) == msg.len() as isize,
        22,
    );
    exit(93, 0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(94, 23)
}
