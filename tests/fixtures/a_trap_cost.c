// SPDX-License-Identifier: GPL-3.0-only
// Guest-visible elapsed time. Compare medians between builds on the same host.
#include "a_wait_guest.h"

static void report(const char *name, i64 ns, i64 n) {
    char buf[48];
    int end = 0;
    while (name[end]) { buf[end] = name[end]; end++; }
    buf[end++] = ' ';
    int pos = end;
    ns /= n;
    do { buf[pos++] = '0' + ns % 10; ns /= 10; } while (ns);
    for (int i = end, j = pos - 1; i < j; i++, j--) {
        char c = buf[i]; buf[i] = buf[j]; buf[j] = c;
    }
    buf[pos++] = '\n';
    CHECK(SYS(64, 1, buf, pos, 0, 0, 0) == pos);
}

static void identities(int nr, i64 expected, const char *label) {
    i64 start = now(1);
    for (int i = 0; i < 5000; i++)
        CHECK(SYS(nr,0,0,0,0,0,0) == expected);
    report(label, now(1) - start, 5000);
}

// Repeat with a real file, then make one descriptor stale. A failed scan
// must leave every user bit (including padding) intact.
static void files(void) {
    i64 fd = SYS(56,-100,"/busybox",0,0,0,0);
    CHECK(fd >= 0 && fd < 16);
    for (int i = 16; i < 116; i++) CHECK(SYS(24,fd,i,0,0,0,0) == i);
    for (int k = 0; k < 3; k++) {
        unsigned long set[2] = {~0UL << 16, ~0UL};
        i64 start = now(1);
        for (int i = 0; i < 1000; i++) {
            CHECK(SYS(72,116,set,0,0,0,0) == 100);
            CHECK(set[0] == (~0UL << 16) && set[1] == (~0UL >> 12));
        }
        report("select-ns", now(1) - start, 1000);
    }
    // A dup3 replacement must invalidate a warm entry in the high fd chunk.
    int fds[2];
    CHECK(SYS(59,fds,0,0,0,0,0) == 0);
    unsigned long one[2] = {0,1UL<<6};
    Time zero = {0,0};
    CHECK(SYS(72,71,one,0,0,&zero,0) == 1);
    CHECK(SYS(24,fds[0],70,0,0,0,0) == 70);
    CHECK(SYS(72,71,one,0,0,&zero,0) == 0 && !one[1]);
    CHECK(SYS(24,fd,70,0,0,0,0) == 70);
    one[1] = 1UL<<6;
    CHECK(SYS(72,71,0,one,0,&zero,0) == 1);
    CHECK(SYS(72,71,0,one,0,-1,0) == -14);
    CHECK(SYS(72,71,0,one,0,&zero,-1) == -14);
    CHECK(SYS(57,fds[0],0,0,0,0,0) == 0);
    CHECK(SYS(57,fds[1],0,0,0,0,0) == 0);
    SAY(ARCH " select replacement and fault fallback passed\n");
    CHECK(SYS(57,70,0,0,0,0,0) == 0);
    unsigned long bad[2] = {~0UL << 16, ~0UL};
    CHECK(SYS(72,116,0,bad,0,0,0) == -9 && bad[1] == ~0UL);
}

#ifdef __riscv
// Compare live fstat and newfstatat(AT_EMPTY_PATH) with the first full
// query, including padding. Neither call may cache a size or an fd.
static void attributes(i64 fd) {
    static unsigned long words[1024] __attribute__((aligned(4096)));
    unsigned long *out = words + 16;
    CHECK(SYS(80,fd,words,0,0,0,0) == 0 && words[6] == 5248);
    for (int k = 0; k < 3; ++k) {
        i64 start = now(1);
        for (int i = 0; i < 1000; ++i)
            CHECK(SYS(80,fd,out,0,0,0,0) == 0);
        report("fstat-ns", now(1)-start, 1000);
        for (int i = 0; i < 16; ++i) CHECK(words[i] == out[i]);
        start = now(1);
        for (int i = 0; i < 1000; ++i)
            CHECK(SYS(79,fd,"",out,4096,0,0) == 0);
        report("fstatat-ns", now(1)-start, 1000);
        for (int i = 0; i < 16; ++i) CHECK(words[i] == out[i]);
    }
    CHECK(SYS(46,fd,23,0,0,0,0) == 0);
    CHECK(SYS(80,fd,out,0,0,0,0) == 0 && out[6] == 23);
    CHECK(SYS(79,fd,"",words+504,4096,0,0) == 0 && words[510] == 23);
    CHECK(SYS(79,fd,"",out,0,0,0) == -2);
    CHECK(SYS(79,fd,-1,out,4096,0,0) == -14);
    CHECK(SYS(80,fd,out,0,0,0,0) == 0);
    CHECK(SYS(80,fd,-1,0,0,0,0) == -14);
    CHECK(SYS(80,-1,out,0,0,0,0) == -9);
    SAY("RV live fd metadata and fallback passed\n");
}
#endif

