// SPDX-License-Identifier: GPL-3.0-only
//! Synthetic disk-suite userspace checks; these are not contest test results.
#![no_std]
#![no_main]
#![allow(dead_code)]

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst};

const NOFILE: usize = 7;
const SIGPENDING: usize = 11;
const USR1: usize = 10;
const RT: usize = 64;
const STACK: usize = 3;
const CORE: usize = 4;
const CORE_PARENT: [usize; 2] = [4096, 8192];
const CORE_WORKER: [usize; 2] = [2048, CORE_PARENT[1]];
const INITIAL: [usize; 2] = [1024; 2];
const INITIAL_STACK: [usize; 2] = [512 * 1024; 2];
const EXEC_STACK: [usize; 2] = [24 * 1024, INITIAL_STACK[1]];
static PHASE: AtomicUsize = AtomicUsize::new(0);
static TID: AtomicI32 = AtomicI32::new(-1);

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".balign 4",
    ".globl rlimit_clone",
    "rlimit_clone:",
    "li a7, 220",
    "ecall",
    "beqz a0, rlimit_thread",
    "ret",
);
#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".globl rlimit_clone",
    "rlimit_clone:",
    // Move the wrapper's (tls, ctid) into the LA syscall's (ctid, tls).
    "move $t0, $a3",
    "move $a3, $a4",
    "move $a4, $t0",
    "li.d $a7, 220",
    "syscall 0",
    "beqz $a0, rlimit_thread",
    "jr $ra",
);
unsafe extern "C" {
    fn rlimit_clone(flags: usize, sp: usize, ptid: usize, tls: usize, ctid: usize) -> isize;
}

