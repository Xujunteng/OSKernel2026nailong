// SPDX-License-Identifier: GPL-3.0-only
// Freestanding RV64/LA64 guest for the synthetic /busybox + /ltp_testcode.sh
// disk layout used by scripts/test-a-ltp-guards.sh. No contest files needed.
#include "a_wait_guest.h"

typedef struct { i64 interval_s, interval_us, sec, us; } Setting;
static volatile int hits;
static void caught(int sig) {
    if (sig == 26 || sig == 27) ++hits;
}

static Setting get(int which) {
    Setting s;
    CHECK(SYS(102,which,&s,0,0,0,0) == 0);
    return s;
}

static void aliases(int base, int alarm) {
    Time a, b;
    CHECK(SYS(114,alarm,0,0,0,0,0) == 0);
    CHECK(SYS(114,alarm,&a,0,0,0,0) == 0 && SYS(114,base,&b,0,0,0,0) == 0);
    CHECK(a.sec == b.sec && a.ns == b.ns && (a.sec || a.ns));
    i64 start = now(base), sample = now(alarm);
    CHECK(start <= sample && sample <= now(base));
    CHECK(SYS(113,alarm,-1,0,0,0,0) == -14);
}

// The child never enters the kernel voluntarily while waiting for its
// handlers. A missing dispatch interrupt will leave it stuck in user mode.
static void periodic(int which) {
    int sig = 25 + which;
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        Setting empty = get(which);
        CHECK(!empty.sec && !empty.us && !empty.interval_s && !empty.interval_us);
        i64 act[4] = {(i64)caught,0,0,0};
        CHECK(SYS(134,sig,act,0,8,0,0) == 0);
        Setting s = {0,20000,0,20000};
        CHECK(SYS(103,which,&s,0,0,0,0) == 0);
        while (hits < 3) asm volatile("" ::: "memory");
        act[0] = 0;
        CHECK(SYS(134,sig,act,0,8,0,0) == 0);
        for (;;) asm volatile("" ::: "memory");
    }
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == sig);
}

// A separate stack is mandatory after CLONE_THREAD. Enter the worker
// without returning through a frame on the leader's stack.
#ifdef __riscv
asm(".global _start\n_start: ld a0,0(sp)\naddi a1,sp,8\ntail program\n"
    ".global launch\nlaunch: li a7,220\necall\nbeqz a0,worker\nret\n");
#else
asm(".global _start\n_start: ld.d $a0,$sp,0\naddi.d $a1,$sp,8\nb program\n"
    ".global launch\nlaunch: li.w $a7,220\nsyscall 0\nbeqz $a0,worker\njr $ra\n");
#endif
extern i64 launch(i64, void *, i64, i64, i64);
static char stack[16384] __attribute__((aligned(16)));
static volatile int tid = 1;
static volatile int done;

void worker(void) {
    CHECK(get(1).interval_us == 12000);
    while (!done) asm volatile("" ::: "memory");
    quit(0);
}

static void shared_timer(void) {
    i64 mask = 1L << 25;
    CHECK(SYS(135,0,&mask,0,8,0,0) == 0);
    Setting s = {0,12000,0,40000};
    CHECK(SYS(103,1,&s,0,0,0,0) == 0);
    pause_ms(100);
    CHECK(get(1).us > 20000);
    // Linux raw clone puts child_tid after TLS on RV and before it on LA.
#ifdef __riscv
    CHECK(launch(0x210f00,stack+sizeof(stack),0,0,(i64)&tid) > 0);
#else
    CHECK(launch(0x210f00,stack+sizeof(stack),0,(i64)&tid,0) > 0);
#endif
    Time timeout = {1,0};
    int info[32];
    CHECK(SYS(137,&mask,info,&timeout,8,0,0) == 26);
    CHECK(info[0] == 26 && info[2] == 128);
    done = 1;
    while (tid) SYS(124,0,0,0,0,0,0);
    CHECK(SYS(103,1,0,&s,0,0,0) == 0 && s.interval_us == 12000);
    CHECK(!get(1).us);
}

void program(i64 argc, char **argv) {
    if (argc == 2 && argv[1][0] == '@') {
        for (int i = 1; i <= 2; ++i) {
            Setting s;
            CHECK(SYS(103,i,0,&s,0,0,0) == 0);
            CHECK(s.interval_s == i && s.sec > 0 && s.sec <= 10);
        }
        SAY(ARCH " CPU interval timers and alarm clocks verified\n");
        quit(0);
    }
    tick(11000);
    aliases(0,8);
    aliases(7,9);
    tick(10000);
    CHECK(SYS(114,10,0,0,0,0,0) == -22);
    CHECK(SYS(102,3,0,0,0,0,0) == -22);
    for (int i = 1; i <= 2; ++i) {
        CHECK(SYS(102,i,-1,0,0,0,0) == -14);
        Setting s = {0,1000000,1,0};
        CHECK(SYS(103,i,&s,0,0,0,0) == -22);
        s = (Setting){i,0,10,0};
        CHECK(SYS(103,i,&s,&s,0,0,0) == 0);
        CHECK(!s.interval_s && !s.sec && !s.us);
        periodic(i);
        CHECK(get(i).interval_s == i);
    }
    shared_timer();
    Setting s = {1,0,10,0};
    CHECK(SYS(103,1,&s,0,0,0,0) == 0);
    const char *args[] = {"/busybox", "@after-exec", 0};
    const char *env[] = {0};
    SYS(221,args[0],args,env,0,0,0);
    quit(1);
}
