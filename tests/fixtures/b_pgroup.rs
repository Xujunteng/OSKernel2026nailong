// SPDX-License-Identifier: GPL-3.0-only
//! Check Linux process group identity, transitions and group selection from RV64 and LoongArch64 userspace.
#![no_std]
#![no_main]

mod b_altstack;
mod b_core_dump;
#[cfg(target_arch = "loongarch64")]
mod b_la_job_control;
#[cfg(target_arch = "loongarch64")]
mod b_la_sigpending;
#[cfg(target_arch = "riscv64")]
mod b_rv_sigqueueinfo;
mod b_wait4_usage;
mod b_waitid;

use core::arch::{asm, global_asm};

#[cfg(target_arch = "riscv64")]
global_asm!(
    ".section .text.entry",
    ".global _start",
    "_start:",
    "mv a0, sp",
    "tail probe_main",
    ".global spawn_thread",
    "spawn_thread:",
    "mv t0, a0",
    "li a0, 0x10f00",
    "li a7, 220",
    "ecall",
    "bnez a0, 1f",
    "mv a0, a2",
    "jr t0",
    "1: ret",
);
#[cfg(target_arch = "loongarch64")]
global_asm!(
    ".section .text.entry",
    ".global _start",
    "_start:",
    "move $a0, $sp",
    "b probe_main",
    ".global spawn_thread",
    "spawn_thread:",
    "move $t0, $a0",
    "li.w $a0, 0x10f00",
    "li.w $a7, 220",
    "syscall 0",
    "bnez $a0, 1f",
    "move $a0, $a2",
    "jr $t0",
    "1: jr $ra",
);
unsafe extern "C" {
    fn spawn_thread(entry: extern "C" fn(isize) -> !, stack: usize, arg: usize) -> isize;
}

fn sys(id: usize, a: isize, b: isize, c: isize) -> isize {
    sys4(id, a, b, c, 0)
}

fn sys4(id: usize, a: isize, b: isize, c: isize, d: isize) -> isize {
    let rc;
    // SAFETY: Linux syscall ABI. Each pointer refers to the indicated user buffer.
    unsafe {
        #[cfg(target_arch = "riscv64")]
        asm!("ecall", in("a7") id, inlateout("a0") a => rc, in("a1") b, in("a2") c,
            in("a3") d, in("a4") 0, in("a5") 0, options(nostack));
        #[cfg(target_arch = "loongarch64")]
        asm!("syscall 0", in("$a7") id, inlateout("$a0") a => rc, in("$a1") b, in("$a2") c,
            in("$a3") d, in("$a4") 0, in("$a5") 0, options(nostack));
    }
    rc
}

struct Stdout;
impl core::fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if sys(64, 1, s.as_ptr() as isize, s.len() as isize) == s.len() as isize {
            Ok(())
        } else {
            Err(core::fmt::Error)
        }
    }
}

fn finish(code: isize) -> ! {
    sys(93, code, 0, 0);
    loop {
        core::hint::spin_loop()
    }
}

fn check(ok: bool, step: isize) {
    if !ok {
        finish(step)
    }
}

fn fork() -> isize {
    let child = sys(220, 17, 0, 0);
    check(child >= 0, 1);
    child
}

fn pid() -> isize {
    sys(172, 0, 0, 0)
}
fn group(target: isize) -> isize {
    sys(155, target, 0, 0)
}
fn set_group(target: isize, pgid: isize) -> isize {
    sys(154, target, pgid, 0)
}

fn wait(selector: isize, flags: isize) -> (isize, i32) {
    let mut status = -1i32;
    let id = sys(260, selector, (&raw mut status) as isize, flags);
    (id, status)
}

fn pipe() -> [i32; 2] {
    let mut fds = [-1i32; 2];
    check(sys(59, fds.as_mut_ptr() as isize, 0, 0) == 0, 2);
    fds
}

fn send(fd: i32) {
    check(sys(64, fd as isize, b"x".as_ptr() as isize, 1) == 1, 3)
}
fn receive(fd: i32) {
    let mut byte = 0u8;
    check(
        sys(63, fd as isize, (&raw mut byte) as isize, 1) == 1 && byte == b'x',
        4,
    );
}

fn close(fd: i32) {
    check(sys(57, fd as isize, 0, 0) == 0, 5);
}

#[repr(align(16))]
struct Stack([u8; 8192]);
static mut STACK: Stack = Stack([0; 8192]);

