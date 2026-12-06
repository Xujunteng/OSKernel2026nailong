// SPDX-License-Identifier: GPL-3.0-only
//! RV64 real interval timer shared by a process, with SIGALRM and exec.
#![no_std]
#![no_main]
use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering::SeqCst};

type Itimer = [i64; 4];
fn sys(id: usize, [a, b, c, d, e]: [usize; 5]) -> isize {
    let result;
    // SAFETY: bare RV64 syscall with valid guest objects, except for error tests.
    unsafe {
        asm!("ecall",in("a7")id,inlateout("a0")a=>result,in("a1")b,in("a2")c,in("a3")d,in("a4")e,in("a5")0,options(nostack))
    }
    result
}
fn exit(id: usize, code: usize) -> ! {
    sys(id, [code, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop()
    }
}
fn check(ok: bool, step: usize) {
    if !ok {
        exit(94, step)
    }
}
fn set(value: &Itimer, old: &mut Itimer) -> isize {
    sys(
        103,
        [0, value.as_ptr() as usize, old.as_mut_ptr() as usize, 0, 0],
    )
}
fn read() -> Itimer {
    let mut buf = [-1; 4];
    check(sys(102, [0, buf.as_mut_ptr() as usize, 0, 0, 0]) == 0, 1);
    buf
}
fn mask(how: usize) {
    let bit = 1u64 << 13;
    check(sys(135, [how, (&raw const bit) as usize, 0, 8, 0]) == 0, 2)
}
fn wait_signal() -> isize {
    let bit = 1u64 << 13;
    let timeout = [1u64, 0];
    let mut info = [0i32; 32];
    let rc = sys(
        137,
        [
            (&raw const bit) as usize,
            info.as_mut_ptr() as usize,
            timeout.as_ptr() as usize,
            8,
            0,
        ],
    );
    check(rc != 14 || (info[0] == 14 && info[2] == 128), 3);
    rc
}

static CAUGHT: AtomicU32 = AtomicU32::new(0);
static CLEAR_TID: AtomicI32 = AtomicI32::new(1);
extern "C" fn handler(_: usize) {
    CAUGHT.fetch_add(1, SeqCst);
}

// SIGALRM is blocked in the caller and enabled only during sigsuspend.
// Distinct bits distinguish the original, temporary and action masks.
const ALARM: usize = 1 << 13;
const ORIGINAL: usize = ALARM | (1 << 9);
const TEMP: usize = 1 << 14;
const ACTION_MASK: usize = 1 << 11;
static HANDLER_MASK: AtomicUsize = AtomicUsize::new(0);
static ALARM_CODE: AtomicI32 = AtomicI32::new(0);
static SUSPEND_CALLS: AtomicU32 = AtomicU32::new(0);

fn current_mask() -> usize {
    let mut bits = 0;
    check(sys(135, [0, 0, (&raw mut bits) as usize, 8, 0]) == 0, 28);
    bits
}

extern "C" fn suspend_handler(signal: usize, info: &[i32; 32], _: usize) {
    check(signal == 14 && info[0] == 14, 29);
    HANDLER_MASK.store(current_mask(), SeqCst);
    ALARM_CODE.store(info[2], SeqCst);
    SUSPEND_CALLS.fetch_add(1, SeqCst);
}

fn suspend_checks() {
    let initial = current_mask();
    let orig = ORIGINAL;
    let temp = TEMP | (1 << 8) | (1 << 18); // SIGKILL and SIGSTOP cannot be blocked.
    let ptr = (&raw const temp) as usize;
    let action = [
        suspend_handler as *const () as usize,
        4 | 0x10000000,
        ACTION_MASK,
    ];
    let mut prior = [0usize; 3];
    check(
        sys(
            134,
            [
                14,
                action.as_ptr() as usize,
                prior.as_mut_ptr() as usize,
                8,
                0,
            ],
        ) == 0,
        30,
    );
    check(sys(135, [2, (&raw const orig) as usize, 0, 8, 0]) == 0, 31);
    check(sys(133, [ptr, 7, 0, 0, 0]) == -22, 32);
    check(
        sys(133, [0, 8, 0, 0, 0]) == -14 && current_mask() == ORIGINAL,
        33,
    );

    check(set(&[0, 0, 0, 80_000], &mut [0; 4]) == 0, 34);
    check(read()[3] > 0, 35); // The real timer is still armed before sleeping.
    let me = sys(172, [0; 5]) as usize;
    for (calls, code) in [(1, 128), (2, -6)] {
        if calls == 2 {
            check(sys(131, [me, me, 14, 0, 0]) == 0, 36);
            let mut bits = 0usize;
            check(
                sys(136, [(&raw mut bits) as usize, 8, 0, 0, 0]) == 0 && bits & ALARM != 0,
                37,
            );
        }
        check(sys(133, [ptr, 8, 0, 0, 0]) == -4, 38); // Even with SA_RESTART.
        check(
            SUSPEND_CALLS.load(SeqCst) == calls && ALARM_CODE.load(SeqCst) == code,
            39,
        );
        check(HANDLER_MASK.load(SeqCst) == TEMP | ACTION_MASK | ALARM, 40);
        check(current_mask() == ORIGINAL, 41);
    }
    check(sys(134, [14, prior.as_ptr() as usize, 0, 8, 0]) == 0, 42);
    check(
        sys(135, [2, (&raw const initial) as usize, 0, 8, 0]) == 0,
        43,
    );
    let msg = b"RV rt_sigsuspend timer and pending sends: EINTR, handler and restored masks, EINVAL and EFAULT verified\n";
    sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0]);
}

