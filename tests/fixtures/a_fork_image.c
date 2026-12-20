// SPDX-License-Identifier: GPL-3.0-only
// Force an exec from disk and keep the low process slots occupied. Exercise
// nested fork, text detachment, stack growth and exec from a high slot.
#include "a_wait_guest.h"

asm(".pushsection .rodata\n"
    ".balign 4096\n"
    "banner: .byte 37\n"
    ".space 131071\n"
    ".popsection\n");
extern volatile unsigned char banner[];
static volatile unsigned char data[2 * 4096] = { 63 };

static void reload(int fd) {
    const char *argv[] = { "/busybox", 0 };
    const char *envp[] = { 0 };
    CHECK(SYS(24, 1, fd, 0, 0, 0, 0) == fd);
    SYS(221, argv[0], argv, envp, 0, 0, 0);
    SAY("failed exec\n");
    quit(1);
}

static __attribute__((noinline)) void worker(int gate, int n) {
    volatile unsigned char stack[9 * 4096];
    CHECK(data[0] == 63 && data[4096] == 0 && banner[0] == 37);
    data[4096] = n + 1;
    for (int i = 0; i < 9; i++) stack[i * 4096] = n + i;
    stack[1] = 'g';
    if (n != 11) CHECK(SYS(63, gate, stack + 1, 1, 0, 0, 0) == 1);
    CHECK(stack[1] == 'g' && data[4096] == n + 1 && banner[0] == 37);
    for (int i = 0; i < 9; i++) CHECK(stack[i * 4096] == n + i);
    if (n != 11) quit(0);

    CHECK(SYS(226, banner, 4096, 3, 0, 0, 0) == 0);
    banner[0] = 88;
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(banner[0] == 88 && data[4096] == 12);
        for (int i = 0; i < 9; i++) {
            CHECK(stack[i * 4096] == n + i);
            stack[i * 4096] = 99;
        }
        banner[0] = data[4096] = 99;
        quit(0);
    }
    reap(pid);
    CHECK(banner[0] == 88 && data[4096] == 12);
    for (int i = 0; i < 9; i++) CHECK(stack[i * 4096] == n + i);
    reload(62);
}

void _start(void) {
    if (SYS(25, 61, 1, 0, 0, 0, 0) < 0) reload(61);
    CHECK(data[0] == 63 && data[4096] == 0 && banner[0] == 37);
    if (SYS(25, 62, 1, 0, 0, 0, 0) >= 0) quit(0);
    for (int k = 0; k < 3; k++) {
        int gate[2];
        i64 pids[12];
        CHECK(SYS(59, gate, 0, 0, 0, 0, 0) == 0);
        for (int i = 0; i < 12; i++) {
            i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
            CHECK(pid >= 0);
            if (!pid) worker(gate[0], i);
            pids[i] = pid;
        }
        reap(pids[11]);
        CHECK(SYS(64, gate[1], "ggggggggggg", 11, 0, 0, 0) == 11);
        for (int i = 10; i >= 0; i--) reap(pids[i]);
        CHECK(data[4096] == 0 && banner[0] == 37);
        CHECK(!SYS(57, gate[0], 0, 0, 0, 0, 0));
        CHECK(!SYS(57, gate[1], 0, 0, 0, 0, 0));
    }
    SAY(ARCH " fork image checks passed\n");
    quit(0);
}
