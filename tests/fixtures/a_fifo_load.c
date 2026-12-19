// SPDX-License-Identifier: GPL-3.0-only
// Counter-based FIFO waits on an idle hart, then with CPU-bound peers.
// A wake is checked against the requested time, never a host latency target.
#include "a_wait_guest.h"

enum { NORMAL = 2, FIFO = 8, SAMPLES = 96 };
struct shared {
    volatile i64 start;
    volatile int stop;
    volatile unsigned long progress[NORMAL];
    volatile int armed[FIFO], samples[FIFO];
};

static void policy(int priority) {
    CHECK(!SYS(119, 0, priority != 0, &priority, 0, 0, 0));
}

static void until(i64 target) {
    Time t = split(target);
    CHECK(!SYS(115, 1, 1, &t, 0, 0, 0));
    CHECK(now(1) >= target);
}

static void worker(struct shared *state, int id) {
    policy(60);
    state->armed[id] = 1;
    while (!state->start) pause_ms(1);
    i64 next = state->start;
    for (int k = 0; k < SAMPLES; k++) {
        next += 1000000 + 500000 * id;
        until(next);
        state->samples[id]++;
    }
    quit(0);
}

void _start(void) {
    policy(60);
    for (int i = 0; i < 64; i++) until(now(1) + 500000);
    policy(0);

    i64 base = SYS(222, 0, 4096, 3, 0x21, -1, 0);
    CHECK(base > 0);
    struct shared *state = (struct shared *)base;
    i64 child[NORMAL + FIFO];
    for (int i = 0; i < NORMAL + FIFO; i++) {
        child[i] = SYS(220, 17, 0, 0, 0, 0, 0);
        CHECK(child[i] >= 0);
        if (!child[i]) {
            if (i >= NORMAL) worker(state, i - NORMAL);
            // No yields, sleeping or blocking syscalls in the load.
            while (!state->stop) state->progress[i]++;
            quit(0);
        }
    }
    for (int i = 0; i < FIFO; i++)
        while (!state->armed[i]) pause_ms(1);
    unsigned long before[NORMAL];
    for (int i = 0; i < NORMAL; i++) before[i] = state->progress[i];
    state->start = now(1) + 2000000;
    for (int i = 0; i < FIFO; i++) {
        reap(child[NORMAL+i]);
        CHECK(state->samples[i] == SAMPLES);
    }
    state->stop = 1;
    for (int i = 0; i < NORMAL; i++) {
        reap(child[i]);
        CHECK(state->progress[i] != before[i]);
    }
    CHECK(!SYS(215, state, 4096, 0, 0, 0, 0));
    SAY(ARCH " FIFO checks passed\n");
    quit(0);
}
