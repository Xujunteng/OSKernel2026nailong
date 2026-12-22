// SPDX-License-Identifier: GPL-3.0-only
#include "a_wait_guest.h"

// On a single hart, a peer that never enters the kernel must be preempted
// both to let its parent run and to wake it from a timed sleep. The outer
// probe timeout catches a lost interrupt without a cooperative fallback.
static void busy_peer(void) {
    i64 addr = SYS(222,0,4096,3,0x21,-1,0); // MAP_SHARED | MAP_ANONYMOUS
    CHECK(addr > 0);
    int *gate = (int *)addr;
    __atomic_store_n(gate, 0, __ATOMIC_RELAXED);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        __atomic_store_n(gate, 1, __ATOMIC_RELEASE);
        while (__atomic_load_n(gate, __ATOMIC_ACQUIRE) == 1) {}
        quit(0);
    }
    while (!__atomic_load_n(gate, __ATOMIC_ACQUIRE)) pause_ms(1);
    i64 start = now(1);
    pause_ms(20);
    CHECK(now(1) - start >= 20000000);
    __atomic_store_n(gate, 2, __ATOMIC_RELEASE);
    reap(child);
    CHECK(SYS(215,addr,4096,0,0,0,0) == 0);
    // With the peer gone, the idle path must install a fresh one-shot.
    start = now(1);
    pause_ms(20);
    CHECK(now(1) - start >= 20000000);
    SAY(ARCH " busy peer and idle wake passed\n");
}
// Alternate both relative sleep ABIs. Reap immediately after a timed wake
// and verify that the next sleeper still receives its own one-shot.
static void idle_turns(void) {
    for (int round = 0; round < 2; ++round) {
        i64 child = SYS(220,17,0,0,0,0,0);
        CHECK(child >= 0);
        if (!child) {
            for (int i = 0; i < 48; ++i) {
                i64 ns = 1000000L + (i % 4)*250000L;
                Time ts = split(ns);
                i64 start = now(1);
                i64 rc = (i & 1) ? SYS(101,&ts,0,0,0,0,0) : SYS(115,1,0,&ts,0,0,0);
                CHECK(rc == 0 && now(1) - start >= ns);
            }
            pause_ms(2);
            quit(0);
        }
        reap(child);
    }
    SAY(ARCH " relative sleep and reap passed\n");
}
static int selector(void) {
    int p[2];
    CHECK(SYS(59,p,0,0,0,0,0) == 0);
    i64 fd = SYS(56,-100,"/busybox",0,0,0,0);
    CHECK(fd >= 0 && p[0] < 64);
    i64 child = SYS(220,0x411,0,0,0,0,0); // CLONE_FILES | SIGCHLD
    CHECK(child >= 0);
    if (!child) {
        pause_ms(40);
        CHECK(SYS(24,fd,p[0],0,0,0,0) == p[0]);
        quit(0);
    }
    i64 reads = 1L << p[0];
    Time zero = {0,0};
    CHECK(SYS(72,p[0]+1,&reads,0,0,0,0) == 1);
    i64 a = SYS(73,0,0,&zero,0,0,0);
    i64 b = SYS(73,0,0,&zero,0,0,0);
    reap(child);
    if (a == 0 && b == 0) { SAY("selector clean\n"); return 0; }
    SAY("stale selector\n");
    return 1;
}
static int absolute_wait(int futex, i64 duration) {
    int word = 0;
    i64 end = now(0) + duration;
    Time ts = split(end);
    if (futex) {
        CHECK(SYS(98,&word,265,0,&ts,0,-1) == -110);
    } else {
        CHECK(SYS(115,0,1,&ts,0,0,0) == 0);
    }
    if (now(0) >= end) return 0;
    if (futex) SAY("early futex\n");
    else SAY("early sleep\n");
    return 1;
}
// Jump the guest's wall clock across an already armed wait. The relative
// CLOCK_REALTIME control must still wait for the full monotonic interval.
static void step_during_wait(int kind) {
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        pause_ms(40);
        Time future = split(now(0) + 4000000000L);
        CHECK(SYS(112,0,&future,0,0,0,0) == 0);
        quit(0);
    }
    i64 start = now(1);
    if (kind == 2) {
        Time delay = split(200000000);
        CHECK(SYS(115,0,0,&delay,0,0,0) == 0);
        CHECK(now(1) - start >= 200000000);
    } else {
        CHECK(absolute_wait(kind, 3000000000L) == 0);
        CHECK(now(1) - start < 2000000000L);
    }
    reap(child);
}
// Moving realtime back must not consume an absolute timeout at the old
// monotonic projection. An early removal would also lose a futex wakeup.
static void step_back(int futex) {
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        pause_ms(40);
        Time past = split(now(0) - 200000000L);
        CHECK(SYS(112,0,&past,0,0,0,0) == 0);
        quit(0);
    }
    i64 start = now(1);
    CHECK(absolute_wait(futex, 250000000L) == 0);
    CHECK(now(1) - start >= 400000000L);
    reap(child);
}
// The first kernel copy to or from an untouched mapping can pin file
// pages. Exercise both directions without touching either page beforehand.
static void mapped_io(void) {
    enum { PAGE = 4096 };
    static unsigned char source[PAGE] __attribute__((aligned(PAGE)));
    i64 a = SYS(56,-100,"/tmp/data",0102,0600,0,0);
    i64 b = SYS(56,-100,"/tmp/buffer",0102,0600,0,0);
    CHECK(a >= 0 && b >= 0);
    for (int i = 0; i < PAGE; ++i) source[i] = (unsigned char)(i*7+11);
    CHECK(SYS(64,b,source,PAGE,0,0,0) == PAGE);
    CHECK(SYS(46,b,2*PAGE,0,0,0,0) == 0);
    i64 mapping = SYS(222,0,2*PAGE,3,1,b,0); // MAP_SHARED, read/write
    CHECK(mapping > 0);
    unsigned char *buf = (unsigned char *)mapping;
    CHECK(SYS(64,a,buf,PAGE,0,0,0) == PAGE);
    CHECK(SYS(62,a,0,0,0,0,0) == 0);
    CHECK(SYS(63,a,buf+PAGE,PAGE,0,0,0) == PAGE);
    for (int i = 0; i < PAGE; ++i) CHECK(buf[PAGE+i] == source[i]);
    CHECK(SYS(215,buf,2*PAGE,0,0,0,0) == 0);
    CHECK(SYS(57,a,0,0,0,0,0) == 0 && SYS(57,b,0,0,0,0,0) == 0);
    SAY(ARCH " mapped file I/O passed\n");
}
// Apply an offset in nanoseconds after earlier clock_settime calls. TAI
// tracks realtime; changing either must leave the monotonic epoch alone.
static void wall_offset(void) {
    volatile i64 tx[26];
    for (int i = 0; i < 26; i++) tx[i] = 0;
    tx[0] = 0x80; // ADJ_TAI
    tx[6] = 37;
    CHECK(SYS(171,tx,0,0,0,0,0) >= 0 && tx[20] == 37);
    i64 before = now(0);
    i64 utc = now(11) - 37000000000L;
    CHECK(before <= utc && utc <= now(0));
    tx[0] = 0x2100; // ADJ_SETOFFSET | ADJ_NANO
    tx[9] = 1;
    tx[10] = 250000000;
    i64 start = now(1);
    before = now(0);
    CHECK(SYS(266,0,tx,0,0,0,0) >= 0);
    i64 advanced = now(0) - before;
    CHECK(advanced >= 1250000000L && advanced < 1250000000L + now(1) - start + 10000000L);
    SAY(ARCH " wall offset and TAI passed\n");
}
// The four LA fd waits may keep translations only on a normal return.
// Exercise immediate completion, delayed resumption, and a different
// process writing through the same virtual address between wait and wake.
#ifndef __riscv
static void fd_wait_returns(void) {
    i64 ep = SYS(20,0,0,0,0,0,0);
    CHECK(ep >= 0);
    i64 event[4];
    for (int i = 0; i < 64; i++) {
        Time zero = {0,0};
        CHECK(SYS(22,ep,event,1,0,0,8) == 0);
        CHECK(SYS(441,ep,event,1,&zero,0,8) == 0);
        CHECK(SYS(72,0,0,0,0,&zero,0) == 0);
        CHECK(SYS(73,0,0,&zero,0,8,0) == 0);
    }
    Time delay = split(1000000);
    i64 start = now(1);
    CHECK(SYS(441,ep,event,1,&delay,0,8) == 0);
    CHECK(now(1) - start >= 1000000);
    CHECK(SYS(57,ep,0,0,0,0,0) == 0);

    int pipe[2];
    CHECK(SYS(59,pipe,0,0,0,0,0) == 0);
    volatile i64 canary = 11;
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        canary = 22;
        pause_ms(2);
        CHECK(SYS(64,pipe[1],&canary,8,0,0,0) == 8);
        quit(0);
    }
    struct { int fd; short events, revents; } p = { pipe[0], 1, 0 };
    delay = split(1000000000);
    CHECK(SYS(73,&p,1,&delay,0,8,0) == 1 && (p.revents & 1));
    CHECK(canary == 11);
    i64 sent = 0;
    CHECK(SYS(63,pipe[0],&sent,8,0,0,0) == 8 && sent == 22);
    reap(child);
    CHECK(SYS(57,pipe[0],0,0,0,0,0) == 0);
    CHECK(SYS(57,pipe[1],0,0,0,0,0) == 0);
    SAY("LA fd wait returns passed\n");
}
#endif

