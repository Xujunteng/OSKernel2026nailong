// SPDX-License-Identifier: GPL-3.0-only
// Standalone regression for untimed waits sharing a task table with timers.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
enum { WAIT = 0, WAKE = 1, REQUEUE = 3, WAIT_BITS = 9, WAKE_BITS = 10, PRIVATE = 128 };
enum { WORKERS = 6, PASSES = 8 };
static volatile sig_atomic_t received;
static int gate[WORKERS], target;
static void notice(int sig) { received = sig; }
#define CHECK(x) do { if (!(x)) { printf("failed at line %d, errno %d\n", __LINE__, errno); return 1; } } while (0)
static long op(int *p, int cmd, int n, uintptr_t when, int *q, unsigned mask) {
    return syscall(SYS_futex, p, cmd, n, when, q, mask);
}
// A successful move is the synchronization point. No timing or priority
// assumption is needed to conclude that this worker is already blocked.
static int move_waiter(int *from, int *to, int flags) {
    for (int i = 0; i < 100000; ++i) {
        long n = op(from, REQUEUE | flags, 0, 1, to, 0);
        if (n == 1) return 0;
        if (n || sched_yield()) break;
    }
    return -1;
}
static void *worker(void *arg) {
    int *p = arg;
    long rc = op(p, WAIT_BITS | PRIVATE, 0, 0, NULL, 1u << (p - gate));
    if (p == gate) return rc == -1 && errno == EINTR ? arg : NULL;
    return rc == 0 ? arg : NULL;
}
int main(void) {
    struct sigaction action = { .sa_handler = notice };
    sigemptyset(&action.sa_mask);
    CHECK(!sigaction(SIGUSR1, &action, NULL));
    pthread_attr_t attr;
    CHECK(!pthread_attr_init(&attr));
    CHECK(!pthread_attr_setstacksize(&attr, 256 * 1024));
    for (int round = 0; round < PASSES; round++) {
        pthread_t threads[WORKERS];
        received = 0;
        for (int i = 0; i < WORKERS; ++i) {
            CHECK(!pthread_create(&threads[i], &attr, worker, gate + i));
            CHECK(!move_waiter(gate + i, &target, PRIVATE));
        }
        struct timespec ts = { .tv_nsec = 2000000 };
        int timer_word = 0;
        CHECK(op(&timer_word, WAIT | PRIVATE, 0, (uintptr_t)&ts, NULL, 0) == -1 &&
              errno == ETIMEDOUT);
        CHECK(op(&target, WAKE_BITS | PRIVATE, WORKERS, 0, NULL, 1u << 24) == 0);
        CHECK(!pthread_kill(threads[0], SIGUSR1));
        void *result = NULL;
        CHECK(!pthread_join(threads[0], &result) && result == gate && received == SIGUSR1);
        CHECK(op(&target, WAKE_BITS | PRIVATE, 1, 0, NULL, 1u) == 0);
        for (int i = WORKERS - 1; i; --i) {
            CHECK(op(&target, WAKE_BITS | PRIVATE, 1, 0, NULL, 1u << i) == 1);
            CHECK(!pthread_join(threads[i], &result) && result == gate + i);
        }
        CHECK(!op(&target, WAKE | PRIVATE, 1, 0, NULL, 0));
    }
    CHECK(!pthread_attr_destroy(&attr));

    int *shared = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    CHECK(shared != MAP_FAILED);
    for (int send_signal = 0; send_signal < 2; ++send_signal) {
        received = 0;
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            long rc = op(shared, WAIT, 0, 0, NULL, 0);
            _exit(send_signal ? !(rc == -1 && errno == EINTR && received == SIGUSR1) : !!rc);
        }
        CHECK(!move_waiter(shared, shared + 1, 0));
        if (send_signal) CHECK(!kill(child, SIGUSR1));
        else CHECK(op(shared + 1, WAKE, 1, 0, NULL, 0) == 1);
        int status;
        CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && !WEXITSTATUS(status));
    }
    CHECK(!munmap(shared, 4096));
    puts("futex requeue, timed peer, signals, slot reuse and shared waits passed");
    return 0;
}