fn sys(id: usize, [a, b, c, d, e, f]: [usize; 6]) -> isize {
    let result;
    // SAFETY: this fixture invokes the target Linux syscall ABI with explicit
    // pointer arguments. Intentionally invalid pointers test kernel validation.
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
    sys(93, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn line(message: &[u8]) {
    sys(64, [1, message.as_ptr() as usize, message.len(), 0, 0, 0]);
}

fn check(ok: bool, step: usize) {
    if !ok {
        line(b"B_RLIMIT_FAIL step=");
        let mut number = step;
        let mut bytes = [0; 20];
        let mut start = bytes.len();
        loop {
            start -= 1;
            bytes[start] = b'0' + (number % 10) as u8;
            number /= 10;
            if number == 0 {
                break;
            }
        }
        line(&bytes[start..]);
        line(b"\n");
        // Failure in any worker must fail the entire probe, not strand its
        // parent in a synchronization loop until the runner's timeout.
        sys(94, [step, 0, 0, 0, 0, 0]);
        finish(step);
    }
}

fn get(resource: usize, step: usize) -> [usize; 2] {
    let mut value = [usize::MAX; 2];
    check(
        sys(163, [resource, value.as_mut_ptr() as usize, 0, 0, 0, 0]) == 0,
        step,
    );
    value
}

fn set(resource: usize, value: [usize; 2], step: usize) {
    check(
        sys(164, [resource, value.as_ptr() as usize, 0, 0, 0, 0]) == 0,
        step,
    );
}

fn query(pid: usize, step: usize) -> [usize; 2] {
    let mut value = [usize::MAX; 2];
    check(
        sys(261, [pid, NOFILE, 0, value.as_mut_ptr() as usize, 0, 0]) == 0,
        step,
    );
    value
}

fn abi_checks() {
    check(get(NOFILE, 1) == INITIAL, 2);
    check(query(0, 3) == INITIAL, 4);
    let pid = sys(172, [0; 6]);
    check(pid > 0 && query(pid as usize, 5) == INITIAL, 6);
    check(sys(163, [16, 0, 0, 0, 0, 0]) == -22, 120);
    check(sys(163, [NOFILE, 0, 0, 0, 0, 0]) == -14, 7);
    check(sys(164, [NOFILE, 0, 0, 0, 0, 0]) == -14, 8);
    check(sys(163, [NOFILE, 1, 0, 0, 0, 0]) == -14, 9);
    check(sys(164, [NOFILE, 1, 0, 0, 0, 0]) == -14, 10);
    check(sys(261, [0, NOFILE, 1, 0, 0, 0]) == -14, 11);
    check(sys(261, [0, NOFILE, 0, 1, 0, 0]) == -14, 12);
    check(sys(261, [0, NOFILE, 0, 0, 0, 0]) == 0, 13);
    check(sys(261, [0, 16, 0, 0, 0, 0]) == -22, 14);
    check(sys(261, [0, usize::MAX, 0, 0, 0, 0]) == -22, 15);
    check(sys(261, [0x7fff_ffff, NOFILE, 0, 0, 0, 0]) == -3, 16);
    check(sys(261, [usize::MAX, NOFILE, 0, 0, 0, 0]) == -3, 17);
    let invalid = [100usize, 99];
    check(
        sys(164, [NOFILE, invalid.as_ptr() as usize, 0, 0, 0, 0]) == -22,
        18,
    );
    let raised = [42usize, INITIAL[1] + 1];
    check(
        sys(164, [NOFILE, raised.as_ptr() as usize, 0, 0, 0, 0]) == -1,
        19,
    );
    check(get(NOFILE, 20) == INITIAL, 21);
    set(NOFILE, [42, 128], 22);
    check(get(NOFILE, 23) == [42, 128], 24);
    let change = [41usize, 128];
    let mut old = [0usize; 2];
    check(
        sys(
            261,
            [
                0,
                NOFILE,
                change.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                0,
                0,
            ],
        ) == 0,
        25,
    );
    check(old == [42, 128] && get(NOFILE, 26) == change, 27);
    let mut alias = [40usize, 128];
    let alias_ptr = alias.as_mut_ptr() as usize;
    check(sys(261, [0, NOFILE, alias_ptr, alias_ptr, 0, 0]) == 0, 28);
    check(alias == change && get(NOFILE, 29) == [40, 128], 30);
    let change = [39usize, 128];
    check(
        sys(261, [0, NOFILE, change.as_ptr() as usize, 1, 0, 0]) == -14,
        31,
    );
    check(get(NOFILE, 32) == change, 33);
    set(NOFILE, [0, 128], 34);
    check(get(NOFILE, 35) == [0, 128], 36);
    set(NOFILE, [42, 128], 37);
    line(b"B_RLIMIT_ABI_PASS\n");
}

#[cfg(target_arch = "loongarch64")]
#[inline(never)]
fn deep_stack_frame() {
    const PAGES: usize = 80;
    let mut frame = core::mem::MaybeUninit::<[u8; PAGES * 4096]>::uninit();
    let data = frame.as_mut_ptr().cast::<u8>();
    // Touch 320 KiB of the main stack and keep it live across fork.
    for page in 0..PAGES {
        unsafe { data.add(page * 4096).write_volatile(page as u8) };
    }
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 154);
    if child == 0 {
        for page in 0..PAGES {
            let byte = unsafe { data.add(page * 4096) };
            check(unsafe { byte.read_volatile() } == page as u8, 155);
            unsafe { byte.write_volatile(!(page as u8)) };
        }
        finish(0);
    }
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child
            && status == 0,
        156,
    );
    for page in 0..PAGES {
        check(
            unsafe { data.add(page * 4096).read_volatile() } == page as u8,
            116,
        );
    }
}