// Exercise real payloads and verify that a failed copy does not advance
// the file offset. Alternate small writes and monotonic clock samples.
static void transfers(void) {
    static unsigned char data[8192] __attribute__((aligned(4096)));
    static unsigned char readback[8192] __attribute__((aligned(4096)));
    i64 fd = SYS(56,-100,"/tmp/trap-bytes",0102|01000,0600,0,0);
    CHECK(fd >= 0);
    i64 start = now(1);
    for (int i = 0; i < 80; i++) {
        for (int j = 0; j < 64; j++) data[j] = i+j+1;
        CHECK(SYS(64,fd,data,64,0,0,0) == 64);
        CHECK(now(1) >= start);
    }
    CHECK(SYS(64,fd,-1,64,0,0,0) == -14);
    CHECK(SYS(113,1,-1,0,0,0,0) == -14);
    for (int i = 0; i < 128; i++) data[4050+i] = 255-i;
    CHECK(SYS(64,fd,data+4050,128,0,0,0) == 128);
    CHECK(SYS(62,fd,0,1,0,0,0) == 5248);
    CHECK(SYS(62,fd,0,0,0,0,0) == 0);
    CHECK(SYS(63,fd,readback,sizeof(readback),0,0,0) == 5248);
    for (int i = 0; i < 5120; i++)
        CHECK(readback[i] == i/64 + i%64 + 1);
    for (int i = 0; i < 128; i++) CHECK(readback[5120+i] == 255-i);
#ifdef __riscv
    attributes(fd);
#endif
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
    SAY(ARCH " RAM write and fallback passed\n");
}

static volatile int caught;
static void handler(int signal) { caught = signal; }

#ifdef __riscv
// Cover entry, fast return and the next full trap. Express each sentinel
// as an output so GCC checks its actual value after the ecall.
static void registers(i64 pid) {
    for (i64 i = 0; i < 140; i++) {
        register i64 x asm("t0") = 101 + i, y asm("t1") = 202 + i;
        register i64 z asm("t2") = 303 + i, arg asm("a1") = 404 + i;
        register i64 result asm("a0") = -1, nr asm("a7") = 172;
        asm volatile("ecall" : "+r"(x), "+r"(y), "+r"(z), "+r"(arg),
                     "+r"(result), "+r"(nr) :: "memory");
        CHECK(result == pid && nr == 172 && arg == 404 + i);
        CHECK(x == 101 + i && y == 202 + i && z == 303 + i);
    }
    SAY("RV identity register preservation passed\n");
}

static i64 counter(void) {
    i64 ticks;
    asm volatile("rdtime %0" : "=r"(ticks) :: "memory");
    return ticks;
}

static void sleeps(i64 pid, i64 ppid) {
    Time resolution;
    CHECK(SYS(114,1,&resolution,0,0,0,0) == 0);
    // QEMU virt's 10 MHz timebase. No intervening syscall between the
    // last identity query and entry into the relative sleep.
    CHECK(resolution.sec == 0 && resolution.ns == 100);
    int ids[] = {172,173,178};
    Time delay = split(2000000);
    for (int i = 0; i < 3; i++) {
        const int counts[] = {32, 33, 34, 64, 65, 66};
        for (int jn = 0; jn < 6; jn++) {
            int n = counts[jn];
            for (int which = 0; which < 2; which++) {
                for (int j = 0; j < n; j++)
                    CHECK(SYS(ids[i],0,0,0,0,0,0) == (i == 1 ? ppid : pid));
                i64 begin = counter();
                i64 rc = which ? SYS(101,&delay,0,0,0,0,0)
                               : SYS(115,1,0,&delay,0,0,0);
                i64 end = counter();
                CHECK(rc == 0 && (end-begin)*resolution.ns >= delay.ns);
            }
        }
    }
    SAY("RV relative sleep boundaries passed\n");
}

