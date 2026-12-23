// SPDX-License-Identifier: GPL-3.0-only
// 多代连接共用监听端口，交替显式缓冲区、半关闭、早到数据和未读关闭。
#include "a_wait_guest.h"
enum { DONTWAIT = 0x40, PEEK = 2, NOSIGNAL = 0x4000 };
typedef struct { unsigned short family, port; unsigned ip; unsigned char pad[8]; } Inet;
static Inet local(int port) {
    return (Inet){2, __builtin_bswap16(port), 0x0100007f, {0}};
}
static int stream(void) {
    long fd = SYS(198, 2, 1, 6, 0, 0, 0);
    CHECK(fd >= 0);
    return fd;
}
static void set(int fd, int level, int opt, int v) {
    CHECK(SYS(208, fd, level, opt, &v, sizeof(v), 0) == 0);
}
static int get(int fd, int level, int opt) {
    int v = -1, len = sizeof(v);
    CHECK(SYS(209, fd, level, opt, &v, &len, 0) == 0 && len == sizeof(v));
    return v;
}
static void config(int fd, int n) {
    if (n) {
        set(fd, 1, 7, n);
        set(fd, 1, 8, n);
    }
}
static void drop(int fd) { CHECK(SYS(57, fd, 0, 0, 0, 0, 0) == 0); }
static void send_token(int fd, long v) {
    CHECK(SYS(206, fd, &v, sizeof(v), DONTWAIT | NOSIGNAL, 0, 0) == sizeof(v));
}
static long recv_token(int fd, long *v, int flags) {
    return SYS(207, fd, v, sizeof(*v), DONTWAIT | flags, 0, 0);
}
static void cycle(int port, int fixed, int count) {
    Inet addr = local(port);
    int srv = stream();
    config(srv, fixed);
    CHECK(SYS(200, srv, &addr, sizeof(addr), 0, 0, 0) == 0);
    CHECK(SYS(201, srv, 3, 0, 0, 0, 0) == 0);
    for (int i = 0; i < count; ++i) {
        int c = stream();
        int n = fixed && (i % 11 == 10) ? 6000 : fixed;
        config(c, n);
        set(c, 6, 1, i & 1);
        if (i == 0) {
            Inet src = local(port + 500);
            CHECK(SYS(200, c, &src, sizeof(src), 0, 0, 0) == 0);
        }
        CHECK(SYS(203, c, &addr, sizeof(addr), 0, 0, 0) == 0);
        long token = ((long)port << 32) | (unsigned)i, got = 0;
        if (i & 1) send_token(c, token);
        int r = SYS(202, srv, 0, 0, 0, 0, 0);
        CHECK(r >= 0 && get(c, 6, 1) == (i & 1) && get(r, 6, 1) == 0);
        if (fixed) {
            CHECK(get(c, 1, 7) == 2 * n && get(c, 1, 8) == 2 * n);
            CHECK(get(r, 1, 7) == 2 * fixed && get(r, 1, 8) == 2 * fixed);
        }
        CHECK(recv_token(c, &got, 0) == -11);
        if (!(i & 1)) {
            CHECK(recv_token(r, &got, 0) == -11);
            send_token(c, token);
        }
        CHECK(recv_token(r, &got, PEEK) == sizeof(got) && got == token);
        if (i % 17 == 16) {
            drop(r);
            drop(c);
            continue;
        }
        CHECK(recv_token(r, &got, 0) == sizeof(got) && got == token);
        CHECK(SYS(210, c, 1, 0, 0, 0, 0) == 0);
        CHECK(recv_token(r, &got, 0) == 0);
        send_token(r, ~token);
        CHECK(recv_token(c, &got, 0) == sizeof(got) && got == ~token);
        drop(r);
        CHECK(recv_token(c, &got, 0) == 0);
        drop(c);
        if (i == 0) {
            // 旧端口仍受 TIME_WAIT 保护，低 8 位相同的另一端口可独立绑定。
            int probe = stream();
            Inet old = local(port + 500), other = local(port + 756);
            CHECK(SYS(200, probe, &old, sizeof(old), 0, 0, 0) == -98);
            CHECK(SYS(200, probe, &other, sizeof(other), 0, 0, 0) == 0);
            drop(probe);
        }
    }
    drop(srv);
}
void _start(void) {
    cycle(34320, 14000, 160);
    SAY(ARCH " reconnect fixed buffers passed\n");
    cycle(34321, 0, 32);
    SAY(ARCH " reconnect automatic buffers passed\n");
    cycle(34322, 8000, 32);
    SAY(ARCH " reconnect changed buffers passed\n");
    quit(0);
}