extern "C" fn worker(ready: isize) -> ! {
    let tid = sys(178, 0, 0, 0);
    let process = pid();
    let ok = tid != process
        && group(tid) == group(0)
        && set_group(tid, 0) == -22
        && set_group(0, 0) == 0
        && group(tid) == process;
    let byte = if ok { b'x' } else { b'!' };
    sys(64, ready, (&raw const byte) as isize, 1);
    finish(0)
}

fn start_thread(entry: extern "C" fn(isize) -> !, arg: i32) {
    let top = unsafe { (&raw mut STACK.0).cast::<u8>().add(8192) } as usize;
    check(unsafe { spawn_thread(entry, top, arg as usize) } > 0, 12);
}

fn thread_group() {
    let ready = pipe();
    start_thread(worker, ready[1]);
    receive(ready[0]);
    check(group(0) == pid() && group(pid()) == pid(), 13);
    ready.into_iter().for_each(close);
}

#[cfg(target_arch = "loongarch64")]
mod la_wait {
    use super::*;

    // Observe the leader's published state before changing its process group.
    // This orders the two syscalls without relying on a host timer or on which
    // thread the scheduler runs after clone.
    fn await_leader(state: u8) {
        loop {
            let fd = sys(56, -100, c"/proc/self/stat".as_ptr() as isize, 0);
            check(fd >= 0, 60);
            let mut bytes = [0u8; 256];
            let count = sys(63, fd, bytes.as_mut_ptr() as isize, bytes.len() as isize);
            check(count > 0, 61);
            close(fd as i32);
            if bytes[..count as usize]
                .windows(4)
                .any(|w| w == [b')', b' ', state, b' '])
            {
                return;
            }
            sys(124, 0, 0, 0);
        }
    }

    extern "C" fn change_while_waiting(gate: isize) -> ! {
        await_leader(b'S');
        check(set_group(0, 0) == 0, 62);
        send(gate as i32);
        finish(0)
    }

    extern "C" fn change_after_leader_exit(ready: isize) -> ! {
        await_leader(b'Z');
        check(set_group(0, 0) == 0 && group(pid()) == pid(), 63);
        send(ready as i32);
        finish(0)
    }

    extern "C" fn handler(_: i32) {}

    fn sigaction(handler: usize, flags: usize) {
        let action = [handler, flags, 0];
        check(sys4(134, 10, action.as_ptr() as isize, 0, 8) == 0, 67);
    }

    extern "C" fn interrupt_wait(ignore_after_send: isize) -> ! {
        await_leader(b'S');
        check(set_group(0, 0) == 0, 68);
        check(sys(131, pid(), pid(), 10) == 0, 69); // SIGUSR1 to the waiting leader.
        if ignore_after_send != 0 {
            // The signal may be discarded before the leader runs its handler.
            sigaction(1, 0);
        }
        finish(0)
    }

    fn interrupted_wait(restart: bool) {
        let waiter = fork();
        if waiter == 0 {
            let gate = pipe();
            let child = waiting_child(gate);
            sigaction(
                handler as *const () as usize,
                if restart { 0x1000_0000 } else { 0 },
            );
            start_thread(interrupt_wait, i32::from(!restart));
            // Without SA_RESTART the old wait is interrupted. With it, the
            // restarted syscall selects the caller's new group at entry.
            check(wait(0, 0).0 == if restart { -10 } else { -4 }, 70);
            check(wait(0, 1).0 == -10, 71);
            send(gate[1]);
            check(wait(child, 0) == (child, 0), 72);
            finish(0)
        }
        check(wait(waiter, 0) == (waiter, 0), 73);
    }

    pub(super) fn verify() {
        interrupted_wait(false);
        interrupted_wait(true);
        let subject = fork();
        if subject == 0 {
            let gate = pipe();
            let child = waiting_child(gate);
            start_thread(change_while_waiting, gate[1]);
            check(wait(0, 0) == (child, 0) && group(0) == pid(), 64);
            finish(0)
        }
        check(wait(subject, 0) == (subject, 0), 65);

        let ready = pipe();
        let child = fork();
        if child == 0 {
            start_thread(change_after_leader_exit, ready[1]);
            finish(0)
        }
        receive(ready[0]);
        check(wait(child, 0) == (child, 0), 66);
        ready.into_iter().for_each(close);
    }
}

