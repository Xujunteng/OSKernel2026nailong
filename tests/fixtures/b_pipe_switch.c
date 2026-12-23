// SPDX-License-Identifier: GPL-3.0-only
// Independent RV/LA fixture. Exercise address-space changes and scheduling
// with actual, content-checked transfers. No contest image or timing cutoff.
#include "a_wait_guest.h"

#define READ(fd, p, n) SYS(63, fd, p, n, 0, 0, 0)
#define WRITE(fd, p, n) SYS(64, fd, p, n, 0, 0, 0)
#define CLOSE(fd) CHECK(SYS(57, fd, 0, 0, 0, 0, 0) == 0)
#define PIPE(f, flags) CHECK(SYS(59, f, flags, 0, 0, 0, 0) == 0)
#define FORK() SYS(220, 17, 0, 0, 0, 0, 0)
enum { PAGE = 4096, NONBLOCK = 0x800 };
static unsigned char block[PAGE] __attribute__((aligned(PAGE)));
static volatile int caught;
static void handler(int sig) { caught = sig; }

// Both processes use the same virtual addresses. Remap only one side,
// leave the other side warm and check each tag on every round trip.
static void exchange(int seed) {
    int a[2], b[2];
    PIPE(a, 0);
    PIPE(b, 0);
    // A read on an empty pipe may block before touching its buffer.
    // Use always-ready devices to isolate the page access checks.
    i64 zero = SYS(56, -100, "/dev/zero", 0, 0, 0, 0);
    i64 sink = SYS(56, -100, "/dev/null", 1, 0, 0, 0);
    CHECK(zero >= 0 && sink >= 0);
    i64 base = SYS(222, 0, PAGE, 3, 0x22, -1, 0);
    CHECK(base > 0);
    volatile unsigned char *page = (volatile unsigned char *)base;
    page[0] = 0x7a;
    page[PAGE - 1] = 0x8b;
    i64 pid = FORK();
    CHECK(pid >= 0);
    int child = !pid;
    int rx = child ? a[0] : b[0], tx = child ? b[1] : a[1];
    CLOSE(child ? a[1] : a[0]);
    CLOSE(child ? b[0] : b[1]);
    CHECK(page[0] == 0x7a && page[PAGE - 1] == 0x8b);
    unsigned char me = child ? 0x5b : 0x8c;
    page[0] = me;
    for (int i = 0; i < 512; i++) {
        CHECK(page[0] == me && page[PAGE - 1] == 0x8b);
        if ((i & 63) == (child ? 23 : 51)) {
            CHECK(SYS(226, page, PAGE, 1, 0, 0, 0) == 0);
            CHECK(READ(zero, page, 1) == -14);
            CHECK(page[0] == me && page[PAGE - 1] == 0x8b);
            CHECK(SYS(215, page, PAGE, 0, 0, 0, 0) == 0);
            CHECK(WRITE(sink, page, 1) == -14);
            CHECK(SYS(222, page, PAGE, 3, 0x32, -1, 0) == base);
            CHECK(!page[0] && !page[PAGE - 1]);
            page[0] = me;
            page[PAGE - 1] = 0x8b;
        }
        unsigned char x = (unsigned char)(seed + 13 * i);
        if (!child) {
            page[1] = x;
            CHECK(WRITE(tx, page + 1, 1) == 1);
        }
        CHECK(READ(rx, page + 1, 1) == 1);
        CHECK(page[1] == (child ? x : (x ^ 0xa5)));
        if (child) {
            page[1] ^= 0xa5;
            CHECK(WRITE(tx, page + 1, 1) == 1);
        }
    }
    CLOSE(zero);
    CLOSE(sink);
    CLOSE(tx);
    CHECK(READ(rx, page + 1, 1) == 0);
    CLOSE(rx);
    CHECK(page[0] == me && page[PAGE - 1] == 0x8b);
    CHECK(SYS(215, page, PAGE, 0, 0, 0, 0) == 0);
    if (child) quit(0);
    reap(pid);
}