static void accounting(i64 pid) {
    i64 fd = SYS(56,-100,"/proc/self/stat",0,0,0,0);
    CHECK(fd >= 0);
    char data[1024];
    i64 before[4], after[4], usage[18];
    CHECK(SYS(153,before,0,0,0,0,0) >= 0);
    // Cross a 10 ms accounting tick even on fast hosts. Keep the strict
    // ordering check below and the separate latency probes unchanged.
    for (int i = 0; i < 200000; i++)
        CHECK(SYS(172,0,0,0,0,0,0) == pid);
    i64 n = SYS(63,fd,data,sizeof(data),0,0,0);
    CHECK(n > 0 && n < sizeof(data));
    CHECK(SYS(165,0,usage,0,0,0,0) == 0);
    CHECK(SYS(153,after,0,0,0,0,0) >= 0);
    // The guest executable's comm has no spaces. Field 15 is stime.
    int i = 0;
    for (int j = 0; j < 14; j++) {
        while (i < n && data[i] != ' ') i++;
        CHECK(i++ < n);
    }
    i64 system = 0;
    while (i < n && data[i] >= '0' && data[i] <= '9')
        system = system*10 + data[i++] - '0';
    i64 ru = usage[2]*100 + usage[3]/10000;
    CHECK(before[1] < system && system <= ru && ru <= after[1]);
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
    SAY("RV proc times and rusage passed\n");
}

asm(".global start_worker\nstart_worker: li a7,220\necall\nbeqz a0,worker\nret\n");
extern i64 start_worker(i64,void *,i64,i64,i64);
static char stack[16384] __attribute__((aligned(16)));
static volatile int tid = 1;
static volatile i64 worker_id, group_id;
void worker(void) {
    i64 me = SYS(178,0,0,0,0,0,0);
    for (int i = 0; i < 100; i++) CHECK(SYS(178,0,0,0,0,0,0) == me);
    group_id = SYS(172,0,0,0,0,0,0);
    worker_id = me;
    quit(0);
}

static void related(i64 self, i64 supervisor) {
    i64 child = start_worker(0x210f00,stack+sizeof(stack),0,0,(i64)&tid);
    CHECK(child > 0 && child != self);
    while (tid) SYS(124,0,0,0,0,0,0);
    CHECK(worker_id == child && group_id == self);
    int pipe[2];
    CHECK(SYS(59,pipe,0,0,0,0,0) == 0);
    child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        i64 me = SYS(172,0,0,0,0,0,0);
        i64 grandchild = SYS(220,17,0,0,0,0,0);
        CHECK(grandchild >= 0);
        if (grandchild) { pause_ms(10); quit(0); }
        i64 parent = SYS(173,0,0,0,0,0,0);
        CHECK(parent == me);
        while (parent == me) parent = SYS(173,0,0,0,0,0,0);
        CHECK(SYS(64,pipe[1],&parent,sizeof(parent),0,0,0) == sizeof(parent));
        quit(0);
    }
    CHECK(SYS(57,pipe[1],0,0,0,0,0) == 0);
    reap(child);
    i64 adopt = 0;
    CHECK(SYS(63,pipe[0],&adopt,sizeof(adopt),0,0,0) == sizeof(adopt));
    CHECK(adopt == supervisor);
    CHECK(SYS(57,pipe[0],0,0,0,0,0) == 0);
    SAY("RV worker TID and orphan PPID passed\n");
}
#endif

