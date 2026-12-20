// SPDX-License-Identifier: GPL-3.0-only
// An independent guest checks both large namespaces and page indices above 65535.
#include "a_wait_guest.h"

enum { FILES = 36000, SIZE = 10240 };
static unsigned char payload[SIZE] __attribute__((aligned(4096)));
static char path[] = "/var/tmp/f00000";

static void select_file(int id) {
    for (int i = sizeof(path)-2; i >= (int)sizeof(path)-6; --i) {
        path[i] = '0' + id % 10;
        id /= 10;
    }
}

static void cycle(int count) {
    // Different data on every page, including the partial final page.
    for (int i = 0; i < count; ++i) {
        select_file(i);
        i64 f = SYS(56, -100, path, 0302, 0600, 0, 0);
        CHECK(f >= 0);
        for (int off = 0; off < SIZE; off += 4096) {
            payload[off] = i;
            payload[off+1] = i >> 8;
            payload[off+2] = off >> 12;
        }
        payload[SIZE-1] = (i ^ 0xa5);
        CHECK(SYS(64, f, payload, SIZE, 0, 0, 0) == SIZE);
        CHECK(SYS(57, f, 0, 0, 0, 0, 0) == 0);
    }
    SAY(ARCH " files created\n");
    for (int i = count-1; i >= 0; --i) {
        select_file(i);
        i64 f = SYS(56, -100, path, 0, 0, 0, 0);
        CHECK(f >= 0);
        CHECK(SYS(63, f, payload, SIZE, 0, 0, 0) == SIZE);
        for (int off = 0; off < SIZE; off += 4096) {
            CHECK(payload[off] == (i & 255) && payload[off+1] == (i >> 8));
            CHECK(payload[off+2] == (off >> 12));
        }
        CHECK(payload[SIZE-1] == ((i ^ 0xa5) & 255));
        CHECK(SYS(63, f, payload, 1, 0, 0, 0) == 0);
        CHECK(SYS(57, f, 0, 0, 0, 0, 0) == 0);
        CHECK(SYS(35, -100, path, 0, 0, 0, 0) == 0);
        CHECK(SYS(56, -100, path, 0, 0, 0, 0) == -2);
    }
}

void _start(void) {
    i64 r = SYS(34, -100, "/var", 0777, 0, 0, 0);
    CHECK(r == 0 || r == -17);
    r = SYS(34, -100, "/var/tmp", 0777, 0, 0, 0);
    CHECK(r == 0 || r == -17);
    cycle(FILES);
    cycle(1024);
    SAY(ARCH " large fileset checks passed\n");
    quit(0);
}
