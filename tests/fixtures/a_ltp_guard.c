// SPDX-License-Identifier: GPL-3.0-only
#include "a_wait_guest.h"

static void handle(int signo) { (void)signo; }

static void job(void) {
#if defined(FORK_BATCH)
    i64 start = now(1);
    for (int i = 1; i <= 180; ++i) {
        i64 worker = SYS(220,17,0,0,0,0,0);
        CHECK(worker >= 0);
        if (!worker) quit(0);
        reap(worker);
        Time ts = split(start + i * 20000000L);
        CHECK(SYS(115,1,1,&ts,0,0,0) == 0);
    }
    SAY(ARCH " workers 180/180\n");
#elif defined(PERIODIC)
    i64 act[5] = {(i64)handle,0,0,0,0};
    CHECK(SYS(134,10,act,0,8,0,0) == 0);
    for (int i = 0; i < 8; ++i) pause_ms(1000);
    SAY(ARCH " sleeps 8/8\n");
#elif defined(SPIN)
    for (;;) asm volatile("" ::: "memory");
#else
#error "select a job"
#endif
    quit(0);
}

void _start(void) {
    i64 start = now(1);
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) job();
    int status = -1;
    CHECK(SYS(260,pid,&status,0,0,0,0) == pid);
#ifdef SPIN
    CHECK(status == 9 && now(1) - start >= 12000000000L);
#else
    CHECK(status == 0);
#endif
    SAY(ARCH " job guard passed\n");
    quit(0);
}