fn stack_bounds(bytes: usize) {
    let sp: usize;
    // Our tiny argv, empty envp and probe prologue fit in the topmost page.
    #[cfg(target_arch = "riscv64")]
    unsafe {
        asm!("mv {}, sp", out(reg) sp, options(nomem, nostack))
    };
    #[cfg(target_arch = "loongarch64")]
    unsafe {
        asm!("move {}, $sp", out(reg) sp, options(nomem, nostack))
    };
    let top = sp.next_multiple_of(4096);
    let bottom = top - bytes;
    #[cfg(target_arch = "loongarch64")]
    {
        const PAGE: usize = 4096;
        // The bottom stack page has a reservation and has never been touched.
        check(sys(227, [bottom, PAGE, 6, 0, 0, 0]) == 0, 159);
        check(sys(228, [bottom, PAGE, 0, 0, 0, 0]) == 0, 160);
        check(sys(227, [bottom, PAGE, 6, 0, 0, 0]) == -16, 161);
        check(sys(227, [bottom, PAGE, 4, 0, 0, 0]) == 0, 162);
        check(sys(229, [bottom, PAGE, 0, 0, 0, 0]) == 0, 163);
        check(sys(227, [bottom, PAGE, 6, 0, 0, 0]) == 0, 164);
        check(sys(228, [bottom - PAGE, PAGE, 0, 0, 0, 0]) == -12, 165);
    }
    check(sys(163, [STACK, bottom, 0, 0, 0, 0]) == 0, 117);
    check(sys(163, [STACK, bottom - 16, 0, 0, 0, 0]) == -14, 118);
    check(sys(163, [STACK, top, 0, 0, 0, 0]) == -14, 119);
    #[cfg(target_arch = "loongarch64")]
    {
        // Confirm the guard also faults on a store executed directly in user mode.
        let child = sys(220, [17, 0, 0, 0, 0, 0]);
        check(child >= 0, 157);
        if child == 0 {
            unsafe { asm!("st.b $zero, {}, 0", in(reg) (bottom - 1), options(nostack)) };
            finish(1);
        }
        let mut status = 0i32;
        check(
            sys(
                260,
                [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
            ) == child
                && status & 0x7f == 11,
            158,
        );
    }
}

fn stack_checks() {
    check(get(STACK, 40) == INITIAL_STACK, 41);
    stack_bounds(INITIAL_STACK[0]);
    let unlimited = [usize::MAX; 2];
    set(STACK, unlimited, 201);
    check(get(STACK, 202) == unlimited, 203);
    set(STACK, INITIAL_STACK, 204);
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 205);
    if child == 0 {
        check(sys(146, [65534, 0, 0, 0, 0, 0]) == 0, 206);
        check(
            sys(164, [STACK, unlimited.as_ptr() as usize, 0, 0, 0, 0]) == -1,
            207,
        );
        check(get(STACK, 208) == INITIAL_STACK, 209);
        sys(93, [0; 6]);
        loop {
            core::hint::spin_loop();
        }
    }
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, (&raw mut status) as usize, 0, 0, 0, 0],
        ) == child
            && status == 0,
        210,
    );
    #[cfg(target_arch = "loongarch64")]
    deep_stack_frame();
    let changed = [24576usize, INITIAL_STACK[1]];
    set(STACK, changed, 42);
    let mut old = [0usize; 2];
    check(
        sys(
            261,
            [
                0,
                STACK,
                INITIAL_STACK.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                0,
                0,
            ],
        ) == 0,
        43,
    );
    check(old == changed && get(STACK, 44) == INITIAL_STACK, 45);
    check(get(NOFILE, 46) == [42, 128], 47);
    line(b"B_RLIMIT_STACK_PASS\n");
}

fn core_checks() {
    let initial = [0, usize::MAX];
    check(get(CORE, 130) == initial, 131);

    // Keep high bits significant on both LP64 targets.
    let large = [1usize << 33, usize::MAX];
    let mut old = [1usize; 2];
    check(
        sys(
            261,
            [
                0,
                CORE,
                large.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                0,
                0,
            ],
        ) == 0,
        132,
    );
    check(old == initial && get(CORE, 133) == large, 134);
    set(CORE, CORE_PARENT, 135);
    let invalid = [CORE_PARENT[1] + 1, CORE_PARENT[1]];
    check(
        sys(164, [CORE, invalid.as_ptr() as usize, 0, 0, 0, 0]) == -22,
        136,
    );
    check(
        sys(164, [CORE, initial.as_ptr() as usize, 0, 0, 0, 0]) == -1,
        137,
    );
    check(get(CORE, 138) == CORE_PARENT, 139);
}

fn pipe(step: usize) -> [usize; 2] {
    let mut fds = [0i32; 2];
    check(
        sys(59, [fds.as_mut_ptr() as usize, 0, 0, 0, 0, 0]) == 0,
        step,
    );
    fds.map(|fd| fd as usize)
}

fn send(fd: usize, step: usize) {
    check(sys(64, [fd, b"x".as_ptr() as usize, 1, 0, 0, 0]) == 1, step);
}

fn receive(fd: usize, step: usize) {
    let mut byte = 0u8;
    check(
        sys(63, [fd, &mut byte as *mut u8 as usize, 1, 0, 0, 0]) == 1 && byte == b'x',
        step,
    );
}

fn poll_signal(signal: usize) -> isize {
    let mask = 1u64 << (signal - 1);
    let timeout = [0i64; 2];
    sys(
        137,
        [
            (&raw const mask) as usize,
            0,
            timeout.as_ptr() as usize,
            8,
            0,
            0,
        ],
    )
}

