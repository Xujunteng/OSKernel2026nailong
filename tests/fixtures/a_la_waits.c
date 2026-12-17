// SPDX-License-Identifier: GPL-3.0-only
// Freestanding LA/RV guest on a synthetic disk. No libc or contest files.
#ifdef __riscv
#define TRAP "ecall"
#define ARCH "RV"
#else
#define TRAP "syscall 0"
#define ARCH "LA"
#endif
typedef long i64;
typedef struct { i64 sec, ns; } Time;
static i64 call(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
    register i64 x0 asm("a0") = a, x1 asm("a1") = b, x2 asm("a2") = c;
    register i64 x3 asm("a3") = d, x4 asm("a4") = e, x5 asm("a5") = f;
    register i64 nr asm("a7") = n;
    asm volatile(TRAP : "+r"(x0) : "r"(nr), "r"(x1), "r"(x2),
                 "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
}
#define SYS(n,a,b,c,d,e,f) call(n,(i64)(a),(i64)(b),(i64)(c),(i64)(d),(i64)(e),(i64)(f))
#define SAY(s) SYS(64,1,s,sizeof(s)-1,0,0,0)
static void quit(int status) {
    SYS(93,status,0,0,0,0,0);
    __builtin_unreachable();
}
#define CHECK(c) do { if (!(c)) { SAY("failed " #c "\n"); quit(1); } } while (0)
static i64 now(int id) {
    Time ts;
    CHECK(SYS(113,id,&ts,0,0,0,0) == 0);
    return ts.sec*1000000000 + ts.ns;
}
static Time split(i64 ns) {
    return (Time){ns/1000000000,ns%1000000000};
}
static void tick(int usec) {
    volatile i64 tx[26];
    for (int i = 0; i < 26; i++) tx[i] = 0;
    tx[0] = 0x4000;
    tx[11] = usec;
    CHECK(SYS(171,tx,0,0,0,0,0) >= 0);
}
static void pause_ms(int ms) {
    Time ts = split(ms*1000000);
    CHECK(SYS(115,1,0,&ts,0,0,0) == 0);
}
static void reap(i64 child) {
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == 0);
}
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
void _start(void) {
    busy_peer();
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