// Release normal readers together. A first finisher that only needs a
// short CPU burst must not be the only reader to receive a turn.
static void reader_turns(void) {
    enum { N = 4, PAGE = 4096 };
    struct race { int ready[N], go, done, read[N]; };
    static const unsigned char data[1024] = { [0] = 'a', [1023] = 'z' };
    i64 fd = SYS(56,-100,"/tmp/readers",0302,0600,0,0);
    CHECK(fd >= 0);
    CHECK(!SYS(35,-100,"/tmp/readers",0,0,0,0));
    CHECK(SYS(64,fd,data,sizeof(data),0,0,0) == sizeof(data));
    i64 addr = SYS(222,0,PAGE,3,0x21,-1,0);
    CHECK(addr > 0);
    volatile struct race *s = (void *)addr;
    i64 children[N];
    for (int i = 0; i < N; ++i) {
        children[i] = SYS(220,17,0,0,0,0,0);
        CHECK(children[i] >= 0);
        if (children[i]) continue;
        s->ready[i] = 1;
        while (!s->go) SYS(124,0,0,0,0,0,0);
        i64 start = now(2); // CLOCK_PROCESS_CPUTIME_ID excludes time waiting for a turn.
        while (!s->done) {
            unsigned char buf[sizeof(data)];
            for (int j = 0; j < 8 && !s->done; ++j) {
                CHECK(SYS(67,fd,buf,sizeof(buf),0,0,0) == sizeof(buf));
                CHECK(buf[0] == 'a' && buf[1023] == 'z');
                s->read[i] = 1;
            }
            if (now(2)-start >= 6000000) s->done = 1;
        }
        quit(0);
    }
    for (int i = 0; i < N; ++i)
        while (!s->ready[i]) SYS(124,0,0,0,0,0,0);
    s->go = 1;
    for (int i = 0; i < N; ++i) reap(children[i]);
    for (int i = 0; i < N; ++i) CHECK(s->read[i]);
    CHECK(!SYS(57,fd,0,0,0,0,0));
    CHECK(!SYS(215,addr,PAGE,0,0,0,0));
    SAY(ARCH " normal reader turns passed\n");
}