fn fork_checks() {
    let mask = (1u64 << (USR1 - 1)) | (1u64 << (RT - 1));
    check(
        sys(135, [0, (&raw const mask) as usize, 0, 8, 0, 0]) == 0,
        160,
    );
    set(SIGPENDING, [2, 2], 161);
    let ready = pipe(50);
    let resume = pipe(51);
    let child = sys(220, [17, 0, 0, 0, 0, 0]);
    check(child >= 0, 52);
    if child == 0 {
        check(get(NOFILE, 53) == [42, 128], 54);
        set(NOFILE, [11, 64], 55);
        check(get(SIGPENDING, 162) == [2, 2], 163);
        set(SIGPENDING, [1, 2], 164);
        check(get(CORE, 140) == CORE_PARENT, 141);
        set(CORE, [0, 4096], 142);
        check(get(CORE, 143) == [0, 4096], 144);
        send(ready[1], 56);
        receive(resume[0], 57);
        check(get(NOFILE, 58) == [12, 64], 59);
        let raised = [12usize, 65];
        check(
            sys(164, [NOFILE, raised.as_ptr() as usize, 0, 0, 0, 0]) == -1,
            60,
        );
        finish(0);
    }
    receive(ready[0], 61);
    // The sender and child share a real UID but independently own their limits.
    let me = sys(172, [0; 6]) as usize;
    let target = child as usize;
    check(get(SIGPENDING, 165) == [2, 2], 166);
    set(SIGPENDING, [0, 2], 167);
    check(sys(131, [target, target, RT, 0, 0, 0]) == 0, 168);
    check(sys(131, [target, target, RT, 0, 0, 0]) == -11, 169);
    set(SIGPENDING, [1, 2], 170);
    check(sys(131, [me, me, RT, 0, 0, 0]) == -11, 171);
    check(get(NOFILE, 62) == [42, 128], 63);
    check(get(CORE, 145) == CORE_PARENT, 146);
    check(query(child as usize, 64) == [11, 64], 65);
    let change = [12usize, 64];
    let mut old = [0usize; 2];
    check(
        sys(
            261,
            [
                child as usize,
                NOFILE,
                change.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                0,
                0,
            ],
        ) == 0,
        66,
    );
    check(old == [11, 64], 67);
    set(NOFILE, [43, 128], 68);
    send(resume[1], 69);
    let mut status = -1i32;
    check(
        sys(
            260,
            [child as usize, &mut status as *mut i32 as usize, 0, 0, 0, 0],
        ) == child
            && status == 0,
        70,
    );
    // Child exit frees its charge, and consuming a signal frees the next one.
    check(sys(131, [me, me, RT, 0, 0, 0]) == 0, 172);
    check(sys(130, [me, RT, 0, 0, 0, 0]) == -11, 173);
    check(poll_signal(RT) == RT as isize, 174);
    check(sys(130, [me, RT, 0, 0, 0, 0]) == 0, 175);
    check(poll_signal(RT) == RT as isize, 176);
    // A queued standard signal also uses one record, even if sent twice.
    for _ in 0..2 {
        check(sys(131, [me, me, USR1, 0, 0, 0]) == 0, 192);
    }
    check(sys(130, [me, RT, 0, 0, 0, 0]) == -11, 193);
    check(
        poll_signal(USR1) == USR1 as isize && poll_signal(USR1) == -11,
        194,
    );
    check(get(NOFILE, 71) == [43, 128], 72);
    check(sys(261, [child as usize, NOFILE, 0, 0, 0, 0]) == -3, 73);
    for fd in [ready[0], ready[1], resume[0], resume[1]] {
        check(sys(57, [fd, 0, 0, 0, 0, 0]) == 0, 74);
    }
    line(b"B_RLIMIT_FORK_PASS\n");
}

#[unsafe(no_mangle)]
extern "C" fn rlimit_thread() -> ! {
    check(get(NOFILE, 80) == [43, 128], 81);
    set(NOFILE, [40, 120], 82);
    check(get(CORE, 147) == CORE_PARENT, 148);
    set(CORE, CORE_WORKER, 149);
    check(get(SIGPENDING, 177) == [1, 2], 178);
    set(SIGPENDING, [0, 2], 179);
    PHASE.store(1, SeqCst);
    while PHASE.load(SeqCst) == 1 {
        sys(124, [0; 6]);
    }
    check(get(NOFILE, 83) == [42, 120], 84);
    check(get(SIGPENDING, 180) == [2, 2], 181);
    PHASE.store(3, SeqCst);
    finish(0)
}

