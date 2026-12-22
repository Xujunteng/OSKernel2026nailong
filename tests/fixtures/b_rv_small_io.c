// SPDX-License-Identifier: GPL-3.0-only
// Independent RV guest. Exercise copyout and fd lifetime across resident
// windows. Elapsed times are observations, never pass/fail criteria.
#include "a_wait_guest.h"

#define READ(fd, p, n) SYS(63, fd, p, n, 0, 0, 0)
#define WRITE(fd, p, n) SYS(64, fd, p, n, 0, 0, 0)
#define CLOSE(fd) CHECK(SYS(57, fd, 0, 0, 0, 0, 0) == 0)
#define OPEN(path, mode) SYS(56, -100, path, mode, 0600, 0, 0)
#define DUP(old, newfd) CHECK(SYS(24, old, newfd, 0, 0, 0, 0) == (newfd))

static void timing(const char *name, i64 fd, unsigned char *p, int n, int wr) {
    const int calls = 8192;
    p[-1] = p[n] = 0xab;
    i64 start = now(1);
    for (int i = 0; i < calls; i++) {
        p[0] = p[n - 1] = 0x5a;
        i64 got = wr ? WRITE(fd, p, n) : READ(fd, p, n);
        CHECK(got == n);
        CHECK(p[0] == (wr ? 0x5a : 0) && p[n - 1] == p[0]);
    }
    i64 ns = (now(1) - start) / calls;
    CHECK(p[-1] == 0xab && p[n] == 0xab);
    char line[80];
    int j = 0;
    while (*name) line[j++] = *name++;
    line[j++] = ' ';
    int k = j;
    do {
        line[j++] = '0' + ns % 10;
        ns /= 10;
    } while (ns);
    for (int i = j - 1; k < i; k++, i--) {
        char c = line[k];
        line[k] = line[i];
        line[i] = c;
    }
    line[j++] = '\n';
    CHECK(WRITE(1, line, j) == j);
}

void _start(void) {
    i64 z = OPEN("/dev/zero", 0), w = OPEN("/dev/null", 1);
    CHECK(z >= 0 && w >= 0);
    i64 alias = SYS(23, z, 0, 0, 0, 0, 0);
    CHECK(alias >= 0);
    i64 p = SYS(222, 0, 8192, 3, 0x22, -1, 0);
    CHECK(p > 0);
    unsigned char *edge = (unsigned char *)(p + 4096);
    CHECK(READ(z, -1, 0) == 0 && WRITE(w, -1, 0) == 0);
    CHECK(READ(w, edge, 1) == -9 && WRITE(z, edge, 1) == -9);
    timing("read1-ns", z, edge - 256, 1, 0);
    timing("write1-ns", w, edge - 256, 1, 1);
    timing("read128-ns", alias, edge - 256, 128, 0);
    timing("write128-ns", w, edge - 256, 128, 1);
    timing("cross-read128-ns", alias, edge - 64, 128, 0);
    timing("cross-write128-ns", w, edge - 64, 128, 1);

    // Revoking access to page two must leave the entire destination intact.
    for (int i = -64; i < 64; i++) edge[i] = 0xe1;
    CHECK(SYS(226, edge, 4096, 1, 0, 0, 0) == 0);
    CHECK(WRITE(w, edge - 64, 128) == 128 && READ(alias, edge - 64, 128) == -14);
    for (int i = -64; i < 64; i++) CHECK(edge[i] == 0xe1);
    CHECK(SYS(226, edge, 4096, 0, 0, 0, 0) == 0);
    CHECK(WRITE(w, edge - 64, 128) == -14 && READ(z, edge - 64, 128) == -14);
    CHECK(SYS(226, edge, 4096, 3, 0, 0, 0) == 0);
    for (int i = -64; i < 64; i++) CHECK(edge[i] == 0xe1);

    // Copying into both private pages in the child must preserve the parent.
    i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(child >= 0);
    if (!child) {
        CHECK(READ(alias, edge - 64, 128) == 128);
        for (int i = -64; i < 64; i++) CHECK(edge[i] == 0);
        CLOSE(alias);
        quit(0);
    }
    reap(child);
    for (int i = -64; i < 64; i++) CHECK(edge[i] == 0xe1);
    CHECK(READ(alias, edge - 64, 128) == 128);
    for (int i = -64; i < 64; i++) CHECK(edge[i] == 0);
    CHECK(SYS(215, edge, 4096, 0, 0, 0, 0) == 0);
    CHECK(WRITE(w, edge - 64, 128) == -14 && READ(alias, edge, 1) == -14);

    // Swap the same fd through a regular file, a readable device and a sink.
    unsigned char *b = edge - 4;
    i64 ram = OPEN("/tmp/io-reuse", 0102 | 01000);
    CHECK(ram >= 0);
    *b = 0xa1;
    CHECK(WRITE(ram, b, 1) == 1 && SYS(62, ram, 0, 0, 0, 0, 0) == 0);
    DUP(ram, alias);
    *b = 0;
    CHECK(READ(alias, b, 1) == 1 && *b == 0xa1 && READ(ram, b, 1) == 0);
    DUP(z, alias);
    CHECK(READ(alias, b, 1) == 1 && *b == 0);
    DUP(w, alias);
    CHECK(READ(alias, b, 1) == -9 && WRITE(alias, b, 1) == 1);
    CLOSE(alias);
    CHECK(READ(alias, b, 1) == -9);
    CLOSE(w);
    CLOSE(z);
    CLOSE(ram);
    CHECK(SYS(215, p, 4096, 0, 0, 0, 0) == 0);
    SAY("RV small I/O permissions, mappings and reuse passed\n");
    quit(0);
}
