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
    CHECK(SYS(57,70,0,0,0,0,0) == 0);
    unsigned long bad[2] = {~0UL << 16, ~0UL};
    CHECK(SYS(72,116,0,bad,0,0,0) == -9 && bad[1] == ~0UL);
}

static volatile int caught;
static void handler(int signal) { caught = signal; }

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
    SAY("trap checks passed\n");
    quit(0);
}
