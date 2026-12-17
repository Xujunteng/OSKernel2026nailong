// SPDX-License-Identifier: GPL-3.0-only
#include "a_wait_guest.h"

// Use a single sleeping task so that unrelated scheduling ticks cannot
// hide an incorrectly programmed one-shot. Check the actual signal time.
static void measure(int clock, int absolute, int rate, int adjust_later) {
    tick(adjust_later ? 10000 : rate);
    int id = -1;
    CHECK(SYS(107,clock,0,&id,0,0,0) == 0);
    i64 child = -1;
    if (adjust_later) {
        child = SYS(220,17,0,0,0,0,0);
        CHECK(child >= 0);
        if (!child) { pause_ms(100); tick(rate); quit(0); }
    }
    i64 start = now(1);
    i64 delay = clock == 0 && absolute ? rate * 100000L : 1000000000L;
    i64 target = delay + (absolute ? now(clock) : 0);
    Time setting[2] = {{0,0}, split(target)};
    CHECK(SYS(110,id,absolute,setting,0,0,0) == 0);
    Time limit = {2,0};
    i64 mask = 1L << 13;
    CHECK(SYS(137,&mask,0,&limit,8,0,0) == 14);
    i64 elapsed = now(1) - start;
    if (absolute) CHECK(now(clock) >= target);
    // A 10% rate error misses this bound. Allow one adjustment at ~100 ms.
    CHECK(elapsed >= 950000000 && elapsed < 1070000000);
    CHECK(SYS(111,id,0,0,0,0,0) == 0);
    if (child > 0) reap(child);
}

void _start(void) {
    i64 mask = 1L << 13;
    CHECK(SYS(135,0,&mask,0,8,0,0) == 0);
    measure(0,1,11000,0);
    measure(0,1,9000,0);
    measure(0,1,11000,1);
    measure(0,1,9000,1);
    measure(0,0,11000,0);
    measure(1,1,9000,0);
    tick(10000);
    SAY(ARCH " POSIX timer rate passed\n");
    quit(0);
}