static void flags(void) {
    int f[2];
    PIPE(f, NONBLOCK);
    CHECK(READ(f[0], block, 1) == -11);
    i64 room = SYS(25, f[1], 1032, 0, 0, 0, 0);
    CHECK(room >= PAGE && room % PAGE == 0);
    for (i64 off = 0; off < room; off += PAGE)
        CHECK(WRITE(f[1], block, PAGE) == PAGE);
    CHECK(READ(f[0], block, 1) == 1);
    CHECK(WRITE(f[1], block, PAGE) == -11);
    CLOSE(f[1]);
    i64 got = 0, n;
    while ((n = READ(f[0], block, PAGE)) > 0) got += n;
    CHECK(!n && got == room - 1);
    CLOSE(f[0]);
    PIPE(f, 0);
    i64 ignore[4] = {1};
    CHECK(!SYS(134, 13, ignore, 0, 8, 0, 0));
    CLOSE(f[0]);
    CHECK(WRITE(f[1], block, 1) == -32);
    CLOSE(f[1]);
}

static void interrupt_read(void) {
    int f[2];
    PIPE(f, 0);
    i64 action[4] = {(i64)handler};
    CHECK(!SYS(134, 10, action, 0, 8, 0, 0));
    i64 parent = SYS(172, 0, 0, 0, 0, 0, 0);
    i64 pid = FORK();
    CHECK(pid >= 0);
    if (!pid) {
        CLOSE(f[0]);
        pause_ms(10);
        CHECK(!SYS(129, parent, 10, 0, 0, 0, 0));
        pause_ms(10);
        CHECK(WRITE(f[1], "Q", 1) == 1);
        CLOSE(f[1]);
        quit(0);
    }
    CLOSE(f[1]);
    CHECK(READ(f[0], block, 1) == -4 && caught == 10);
    CHECK(READ(f[0], block, 1) == 1 && block[0] == 'Q');
    CHECK(READ(f[0], block, 1) == 0);
    CLOSE(f[0]);
    reap(pid);
}

// Keep more address spaces live than either resident-root pool can hold.
// Each reader has its own input and a private COW page at the same VA.
// Commands are synchronous so the parent verifies both order and contents.
static void rotate(void) {
    enum { WORKERS = 12, ROUNDS = 8 };
    int cmd[WORKERS][2], reply[2];
    i64 pids[WORKERS];
    PIPE(reply, 0);
    block[0] = 0x5e;
    for (int i = 0; i < WORKERS; i++) {
        PIPE(cmd[i], 0);
        pids[i] = FORK();
        CHECK(pids[i] >= 0);
        if (!pids[i]) {
            CLOSE(cmd[i][1]);
            CLOSE(reply[0]);
            CHECK(block[0] == 0x5e);
            block[0] = i + 1;
            for (int j = 0; j < ROUNDS; j++) {
                CHECK(READ(cmd[i][0], block + 1, 1) == 1);
                CHECK(block[0] == i + 1 && block[1] == j);
                CHECK(WRITE(reply[1], block, 2) == 2);
            }
            // Intentionally leave descriptors open for exit-time cleanup.
            quit(0);
        }
        CLOSE(cmd[i][0]);
    }
    CLOSE(reply[1]);
    for (int j = 0; j < ROUNDS; j++) {
        unsigned char seq = j;
        for (int k = 0; k < WORKERS; k++) {
            int i = (5 * k + j) % WORKERS;
            CHECK(WRITE(cmd[i][1], &seq, 1) == 1);
            CHECK(READ(reply[0], block + 1, 2) == 2);
            CHECK(block[0] == 0x5e && block[1] == i + 1 && block[2] == j);
        }
    }
    for (int i = 0; i < WORKERS; i++) {
        CLOSE(cmd[i][1]);
        reap(pids[i]);
    }
    CHECK(READ(reply[0], block, 1) == 0);
    CLOSE(reply[0]);
}

void _start(void) {
    flags();
    SAY(ARCH " pipe atomicity, nonblocking, EOF and EPIPE passed\n");
    interrupt_read();
    SAY(ARCH " pipe signal and retry passed\n");
    rotate();
    SAY(ARCH " pipe root eviction and cleanup passed\n");
    for (int i = 0; i < 8; i++) exchange(i);
    SAY(ARCH " pipe isolation and remap checks passed\n");
    quit(0);
}
