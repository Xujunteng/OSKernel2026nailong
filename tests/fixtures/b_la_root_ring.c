// SPDX-License-Identifier: GPL-3.0-only
// 独立合成盘。串联多个匿名管道检查不同地址空间中的同一虚拟地址。
// 依次覆盖可驻留、跨页表容量且管道编号低位冲突、退出后重用槽位。
#include "a_wait_guest.h"

#define PIPE(f) CHECK(SYS(59, f, 0, 0, 0, 0, 0) == 0)
#define CLOSE(fd) CHECK(SYS(57, fd, 0, 0, 0, 0, 0) == 0)
#define READ(fd, p, n) SYS(63, fd, p, n, 0, 0, 0)
#define WRITE(fd, p, n) SYS(64, fd, p, n, 0, 0, 0)
enum { PAGE = 4096, MAX_PEERS = 67, TURNS = 16 };
static unsigned char packet[4];

static void worker(int index, int epoch, int rx, int tx, volatile unsigned char *page) {
    unsigned char tag = index + 1;
    CHECK(page[0] == 0x5a && page[PAGE - 1] == epoch);
    page[0] = tag;
    // 写端经 dup3 变成另一个 fd，仍然必须唤醒等待原队列的进程。
    CHECK(SYS(24, tx, 41, 0, 0, 0, 0) == 41);
    CLOSE(tx);
    for (int round = 0; round < TURNS; round++) {
        CHECK(READ(rx, packet, sizeof(packet)) == sizeof(packet));
        CHECK(packet[0] == epoch && packet[1] == round && packet[2] == index);
        CHECK(packet[3] == (unsigned char)(epoch + round + index));
        CHECK(page[0] == tag && page[PAGE - 1] == epoch);
        if (round == index % TURNS) {
            CHECK(SYS(226, page, PAGE, 1, 0, 0, 0) == 0);
            i64 zero = SYS(56, -100, "/dev/zero", 0, 0, 0, 0);
            CHECK(zero >= 0 && READ(zero, page, 1) == -14 && page[0] == tag);
            CLOSE(zero);
            CHECK(SYS(215, page, PAGE, 0, 0, 0, 0) == 0);
            CHECK(SYS(222, page, PAGE, 3, 0x32, -1, 0) == (i64)page);
            CHECK(page[0] == 0 && page[PAGE - 1] == 0);
            page[0] = tag;
            page[PAGE - 1] = epoch;
        }
        packet[2]++;
        packet[3]++;
        CHECK(WRITE(41, packet, sizeof(packet)) == sizeof(packet));
    }
    CHECK(READ(rx, packet, 1) == 0);
    CLOSE(41);
    quit(0);
}

static void ring(int count, int epoch) {
    i64 ids[MAX_PEERS];
    i64 addr = SYS(222, 0, PAGE, 3, 0x22, -1, 0);
    CHECK(addr > 0 && count <= MAX_PEERS);
    volatile unsigned char *page = (volatile unsigned char *)addr;
    page[0] = 0x5a;
    page[PAGE - 1] = epoch;
    int first[2], link[2];
    PIPE(first);
    int rx = first[0], tx = first[1];
    for (int i = 0; i < count; i++) {
        PIPE(link);
        ids[i] = SYS(220, 17, 0, 0, 0, 0, 0);
        CHECK(ids[i] >= 0);
        if (!ids[i]) {
            CLOSE(tx);
            CLOSE(link[0]);
            worker(i, epoch, rx, link[1], page);
        }
        CLOSE(rx);
        CLOSE(link[1]);
        rx = link[0];
    }
    for (int round = 0; round < TURNS; round++) {
        packet[0] = epoch;
        packet[1] = round;
        packet[2] = 0;
        packet[3] = epoch + round;
        CHECK(WRITE(tx, packet, sizeof(packet)) == sizeof(packet));
        if (round % 2 == 0) {
            CHECK(rx >= 0 && rx < 63);
            i64 bit = 1L << rx;
            Time limit = {5, 0};
            CHECK(SYS(72, rx + 1, &bit, 0, 0, &limit, 0) == 1 && bit == (1L << rx));
        }
        CHECK(READ(rx, packet, sizeof(packet)) == sizeof(packet));
        CHECK(packet[0] == epoch && packet[1] == round && packet[2] == count);
        CHECK(packet[3] == (unsigned char)(epoch + round + count));
        CHECK(page[0] == 0x5a && page[PAGE - 1] == epoch);
    }
    CLOSE(tx);
    CHECK(READ(rx, packet, 1) == 0);
    CLOSE(rx);
    for (int i = 0; i < count; i++) reap(ids[i]);
    CHECK(SYS(215, page, PAGE, 0, 0, 0, 0) == 0);
}

void _start(void) {
    ring(31, 11);
    SAY("LA ring: 31 private mappings passed\n");
    ring(67, 22);
    SAY("LA ring: 67 peers and eviction passed\n");
    ring(31, 33);
    SAY("LA ring: fd and process slot reuse passed\n");
    quit(0);
}
