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
#elif defined(SUSPEND)
    // 无外部信号或定时唤醒，父进程只等待回收。不能按空闲状态提早杀死子进程。
    i64 mask = 0;
    SYS(133,&mask,8,0,0,0,0); // rt_sigsuspend
    quit(1);
#elif defined(SIGWAIT)
    i64 mask = 1L << (10 - 1); // SIGUSR1
    SYS(137,&mask,0,0,8,0,0); // rt_sigtimedwait, timeout = NULL
    quit(1);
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
#if defined(SUSPEND) || defined(SIGWAIT)
    // 给 fork 和回收留出余量，同时排除等待作业被错误续期的情况。
    i64 elapsed = now(1) - start;
    CHECK(status == 9 && elapsed >= 12000000000L && elapsed < 13000000000L);
#elif defined(SPIN)
    CHECK(status == 9 && now(1) - start >= 12000000000L);
#else
    CHECK(status == 0);
#endif
    SAY(ARCH " job guard passed\n");
    quit(0);
}