// Two single-page holes cannot hold a two-page file mapping. The file
// must stay shared across fork and close, and unmap must release it.
static void fragmented_file(void) {
#ifdef __riscv
    enum { ARENA = 128 << 20 };
#else
    enum { ARENA = 48 << 20 };
#endif
    enum { PAGE = 4096 };
    i64 base = SYS(222,0,ARENA,1,0x22,-1,0); // private, read-only, untouched
    CHECK(base > 0);
    CHECK(!SYS(215,base,PAGE,0,0,0,0));
    CHECK(!SYS(215,base+2*PAGE,PAGE,0,0,0,0));
    i64 fd = SYS(56,-100,"/tmp/spill",0302,0600,0,0);
    CHECK(fd >= 0);
    CHECK(!SYS(46,fd,3*PAGE,0,0,0,0));
    CHECK(!SYS(35,-100,"/tmp/spill",0,0,0,0));
    i64 addr = SYS(222,0,2*PAGE,3,1,fd,PAGE);
    CHECK(addr > 0 && (addr+2*PAGE <= base || addr >= base+ARENA));
    volatile unsigned char *mem = (void *)addr;
    mem[0] = 17;
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(!SYS(57,fd,0,0,0,0,0));
        CHECK(mem[0] == 17 && mem[PAGE] == 0);
        mem[PAGE] = 41;
        quit(0);
    }
    reap(pid);
    unsigned char value = 0;
    CHECK(SYS(67,fd,&value,1,2*PAGE,0,0) == 1 && value == 41);
    CHECK(!SYS(57,fd,0,0,0,0,0));
    CHECK(mem[0] == 17 && mem[PAGE] == 41);
    CHECK(!SYS(215,addr,2*PAGE,0,0,0,0));
    CHECK(!SYS(215,base,ARENA,0,0,0,0));
    SAY(ARCH " fragmented file passed\n");
}

