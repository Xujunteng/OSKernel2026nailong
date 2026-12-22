// SPDX-License-Identifier: GPL-3.0-only
// Healthy LS7A only. The platform query probe also permits coarse fallback.
#include "a_wait_guest.h"

#define NS 1000000000L

static void step_wall(i64 shift) {
    i64 start = now(1);
    i64 target = now(0) + shift;
    Time ts = split(target);
    CHECK(SYS(112,0,&ts,0,0,0,0) == 0); // clock_settime(CLOCK_REALTIME)
    i64 wall = now(0);
    i64 elapsed = now(1) - start;
    CHECK(elapsed >= 0 && elapsed < 10 * NS);
    CHECK(wall >= target && wall - target <= elapsed + 10000000L);
}

void _start(void) {
    Time res, tv;
    CHECK(SYS(114,0,&res,0,0,0,0) == 0);
    CHECK(res.sec == 0 && res.ns == 30518);
    i64 first = now(0), last = first, previous_us = 0;
    int fractional = 0;
    for (int i = 0; i < 512; ++i) {
        i64 wall = now(0);
        CHECK(wall >= last);
        last = wall;
        CHECK(SYS(169,&tv,0,0,0,0,0) == 0);
        CHECK(tv.ns >= 0 && tv.ns < 1000000); // timeval uses microseconds
        fractional |= tv.ns != 0;
        i64 us = tv.sec * 1000000 + tv.ns;
        CHECK(us >= previous_us);
        previous_us = us;
    }
    CHECK(fractional && last > first);
    pause_ms(1050);
    CHECK(now(0) / NS > last / NS);
    step_wall(60 * NS);
    step_wall(-60 * NS);
    SAY("LA RTC subsecond, rollover and wall steps passed\n");
    quit(0);
}
