// SPDX-License-Identifier: GPL-3.0-only
// Exercise the regular and resident syscall paths on the same accepted pair.
#include "a_wait_guest.h"
enum { PAGE = 4096, DONTWAIT = 0x40, PEEK = 2, NOSIGNAL = 0x4000 };
typedef struct { unsigned short family, port; unsigned ip; unsigned char pad[8]; } Inet;
static const Inet addr = {2, __builtin_bswap16(33251), 0x0100007f, {0}};
static long stream(void) {
    long fd = SYS(198, 2, 1, 6, 0, 0, 0);
    CHECK(fd >= 0);
    return fd;
}
static long put(int fd, const unsigned char *p, int n) {
    return SYS(206, fd, p, n, DONTWAIT | NOSIGNAL, 0, 0);
}
static long get(int fd, unsigned char *p, int n, int flags) {
    return SYS(207, fd, p, n, flags | DONTWAIT, 0, 0);
}
static void same(const unsigned char *p, const unsigned char *q, int n) {
    for (int i = 0; i < n; ++i) CHECK(p[i] == q[i]);
}
void _start(void) {
    long listener = stream(), tx = stream();
    CHECK(SYS(200, listener, &addr, 16, 0, 0, 0) == 0);
    CHECK(SYS(201, listener, 8, 0, 0, 0, 0) == 0);
    CHECK(SYS(203, tx, &addr, 16, 0, 0, 0) == 0);
    long rx = SYS(202, listener, 0, 0, 0, 0, 0);
    CHECK(rx >= 0);
    long area = SYS(222, 0, 4 * PAGE, 3, 0x22, -1, 0);
    CHECK(area > 0);
    unsigned char *src = (unsigned char *)area + PAGE - 13;
    unsigned char *dst = (unsigned char *)area + 3 * PAGE - 31;
    for (int i = 0; i < PAGE; ++i) {
        src[i] = (unsigned char)(37 * i + (i >> 8));
        dst[i] = 0;
    }
    CHECK(get(rx, dst, 1, 0) == -11);
    CHECK(SYS(226, area + PAGE, PAGE, 0, 0, 0, 0) == 0);
    CHECK(put(tx, src, 64) == -14);
    CHECK(get(rx, dst, 1, 0) == -11);
    CHECK(SYS(226, area + PAGE, PAGE, 3, 0, 0, 0) == 0);
    CHECK(put(tx, src, 64) == 64);
    CHECK(SYS(226, area + 3 * PAGE, PAGE, 1, 0, 0, 0) == 0);
    CHECK(get(rx, dst, 64, 0) == -14);
    CHECK(SYS(226, area + 3 * PAGE, PAGE, 3, 0, 0, 0) == 0);
    CHECK(get(rx, dst, 64, PEEK) == 64);
    same(src, dst, 64);
    CHECK(get(rx, dst, 64, 0) == 64);
    SAY(ARCH " stream fault and retry passed\n");
    const int lengths[] = {1, 7, 13, 14, 31, 32, 63, 64, 65, 511, 512, 1023, 1024, 4095, 4096};
    for (unsigned k = 0; k < sizeof(lengths) / sizeof(*lengths); ++k) {
        int n = lengths[k];
        dst[-1] = 0x55;
        dst[n] = 0x66;
        src[0] = (unsigned char)k;
        CHECK(put(tx, src, n) == n);
        CHECK(get(rx, dst, n, PEEK) == n);
        same(src, dst, n);
        int head = (n + 1) / 2;
        CHECK(get(rx, dst, head, 0) == head);
        if (head < n) CHECK(get(rx, dst + head, n - head, 0) == n - head);
        same(src, dst, n);
        CHECK(dst[-1] == 0x55 && dst[n] == 0x66);
        CHECK(get(rx, dst, 1, 0) == -11);
    }
    SAY(ARCH " stream boundaries and peek passed\n");
    // Force a full queue, release an odd prefix and publish a short write.
    long total = 0, rc;
    while ((rc = put(tx, src, PAGE)) > 0) {
        CHECK(rc <= PAGE);
        total += rc;
        CHECK(total < 2048 * PAGE);
        if (rc != PAGE) break;
    }
    CHECK(total > PAGE && put(tx, src, 1) == -11);
    CHECK(get(rx, dst, 37, 0) == 37);
    same(src, dst, 37);
    CHECK(put(tx, src, 128) == 37);
    CHECK(put(tx, src, 1) == -11);
    CHECK(SYS(210, tx, 1, 0, 0, 0, 0) == 0);
    CHECK(put(tx, src, 1) == -32);
    long nread = 0;
    while ((rc = get(rx, dst, PAGE, 0)) > 0) {
        CHECK(rc <= PAGE && nread + rc <= total);
        for (int i = 0; i < rc; ++i) {
            long at = nread + i + 37;
            long want = at < total ? at % PAGE : at - total;
            CHECK(dst[i] == src[want]);
        }
        nread += rc;
    }
    CHECK(rc == 0 && nread == total);
    CHECK(put(rx, src, 65) == 65);
    CHECK(get(tx, dst, 65, 0) == 65);
    same(src, dst, 65);
    CHECK(SYS(215, area, 4 * PAGE, 0, 0, 0, 0) == 0);
    CHECK(SYS(57, tx, 0, 0, 0, 0, 0) == 0);
    CHECK(SYS(57, rx, 0, 0, 0, 0, 0) == 0);
    CHECK(SYS(57, listener, 0, 0, 0, 0, 0) == 0);
    SAY(ARCH " stream pressure, EOF and half-close passed\n");
    quit(0);
}