// Exercise both the private single-page device path and the full user
// copy path. No successful prefix when page two fails validation.
static void devices(void) {
    i64 zero = SYS(56,-100,"/dev/zero",0,0,0,0);
    i64 null = SYS(56,-100,"/dev/null",2,0,0,0);
    CHECK(zero >= 0 && null >= 0);
    unsigned long value;
    for (int i = 0; i < 256; i++) {
        value = ~0UL;
        CHECK(SYS(64,null,&value,8,0,0,0) == 8 && value == ~0UL);
        CHECK(SYS(63,zero,&value,8,0,0,0) == 8 && value == 0);
    }
    CHECK(SYS(64,zero,&value,1,0,0,0) == -9);
    CHECK(SYS(63,null,&value,1,0,0,0) == 0);
    CHECK(SYS(63,zero,-1,1,0,0,0) == -14);
    CHECK(SYS(64,null,-1,1,0,0,0) == -14);

    i64 base = SYS(222,0,8192,3,0x22,-1,0);
    CHECK(base > 0);
    unsigned char *edge = (unsigned char *)(base + 4096);
    for (int i = -5; i < 5; i++) edge[i] = 0x7b;
    CHECK(SYS(226,edge,4096,0,0,0,0) == 0);
    CHECK(SYS(63,zero,edge-4,8,0,0,0) == -14);
    CHECK(SYS(64,null,edge-4,8,0,0,0) == -14);
    CHECK(SYS(226,edge,4096,1,0,0,0) == 0);
    CHECK(SYS(63,zero,edge-4,8,0,0,0) == -14);
    CHECK(SYS(64,null,edge-4,8,0,0,0) == 8);
    for (int i = -5; i < 5; i++) CHECK(edge[i] == 0x7b);
    CHECK(SYS(226,edge,4096,3,0,0,0) == 0);
    CHECK(SYS(63,zero,edge-4,8,0,0,0) == 8);
    for (int i = -4; i < 4; i++) CHECK(edge[i] == 0);
    CHECK(edge[-5] == 0x7b && edge[4] == 0x7b);
    CHECK(SYS(215,base,8192,0,0,0,0) == 0);

    // The child uses inherited dups on a shared page. Its closes must
    // not invalidate the parent's descriptors or hide the shared write.
    i64 z = SYS(23,zero,0,0,0,0,0), n = SYS(23,null,0,0,0,0,0);
    CHECK(z >= 0 && n >= 0);
    CHECK(SYS(57,zero,0,0,0,0,0) == 0 && SYS(57,null,0,0,0,0,0) == 0);
    i64 addr = SYS(222,0,4096,3,0x21,-1,0);
    CHECK(addr > 0);
    volatile unsigned long *shared = (volatile unsigned long *)addr;
    *shared = ~0UL;
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(SYS(64,n,shared,8,0,0,0) == 8 && *shared == ~0UL);
        CHECK(SYS(63,z,shared,8,0,0,0) == 8 && *shared == 0);
        CHECK(SYS(57,z,0,0,0,0,0) == 0 && SYS(57,n,0,0,0,0,0) == 0);
        quit(0);
    }
    reap(pid);
    CHECK(*shared == 0);
    value = ~0UL;
    CHECK(SYS(64,n,&value,8,0,0,0) == 8 && value == ~0UL);
    CHECK(SYS(63,z,&value,8,0,0,0) == 8 && value == 0);
    CHECK(SYS(57,z,0,0,0,0,0) == 0 && SYS(57,n,0,0,0,0,0) == 0);
    CHECK(SYS(215,addr,4096,0,0,0,0) == 0);
    SAY(ARCH " memory device permissions and inherited dups passed\n");
}

void _start(void) {
    i64 self = SYS(172,0,0,0,0,0,0), parent = SYS(173,0,0,0,0,0,0);
    CHECK(self > 0 && parent > 0 && self != parent);
    i64 action[4] = {1}, old[4] = {0};
    CHECK(SYS(134,10,action,0,8,0,0) == 0);
    for (int k = 0; k < 3; k++) {
        identities(172, self, "getpid-ns");
        identities(173, parent, "getppid-ns");
        identities(178, self, "gettid-ns");
        i64 start = now(1);
        for (int i = 0; i < 3000; i++) {
            action[0] = i & 1;
            CHECK(SYS(134,10,action,old,8,0,0) == 0 && old[0] == !(i & 1));
        }
        report("sigaction-ns", now(1) - start, 3000);
    }
    // Old action may alias the input. Bad pointers must not install an action.
    action[0] = 0;
    CHECK(SYS(134,10,action,action,8,0,0) == 0 && action[0] == 1);
    CHECK(SYS(134,10,action,-1,8,0,0) == -14);
    CHECK(SYS(134,10,-1,old,8,0,0) == -14);
    CHECK(SYS(134,10,0,old,8,0,0) == 0 && old[0] == 0);
    CHECK(SYS(134,9,action,0,8,0,0) == -22);
    action[0] = (i64)handler;
    CHECK(SYS(134,10,action,0,8,0,0) == 0);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        i64 pid = SYS(172,0,0,0,0,0,0);
        CHECK(pid != self && pid > 0);
        for (int i = 0; i < 100; i++) CHECK(SYS(173,0,0,0,0,0,0) == self);
        CHECK(SYS(178,0,0,0,0,0,0) == pid);
        pause_ms(5);
        CHECK(SYS(129,self,10,0,0,0,0) == 0);
        quit(0);
    }
    // A timer must dispatch the sender while the parent queries its identity.
    for (int i = 0; i < 50000 && !caught; i++)
        CHECK(SYS(172,0,0,0,0,0,0) == self);
    CHECK(caught == 10);
    reap(child);
    CHECK(SYS(172,0,0,0,0,0,0) == self);
    files();
    transfers();
    devices();
#ifdef __riscv
    registers(self);
    sleeps(self, parent);
    accounting(self);
    related(self, parent);
#endif
    SAY("trap checks passed\n");
    quit(0);
}
