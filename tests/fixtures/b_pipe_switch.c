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

// 一个延时等待会同时在事件队列和睡眠队列登记。先等到超时，再用
// 同一个 fd 重新订阅，检查可读事件不会被已撤出的等待者吞掉。
static void wait_read(int fd, int expect_ready) {
    CHECK(fd >= 0 && fd < 64);
    unsigned long set = 1UL << fd;
    Time limit = {0, 1000000};
    CHECK(SYS(72, fd + 1, &set, 0, 0, expect_ready ? 0 : &limit, 0) == expect_ready);
    CHECK(set == (expect_ready ? 1UL << fd : 0UL));
}

#ifdef __riscv
static void shared_rebind(void) {
    int first[2], second[2], ready[2];
    PIPE(first, 0);
    PIPE(second, 0);
    PIPE(ready, 0);
    // CLONE_FILES。子进程阻塞后，父进程把同一 fd 换到另一条管道。
    i64 pid = SYS(220, 0x400 | 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        wait_read(first[0], 0);
        CHECK(WRITE(ready[1], "r", 1) == 1);
        CHECK(READ(first[0], block, 1) == 1 && block[0] == 'B');
        quit(0);
    }
    CHECK(READ(ready[0], block, 1) == 1 && block[0] == 'r');
    CHECK(SYS(24, second[0], first[0], 0, 0, 0, 0) == first[0]);
    CHECK(WRITE(second[1], "B", 1) == 1);
    reap(pid);
    CLOSE(first[0]);
    CLOSE(first[1]);
    CLOSE(second[0]);
    CLOSE(second[1]);
    CLOSE(ready[0]);
    CLOSE(ready[1]);
}

// fork 后由两个私有 fd 表同时等待同一读队列。一次写入应使两人
// 都有机会取到各自的字节，不能只唤醒其中一人。
static void shared_queue(void) {
    int line[2], ready[2], reply[2];
    i64 pids[2];
    PIPE(line, 0);
    PIPE(ready, 0);
    PIPE(reply, 0);
    for (int i = 0; i < 2; i++) {
        pids[i] = FORK();
        CHECK(pids[i] >= 0);
        if (!pids[i]) {
            CHECK(WRITE(ready[1], "r", 1) == 1);
            CHECK(READ(line[0], block, 1) == 1);
            CHECK(WRITE(reply[1], block, 1) == 1);
            quit(0);
        }
    }
    for (int i = 0; i < 2; i++) CHECK(READ(ready[0], block, 1) == 1);
    CHECK(WRITE(line[1], "xy", 2) == 2);
    for (int i = 0; i < 2; i++) CHECK(READ(reply[0], block + i, 1) == 1);
    CHECK((block[0] == 'x' && block[1] == 'y') || (block[0] == 'y' && block[1] == 'x'));
    for (int i = 0; i < 2; i++) {
        reap(pids[i]);
        CLOSE(line[i]);
        CLOSE(ready[i]);
        CLOSE(reply[i]);
    }
}
#endif


// Each reader has its own input and a private COW page at the same VA.
// Commands are synchronous so the parent verifies both order and contents.
static void rotate(int workers, int mixed) {
    enum { CAPACITY = 37, ROUNDS = 8 };
    int cmd[CAPACITY][2], reply[2];
    i64 pids[CAPACITY];
    CHECK(workers > 0 && workers <= CAPACITY);
    PIPE(reply, 0);
    block[0] = 0x5e;
    for (int i = 0; i < workers; i++) {
        PIPE(cmd[i], 0);
        pids[i] = FORK();
        CHECK(pids[i] >= 0);
        if (!pids[i]) {
            CLOSE(cmd[i][1]);
            CLOSE(reply[0]);
            CHECK(block[0] == 0x5e);
            block[0] = i + 1;
            for (int j = 0; j < ROUNDS; j++) {
                if (mixed && ((i + j) & 1)) wait_read(cmd[i][0], 1);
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
        for (int k = 0; k < workers; k++) {
            int i = (5 * k + j) % workers;
            CHECK(WRITE(cmd[i][1], &seq, 1) == 1);
            CHECK(READ(reply[0], block + 1, 2) == 2);
            CHECK(block[0] == 0x5e && block[1] == i + 1 && block[2] == j);
        }
    }
    for (int i = 0; i < workers; i++) {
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
    rotate(12, 0);
#ifdef __riscv
    // 先超过 32 个临时根，再以新进程和同一虚拟地址重用槽位。
    rotate(37, 1);
    rotate(7, 1);
    shared_rebind();
    shared_queue();
    SAY(ARCH " pipe mixed readers, shared fds and timeout passed\n");
#endif
    SAY(ARCH " pipe root eviction and cleanup passed\n");
    for (int i = 0; i < 8; i++) exchange(i);
    SAY(ARCH " pipe isolation and remap checks passed\n");
    quit(0);
}
