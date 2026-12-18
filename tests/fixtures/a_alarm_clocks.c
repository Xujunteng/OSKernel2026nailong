// SPDX-License-Identifier: GPL-3.0-only
// Real syscall paths on a disposable image. All elapsed times use CLOCK_MONOTONIC.
#include "a_wait_guest.h"

static void tai_offset(int seconds) {
    volatile i64 tx[26];
    for (int i = 0; i < 26; i++) tx[i] = 0;
    tx[0] = 0x80; // ADJ_TAI
    tx[6] = seconds;
    CHECK(SYS(171,tx,0,0,0,0,0) >= 0 && tx[20] == seconds);
}

static void wait_alarm(void) {
    i64 mask = 1L << 13;
    Time limit = {1,0};
    CHECK(SYS(137,&mask,0,&limit,8,0,0) == 14);
}

static void check_clock(int clock) {
    Time res;
    CHECK(SYS(114,clock,&res,0,0,0,0) == 0 && !res.sec && res.ns > 0);
    int id = -1;
    CHECK(SYS(107,clock,0,&id,0,0,0) == 0 && id >= 0);
    for (int absolute = 0; absolute <= 1; absolute++) {
        i64 target = now(clock) + 20000000;
        Time req = split(absolute ? target : 20000000);
        CHECK(SYS(115,clock,absolute,&req,0,0,0) == 0);
        CHECK(now(clock) >= target);
        target = now(clock) + 20000000;
        Time arm[2] = {{0,0}, split(absolute ? target : 20000000)};
        CHECK(SYS(110,id,absolute,arm,0,0,0) == 0);
        wait_alarm();
        CHECK(now(clock) >= target);
        Time state[2];
        CHECK(SYS(108,id,state,0,0,0,0) == 0);
        CHECK(!state[1].sec && !state[1].ns);
    }
    CHECK(SYS(111,id,0,0,0,0,0) == 0);
}

static void check_tai_step(void) {
    int id = -1;
    CHECK(SYS(107,11,0,&id,0,0,0) == 0);
    Time arm[2] = {{0,0}, split(now(11) + 3000000000L)};
    CHECK(SYS(110,id,1,arm,0,0,0) == 0);
    tai_offset(42);
    wait_alarm(); // 3 s TAI deadline must be due after a 5 s step.
    CHECK(SYS(111,id,0,0,0,0,0) == 0);
    Time req = split(now(11) + 3000000000L);
    i64 start = now(1);
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) { pause_ms(50); tai_offset(47); quit(0); }
    CHECK(SYS(115,11,1,&req,0,0,0) == 0);
    CHECK(now(1)-start < 1000000000L);
    reap(pid);
}

static void check_permissions(void) {
    unsigned header[2] = {0x20080522,0}, caps[6];
    CHECK(SYS(90,header,caps,0,0,0,0) == 0);
    CHECK((caps[3] & 8) && (caps[4] & 8)); // CAP_WAKE_ALARM = 35
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        header[0] = 0x19980330; // V1 supplies only the low capability word
        CHECK(SYS(91,header,caps,0,0,0,0) == 0);
        header[0] = 0x20071026; // V2 must report the missing high word
        CHECK(SYS(90,header,caps,0,0,0,0) == 0);
        CHECK(!caps[3] && !caps[4] && !caps[5]);
        quit(0);
    }
    reap(child);
    CHECK(SYS(167,23,35,0,0,0,0) == 1);
    caps[3] &= ~8u;
    CHECK(SYS(91,header,caps,0,0,0,0) == 0);
    for (int clock = 8; clock <= 9; clock++) {
        int id = -1;
        Time req = {0,1000};
        CHECK(now(clock) > 0);
        CHECK(SYS(107,clock,0,&id,0,0,0) == -1 && id == -1);
        CHECK(SYS(115,clock,0,&req,0,0,0) == -1);
    }
    int id = -1;
    CHECK(SYS(107,11,0,&id,0,0,0) == 0);
    CHECK(SYS(111,id,0,0,0,0,0) == 0);
    caps[3] |= 8;
    CHECK(SYS(91,header,caps,0,0,0,0) == 0);
    CHECK(SYS(107,8,0,&id,0,0,0) == 0);
    CHECK(SYS(111,id,0,0,0,0,0) == 0);
    caps[3] &= ~8u;
    caps[4] &= ~8u;
    CHECK(SYS(91,header,caps,0,0,0,0) == 0);
    caps[3] |= 8;
    caps[4] |= 8;
    CHECK(SYS(91,header,caps,0,0,0,0) == -1);
}

void _start(void) {
    i64 mask = 1L << 13;
    CHECK(SYS(135,0,&mask,0,8,0,0) == 0);
    tai_offset(37);
    check_clock(8);
    check_clock(9);
    check_clock(11);
    check_tai_step();
    check_permissions();
    SAY(ARCH " alarm clocks and TAI passed\n");
    quit(0);
}