fn thread_checks() {
    let stack = sys(222, [0, 4 * 4096, 3, 0x22, usize::MAX, 0]);
    check(stack > 0, 85);
    let tidptr = TID.as_ptr() as usize;
    // SAFETY: the mmap above supplies a writable, 16-byte-aligned child stack;
    // the assembly jumps directly to a fresh Rust entry in the child. The
    // clear-child-tid address stays alive until the worker has exited.
    let tid = unsafe { rlimit_clone(0x31_0f00, stack as usize + 4 * 4096, tidptr, 0, tidptr) };
    check(tid > 0, 86);
    while PHASE.load(SeqCst) == 0 {
        sys(124, [0; 6]);
    }
    check(
        get(NOFILE, 87) == [40, 120] && query(tid as usize, 88) == [40, 120],
        89,
    );
    check(get(CORE, 150) == CORE_WORKER, 151);
    let change = [41usize, 120];
    let mut old = [0usize; 2];
    check(
        sys(
            261,
            [
                tid as usize,
                NOFILE,
                change.as_ptr() as usize,
                old.as_mut_ptr() as usize,
                0,
                0,
            ],
        ) == 0,
        90,
    );
    check(old == [40, 120] && get(NOFILE, 91) == change, 92);
    set(NOFILE, [42, 120], 93);
    let me = sys(172, [0; 6]) as usize;
    check(get(SIGPENDING, 182) == [0, 2], 183);
    check(sys(131, [me, tid as usize, 0, 0, 0, 0]) == 0, 184);
    check(sys(131, [me, tid as usize, RT, 0, 0, 0]) == -11, 185);
    // Standard signals coalesce. kill may always leave one RT notification.
    for _ in 0..2 {
        check(sys(131, [me, me, USR1, 0, 0, 0]) == 0, 186);
        check(sys(129, [me, RT, 0, 0, 0, 0]) == 0, 187);
    }
    for sig in [USR1, RT] {
        check(
            poll_signal(sig) == sig as isize && poll_signal(sig) == -11,
            188,
        );
    }
    set(SIGPENDING, [2, 2], 189);
    PHASE.store(2, SeqCst);
    while TID.load(SeqCst) != 0 {
        sys(124, [0; 6]);
    }
    check(PHASE.load(SeqCst) == 3 && get(NOFILE, 94) == [42, 120], 95);
    let raised = [42usize, 121];
    check(
        sys(164, [NOFILE, raised.as_ptr() as usize, 0, 0, 0, 0]) == -1,
        96,
    );
    check(sys(215, [stack as usize, 4 * 4096, 0, 0, 0, 0]) == 0, 97);
    line(b"B_RLIMIT_THREAD_PASS\n");
}

#[cfg(not(exec_child))]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    abi_checks();
    stack_checks();
    core_checks();
    fork_checks();
    thread_checks();
    let path = c"/rlimit-exec-child";
    let argv = [path.as_ptr() as usize, 0];
    let envp = [0usize];
    check(
        sys(
            221,
            [
                c"/missing-rlimit-child".as_ptr() as usize,
                argv.as_ptr() as usize,
                envp.as_ptr() as usize,
                0,
                0,
                0,
            ],
        ) == -2,
        100,
    );
    check(get(NOFILE, 101) == [42, 120], 102);
    set(STACK, EXEC_STACK, 104);
    sys(
        221,
        [
            path.as_ptr() as usize,
            argv.as_ptr() as usize,
            envp.as_ptr() as usize,
            0,
            0,
            0,
        ],
    );
    check(false, 103);
    finish(103)
}

#[cfg(exec_child)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    check(get(NOFILE, 110) == [42, 120], 111);
    check(query(0, 112) == [42, 120], 113);
    check(get(STACK, 114) == EXEC_STACK, 115);
    stack_bounds(EXEC_STACK[0]);
    check(get(CORE, 152) == CORE_WORKER, 153);
    check(get(SIGPENDING, 190) == [2, 2], 191);
    line(b"B_RLIMIT_SIGPENDING_PASS\n");
    line(b"B_RLIMIT_CORE_PASS\n");
    line(b"B_RLIMIT_EXEC_PASS\n");
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    check(false, 125);
    finish(125)
}
