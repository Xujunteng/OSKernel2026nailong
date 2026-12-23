// SPDX-License-Identifier: GPL-3.0-only
// 独立小盘上的真实系统调用。验证重叠的新旧参数、短结构及错误时的状态。
#include "a_wait_guest.h"

enum { PAGE = 4096, RESTART = 0x10000000, RESTORER = 0x04000000 };
typedef unsigned long U;
typedef struct { U handler, flags, third, last; } Act;
static const U mask = (1ul << 8) | (1ul << 18) | 4ul;  // SIGKILL 和 SIGSTOP 不可屏蔽。

static long apply(int sig, const void *in, void *out) {
    return SYS(134, sig, in, out, 8, 0, 0);
}

static long change_mask(int how, const void *in, void *out) {
    return SYS(135, how, in, out, 8, 0, 0);
}

static void marker(void) {}

static void matches(U handler, U flags, U third, U last) {
    Act b = {0, 0, 0, 0xaabb};
    CHECK(apply(10, 0, &b) == 0);
    CHECK(b.handler == handler && b.flags == flags && b.third == third && b.last == last);
}

static void check_actions(long area) {
    const U h = (U)&marker;
    Act a = {h, RESTART, mask, 0xbbaa};
    CHECK(apply(10, &a, 0) == 0);
    matches(h, RESTART, 4, 0xaabb);
    for (int i = 0; i < 256; i++) {
        Act inout = {h, 0, 8, 0xbeef};
        CHECK(apply(10, &inout, &inout) == 0);
        CHECK(inout.handler == h && inout.flags == RESTART);
        CHECK(inout.third == 4 && inout.last == 0xbeef);
        matches(h, 0, 8, 0xaabb);
        U pair[5] = {h, RESTART, mask, 0, 0x1122};
        CHECK(apply(10, pair, pair + 1) == 0);
        CHECK(pair[0] == h && pair[1] == h && !pair[2] && pair[3] == 8 && pair[4] == 0x1122);
    }
    matches(h, RESTART, 4, 0xaabb);
    SAY(ARCH " action alias passed\n");

    // 第一、二页可读写，第三页不可访问。普通动作只需要 24 字节。
    U *edge = (U *)(area + PAGE - 8);
    edge[0] = h;
    edge[1] = 0;
    edge[2] = 16;
    CHECK(apply(10, edge, 0) == 0);
    matches(h, 0, 16, 0xaabb);
    CHECK(SYS(226, area + 2 * PAGE, PAGE, 0, 0, 0, 0) == 0);
    void *short_buf = (void *)(area + 2 * PAGE - 16);
    CHECK(apply(10, short_buf, 0) == -14);
    CHECK(apply(10, &a, short_buf) == -14);
    matches(h, 0, 16, 0xaabb);
    U *fits = (U *)(area + 2 * PAGE - 24);
    fits[0] = h;
    fits[1] = RESTART;
    fits[2] = mask;
    CHECK(apply(10, fits, 0) == 0);
    matches(h, RESTART, 4, 0xaabb);
    CHECK(SYS(226, area, PAGE, 1, 0, 0, 0) == 0);
    Act change = {0, 0, 0, 0};
    CHECK(apply(10, &change, (void *)area) == -14);
    matches(h, RESTART, 4, 0xaabb);
    SAY(ARCH " action boundary passed\n");

    CHECK(SYS(134, 10, &change, 0, 7, 0, 0) == -22);
    CHECK(apply(9, &a, 0) == -22 && apply(19, &a, 0) == -22);
    CHECK(apply(65, &a, 0) == -22 && apply(0, &a, 0) == -22);
#ifdef __riscv
    Act x = {h, RESTORER, h, mask};
    CHECK(apply(10, &x, 0) == 0);
    matches(h, RESTORER, h, 4);
    CHECK(apply(10, &a, 0) == 0);
    matches(h, RESTART, 4, 0xaabb);
#endif
    CHECK(apply(10, &change, 0) == 0);
    matches(0, 0, 0, 0xaabb);
    SAY(ARCH " action abi passed\n");
}

static void check_masks(long area) {
    U orig = 0, zero = 0, seen = 0;
    CHECK(change_mask(2, &zero, &orig) == 0);
    for (int i = 0; i < 256; i++) {
        U value = mask, add = 8, sub = 4;
        CHECK(change_mask(2, &value, &value) == 0 && value == 0);
        CHECK(change_mask(0, &add, &seen) == 0 && seen == 4);
        CHECK(change_mask(1, &sub, &seen) == 0 && seen == 12);
        CHECK(change_mask(0, 0, &seen) == 0 && seen == 8);
        CHECK(change_mask(2, &zero, 0) == 0);
    }
    CHECK(change_mask(42, &mask, 0) == -22);
    CHECK(SYS(135, 2, &mask, 0, 7, 0, 0) == -22);
    CHECK(change_mask(2, &mask, (void *)area) == -14);
    CHECK(change_mask(2, (void *)(area + 2 * PAGE - 4), 0) == -14);
    CHECK(change_mask(1, 0, &seen) == 0 && seen == 0);

    // 恢复第一页的可写权限，再用跨页且首尾相同的屏蔽字验证回退。
    CHECK(SYS(226, area, PAGE, 3, 0, 0, 0) == 0);
    unsigned char *p = (unsigned char *)(area + PAGE - 3);
    for (int i = 0; i < 8; i++) p[i] = i == 0 ? 4 : 0;
    CHECK(change_mask(2, p, p) == 0);
    for (int i = 0; i < 8; i++) CHECK(p[i] == 0);
    CHECK(change_mask(2, &orig, &seen) == 0 && seen == 4);
    SAY(ARCH " action mask passed\n");
}

void _start(void) {
    long area = SYS(222, 0, 3 * PAGE, 3, 0x22, -1, 0);
    CHECK(area > 0);
    check_actions(area);
    check_masks(area);
    quit(0);
}