global_asm!(
    ".globl _start",
    "_start:",
    "ld a0,0(sp)",
    "tail run",
    ".globl start_worker",
    "start_worker:",
    "li a7,220",
    "ecall",
    "beqz a0,worker",
    "ret"
);
unsafe extern "C" {
    fn start_worker(flags: usize, sp: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}
#[unsafe(no_mangle)]
extern "C" fn worker() -> ! {
    let old = read();
    check(old[2] > 0, 4); // shared with leader
    check(set(&[0; 4], &mut [0; 4]) == 0, 5);
    exit(93, 0)
}

#[unsafe(no_mangle)]
extern "C" fn run(argc: usize) -> ! {
    if argc == 2 {
        let mut old = [0; 4];
        check(set(&[0; 4], &mut old) == 0 && old[2] > 0, 6);
        let msg = b"RV ITIMER_REAL delivery, interval and process lifetime verified\n";
        sys(64, [1, msg.as_ptr() as usize, msg.len(), 0, 0]);
        exit(93, 0)
    }
    check(read() == [0; 4], 7);
    check(
        sys(102, [3, 0, 0, 0, 0]) == -22 && sys(102, [0, 0, 0, 0, 0]) == -14,
        8,
    );
    check(set(&[0, 0, 0, 1_000_000], &mut [0; 4]) == -22, 9);
    check(set(&[0, 0, 3, 0], &mut [0; 4]) == 0, 10);
    let action = [handler as *const () as usize, 0, 0];
    check(sys(134, [14, action.as_ptr() as usize, 0, 8, 0]) == 0, 11);
    let child = sys(220, [17, 0, 0, 0, 0]);
    check(child >= 0, 12);
    if child == 0 {
        check(read() == [0; 4], 13); // timers are not inherited by fork
        let ts = [0u64, 200_000_000];
        sys(101, [ts.as_ptr() as usize, 0, 0, 0, 0]);
        exit(93, 0)
    }
    let mut old = [0; 4];
    check(set(&[0, 0, 0, 20_000], &mut old) == 0 && old[2] > 0, 14);
    let mut status = -1i32;
    let ptr = (&raw mut status) as usize;
    check(
        sys(260, [child as usize, ptr, 0, 0, 0]) == -4 && CAUGHT.load(SeqCst) == 1,
        15,
    );
    check(
        sys(260, [child as usize, ptr, 0, 0, 0]) == child && status == 0,
        16,
    );
    check(read() == [0; 4], 17);

    mask(0);
    check(set(&[0, 10_000, 0, 10_000], &mut old) == 0, 18);
    let delay = [0u64, 60_000_000];
    sys(101, [delay.as_ptr() as usize, 0, 0, 0, 0]);
    let mut bits = 0u64;
    check(
        sys(136, [(&raw mut bits) as usize, 8, 0, 0, 0]) == 0 && bits & (1 << 13) != 0,
        19,
    );
    check(wait_signal() == 14 && wait_signal() == 14, 20);
    check(set(&[0; 4], &mut old) == 0 && old[..2] == [0, 10_000], 21);
    mask(1);
    suspend_checks();
    check(set(&[0, 0, 3, 0], &mut old) == 0, 22);
    let stack = sys(222, [0, 16384, 3, 0x22, usize::MAX]);
    check(stack > 0, 23);
    // SAFETY: separate mapped stack and CLONE_CHILD_CLEARTID destination.
    let tid = unsafe {
        start_worker(
            0x21_0f00,
            stack as usize + 16384,
            0,
            0,
            CLEAR_TID.as_ptr() as usize,
        )
    };
    check(tid > 0, 24);
    while CLEAR_TID.load(SeqCst) != 0 {
        sys(124, [0; 5]);
    }
    check(read() == [0; 4], 25);
    check(set(&[0, 0, 3, 0], &mut old) == 0, 26);
    let path = c"/b_rv_itimer_probe".as_ptr() as usize;
    let argv = [path, c"verify".as_ptr() as usize, 0];
    let env = [0usize];
    sys(
        221,
        [path, argv.as_ptr() as usize, env.as_ptr() as usize, 0, 0],
    );
    exit(94, 27)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    exit(94, 99)
}