// Check a real wake through the second word, including atomic failure before sleeping.
static void vector_wait(void) {
    struct entry { unsigned long value, addr; unsigned flags, reserved; };
    i64 base = SYS(222,0,4096,3,0x21,-1,0);
    CHECK(base > 0);
    volatile unsigned *w = (void *)base;
    struct entry set[2] = {{0,base,2,0},{0,base+4,2,0}};
    Time past = {0,1};
    CHECK(SYS(449,set,0,0,0,0,0) == -22);
    CHECK(SYS(449,set,129,0,0,0,0) == -22);
    CHECK(SYS(449,set,2,1,0,0,0) == -22);
    CHECK(SYS(449,set,2,0,&past,7,0) == -22);
    CHECK(SYS(449,-1,2,0,&past,1,0) == -14);
    set[1].reserved=1;
    CHECK(SYS(449,set,2,0,&past,1,0) == -22);
    set[1].reserved=0;
    set[1].value=1;
    CHECK(SYS(449,set,2,0,&past,1,0) == -11);
    CHECK(SYS(98,w,1,1,0,0,0)==0);
    set[1].value=0;
    CHECK(SYS(449,set,2,0,&past,1,0)==-110);
    CHECK(SYS(449,set,2,0,&past,0,0)==-110);
    // A real deadline must expire, releasing every registration.
    Time until=split(now(1)+2000000);
    CHECK(SYS(449,set,2,0,&until,1,0)==-110);
    CHECK(SYS(98,w+1,1,1,0,0,0)==0);
    i64 child=SYS(220,17,0,0,0,0,0);
    CHECK(child>=0);
    if (!child) {
        Time end=split(now(1)+1000000000);
        w[2]=1;
        CHECK(SYS(449,set,2,0,&end,1,0)==1);
        quit(0);
    }
    while (!w[2]) SYS(124,0,0,0,0,0,0);
    i64 end=now(1)+1000000000;
    for (;;) {
        i64 n=SYS(98,w+1,3,0,1,w+3,0);
        if (n==1) break;
        CHECK(n==0 && now(1)<end);
        SYS(124,0,0,0,0,0,0);
    }
    CHECK(SYS(98,w+1,1,1,0,0,0)==0);
    CHECK(SYS(98,w+3,1,1,0,0,0)==1);
    CHECK(SYS(98,w,1,1,0,0,0)==0);
    reap(child);
    CHECK(SYS(215,base,4096,0,0,0,0)==0);
    SAY(ARCH " vector futex passed\n");
}

void _start(void) {
    vector_wait();
    reader_turns();
#ifndef __riscv
    fd_wait_returns();
#endif
    fragmented_file();
    busy_peer();
    idle_turns();
    int failed = selector();
    tick(9000);
    failed |= absolute_wait(0, 250000000);
    failed |= absolute_wait(1, 250000000);
    tick(10000);
    if (failed) quit(1);
    for (int i = 0; i < 3; i++) step_during_wait(i);
    step_back(0);
    step_back(1);
    wall_offset();
    mapped_io();
    SAY(ARCH " wait checks passed\n");
    quit(0);
}