fn child_after_exec() {
    let ready = pipe();
    let gate = pipe();
    let parent = pid();
    let child = fork();
    if child == 0 {
        check(group(0) == parent && set_group(parent, 0) == -3, 20);
        b_altstack::enable();
        let path = c"/b_pgroup";
        let argv = [path.as_ptr() as isize, c"child".as_ptr() as isize, 0];
        let env = [0isize];
        // Use stdin/stdout for an explicit handshake across exec.
        check(sys(24, ready[1] as isize, 1, 0) == 1, 21);
        check(sys(24, gate[0] as isize, 0, 0) == 0, 22);
        sys(
            221,
            path.as_ptr() as isize,
            argv.as_ptr() as isize,
            env.as_ptr() as isize,
        );
        finish(23)
    }
    close(ready[1]);
    receive(ready[0]);
    check(group(child) == parent && set_group(child, 0) == -13, 24);
    send(gate[1]);
    check(wait(child, 0) == (child, 0), 25);
    close(ready[0]);
    gate.into_iter().for_each(close);
}

fn separate_session() {
    let ready = pipe();
    let gate = pipe();
    let child = fork();
    if child == 0 {
        check(sys(157, 0, 0, 0) == pid() && group(0) == pid(), 30);
        check(set_group(0, 0) == -1, 31);
        send(ready[1]);
        receive(gate[0]);
        finish(0)
    }
    close(ready[1]);
    receive(ready[0]);
    check(
        set_group(child, pid()) == -1 && set_group(0, child) == -1,
        32,
    );
    send(gate[1]);
    check(wait(child, 0) == (child, 0), 33);
    gate.into_iter().for_each(close);
    close(ready[0]);
}

fn waiting_child(gate: [i32; 2]) -> isize {
    let child = fork();
    if child == 0 {
        receive(gate[0]);
        finish(0)
    }
    child
}

fn group_selection() {
    let leader_gate = pipe();
    let members_gate = pipe();
    let outsider_gate = pipe();
    let leader = waiting_child(leader_gate);
    check(set_group(leader, 0) == 0 && group(leader) == leader, 40);
    let member = waiting_child(members_gate);
    check(
        set_group(member, leader) == 0 && group(member) == leader,
        41,
    );
    send(leader_gate[1]);
    check(wait(leader, 0) == (leader, 0), 42);
    let outsider = waiting_child(outsider_gate);
    let newcomer = waiting_child(members_gate);
    check(
        set_group(newcomer, leader) == 0 && group(newcomer) == leader,
        43,
    );
    check(
        wait(-leader, 1).0 == 0 && wait(-0x7fff_ffff, 1).0 == -10,
        44,
    );
    check(
        sys(129, -leader, 0, 0) == 0 && sys(129, -leader, 15, 0) == 0,
        45,
    );
    let (a, sa) = wait(-leader, 0);
    let (b, sb) = wait(-leader, 0);
    check(
        sa == 15 && sb == 15 && ((a, b) == (member, newcomer) || (a, b) == (newcomer, member)),
        46,
    );
    check(
        wait(-leader, 1).0 == -10 && sys(129, -leader, 0, 0) == -3,
        47,
    );
    check(wait(0, 1).0 == 0 && group(outsider) == pid(), 48);
    send(outsider_gate[1]);
    check(wait(0, 0) == (outsider, 0), 49);
    leader_gate.into_iter().for_each(close);
    members_gate.into_iter().for_each(close);
    outsider_gate.into_iter().for_each(close);
}

#[unsafe(no_mangle)]
extern "C" fn probe_main(sp: *const usize) -> ! {
    // The second argument identifies the post-exec child.
    if unsafe { sp.read() } == 2 {
        b_altstack::expect_disabled();
        send(1);
        receive(0);
        finish(0)
    }
    let subject = fork();
    if subject == 0 {
        check(group(0) > 0 && group(0) != pid(), 6);
        check(
            set_group(0, -1) == -22 && set_group(0, 0x7fff_ffff) == -1,
            7,
        );
        check(
            group(0x7fff_ffff) == -3 && set_group(0x7fff_ffff, 0) == -3,
            8,
        );
        #[cfg(target_arch = "loongarch64")]
        b_la_sigpending::verify();
        #[cfg(target_arch = "riscv64")]
        b_rv_sigqueueinfo::verify();
        b_altstack::verify();
        b_waitid::verify();
        b_core_dump::verify();
        #[cfg(target_arch = "loongarch64")]
        {
            b_la_job_control::verify();
            la_wait::verify();
        }
        b_wait4_usage::verify();
        thread_group();
        child_after_exec();
        separate_session();
        group_selection();
        finish(0)
    }
    let (child, status) = wait(subject, 0);
    check(child == subject && status & 0x7f == 0, 9);
    if status != 0 {
        finish((status >> 8) as isize);
    }
    let msg = b"process groups, thread sharing, exec permissions and group selection verified\n";
    check(
        sys(64, 1, msg.as_ptr() as isize, msg.len() as isize) == msg.len() as isize,
        50,
    );
    finish(0)
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    finish(99)
}
