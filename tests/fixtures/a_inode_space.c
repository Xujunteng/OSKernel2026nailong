// SPDX-License-Identifier: GPL-3.0-only
// Check every creation and removal. A high rate of failed openat calls
// must never be mistaken for sustained filesystem throughput.
#include "a_wait_guest.h"

static char path[] = "/tmp/item-000000";

static void select_id(int id) {
    for (int i = sizeof(path) - 2; i >= (int)sizeof(path) - 7; --i) {
        path[i] = '0' + id % 10;
        id /= 10;
    }
}

// Keep a reference beyond the old u16 boundary. Replacing the name
// must not recycle the live inode or its data under the old descriptor.
static void replace_while_open(void) {
    select_id(65536);
    i64 old = SYS(56, -100, path, 2, 0, 0, 0);
    CHECK(old >= 0);
    CHECK(SYS(64, old, "old", 3, 0, 0, 0) == 3);
    CHECK(!SYS(35, -100, path, 0, 0, 0, 0));
    CHECK(SYS(56, -100, path, 0, 0, 0, 0) == -2);
    i64 fresh = SYS(56, -100, path, 0302, 0600, 0, 0);
    CHECK(fresh >= 0 && fresh != old);
    CHECK(SYS(64, fresh, "new", 3, 0, 0, 0) == 3);
    char value[4];
    CHECK(SYS(67, old, value, sizeof(value), 0, 0, 0) == 3);
    CHECK(value[0] == 'o' && value[1] == 'l' && value[2] == 'd');
    CHECK(SYS(64, old, "!", 1, 0, 0, 0) == 1);
    CHECK(!SYS(57, old, 0, 0, 0, 0, 0));
    CHECK(!SYS(57, fresh, 0, 0, 0, 0, 0));
    fresh = SYS(56, -100, path, 0, 0, 0, 0);
    CHECK(fresh >= 0 && SYS(63, fresh, value, sizeof(value), 0, 0, 0) == 3);
    CHECK(value[0] == 'n' && value[1] == 'e' && value[2] == 'w');
    CHECK(!SYS(57, fresh, 0, 0, 0, 0, 0));
    SAY(ARCH " high inode replacement ok\n");
}

static void cycle(int files) {
    for (int i = 0; i < files; ++i) {
        select_id(i);
        i64 fd = SYS(56, -100, path, 0302, 0600, 0, 0);
        if (fd == -28) {
            SAY(ARCH " ENOSPC creating ");
            CHECK(SYS(64, 1, path, sizeof(path) - 1, 0, 0, 0) == sizeof(path) - 1);
            SAY("\n");
        }
        CHECK(fd >= 0);
        if (!(i % 1021)) CHECK(SYS(64, fd, &i, sizeof(i), 0, 0, 0) == sizeof(i));
        CHECK(!SYS(57, fd, 0, 0, 0, 0, 0));
    }
    if (files > 65536) replace_while_open();
    for (int i = 0; i < files; ++i) {
        select_id(i);
        if (!(i % 1021)) {
            CHECK(SYS(56, -100, path, 0302, 0600, 0, 0) == -17);
            i64 fd = SYS(56, -100, path, 0, 0, 0, 0);
            int value = -1;
            CHECK(fd >= 0);
            CHECK(SYS(63, fd, &value, sizeof(value), 0, 0, 0) == sizeof(value));
            CHECK(value == i);
            CHECK(!SYS(57, fd, 0, 0, 0, 0, 0));
        }
        CHECK(!SYS(35, -100, path, 0, 0, 0, 0));
    }
}

void _start(void) {
    cycle(131136);
    cycle(1024);
    SAY(ARCH " inode space checks passed\n");
    quit(0);
}
