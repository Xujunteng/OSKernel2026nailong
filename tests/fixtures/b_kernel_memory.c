// SPDX-License-Identifier: GPL-3.0-only
// 直接调用从待验收内核提取的叶函数，缓冲区两侧使用不可访问的页。
#include "a_wait_guest.h"
enum { PAGE = 4096 };
typedef unsigned char Byte;
extern void *target_fill(void *, int, unsigned long);
static const int values[] = {0, -1, 0x100, 0x123456a5, -128};
static const int sizes[] = {511, 512, 513, 1023, 1024, 1025,
                            4095, 4096, 4097, 8191, 8192, 8193};
static void one(Byte *dst, int n, int value, int left, int right) {
    Byte sentinel = (Byte)(value ^ 0x5a);
    volatile Byte *p = dst;
    for (int i = -left; i < n + right; ++i) p[i] = sentinel;
    CHECK(target_fill(dst, value, n) == dst);
    for (int i = -left; i < 0; ++i) CHECK(p[i] == sentinel);
    for (int i = 0; i < n; ++i) CHECK(p[i] == (Byte)value);
    for (int i = n; i < n + right; ++i) CHECK(p[i] == sentinel);
}
#ifdef __riscv
enum { ALIGNMENTS = 8 };
#else
enum { ALIGNMENTS = 16 };
#endif
extern void *target_copy(void *, const void *, unsigned long);
static void copy_case(Byte *dst, const Byte *src, int n, int left, int right) {
    volatile Byte *d = dst;
    for (int i = -left; i < n + right; ++i) d[i] = 0x36;
    CHECK(target_copy(dst, src, n) == dst);
    for (int i = -left; i < 0; ++i) CHECK(d[i] == 0x36);
    for (int i = 0; i < n; ++i) CHECK(d[i] == src[i]);
    for (int i = n; i < n + right; ++i) CHECK(d[i] == 0x36);
}
static void copies(Byte *start, Byte *end) {
    long area = SYS(222, 0, 5 * PAGE, 3, 0x22, -1, 0);
    CHECK(area > 0);
    CHECK(SYS(226, area, PAGE, 0, 0, 0, 0) == 0);
    CHECK(SYS(226, area + 4 * PAGE, PAGE, 0, 0, 0, 0) == 0);
    Byte *src = (Byte *)area + PAGE, *limit = src + 3 * PAGE;
    for (int i = 0; i < 3 * PAGE; ++i) src[i] = (Byte)((i * 37) ^ (i >> 4) ^ 0xa5);
    CHECK(SYS(226, src, 3 * PAGE, 1, 0, 0, 0) == 0);
    int total = 0;
    for (int k = 0; k < 270; ++k) {
        int n = k < 258 ? k : sizes[k - 258];
        for (int i = 0; i < ALIGNMENTS; ++i) {
            for (int j = 0; j < ALIGNMENTS; ++j) {
                copy_case(start + 32 + i, src + 32 + j, n, 32, 32);
                ++total;
            }
            // 让源或目标恰好贴着保护页，另一侧遍历所有对齐余数。
            copy_case(start, src + 32 + i, n, 0, 32);
            copy_case(end - n, src + 32 + i, n, 32, 0);
            copy_case(start + 32 + i, src, n, 32, 32);
            copy_case(start + 32 + i, limit - n, n, 32, 32);
            total += 4;
        }
    }
#ifdef __riscv
    CHECK(total == 25920);
#else
    CHECK(total == 86400);
#endif
    CHECK(SYS(215, area, 5 * PAGE, 0, 0, 0, 0) == 0);
#ifdef __riscv
    SAY(ARCH " kernel copy 25920 bounds and return values passed\n");
#else
    SAY(ARCH " kernel copy 86400 bounds and return values passed\n");
#endif
}
void _start(void) {
    long area = SYS(222, 0, 5 * PAGE, 3, 0x22, -1, 0);
    CHECK(area > 0);
    CHECK(SYS(226, area, PAGE, 0, 0, 0, 0) == 0);
    CHECK(SYS(226, area + 4 * PAGE, PAGE, 0, 0, 0, 0) == 0);
    Byte *start = (Byte *)area + PAGE, *end = start + 3 * PAGE;
    int total = 0;
    for (int k = 0; k < 270; ++k) {
        int n = k < 258 ? k : sizes[k - 258];
        for (int vi = 0; vi < 5; ++vi) {
            int v = values[vi];
            for (int i = 0; i < 8; ++i) {
                one(start + 32 + i, n, v, 32, 32);
                ++total;
            }
            one(start, n, v, 0, 32);
            one(end - n, n, v, 32, 0);
            total += 2;
        }
    }
    CHECK(total == 13500);
#ifndef __riscv
    // 原填充覆盖余数 0..7 和两侧保护页。补齐 8..15，包含按字对齐但向量错位的目标。
    int extra = 0;
    for (int k = 0; k < 270; ++k) {
        int n = k < 258 ? k : sizes[k - 258];
        for (int vi = 0; vi < 5; ++vi) {
            for (int i = 8; i < ALIGNMENTS; ++i) {
                one(start + 32 + i, n, values[vi], 32, 32);
                ++extra;
            }
        }
    }
    CHECK(extra == 10800);
    SAY(ARCH " kernel fill 10800 additional alignments passed\n");
#endif
    copies(start, end);
    CHECK(SYS(215, area, 5 * PAGE, 0, 0, 0, 0) == 0);
    SAY(ARCH " kernel fill 13500 bounds and return values passed\n");
    quit(0);
}
