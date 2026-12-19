// SPDX-License-Identifier: GPL-3.0-only
// Synthetic RV guest. Use four equal-sized immutable files with different
// bytes. Every exec sees the original bytes even after a private write.
#include "a_wait_guest.h"

#ifdef MARK
#define STR_(x) #x
#define STR(x) STR_(x)
asm(".pushsection .rodata\n"
    ".balign 4096\n"
    ".global text_probe\n"
    "text_probe:\n"
    ".fill 8192,1," STR(MARK) "\n"
    ".popsection\n");
extern volatile unsigned char text_probe[];

void _start(void) {
    CHECK(((i64)text_probe & 4095) == 0);
    CHECK(text_probe[0] == MARK && text_probe[8191] == MARK);
    CHECK(SYS(226, text_probe, 4096, 3, 0, 0, 0) == 0);
    text_probe[0] = MARK + 1;
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(text_probe[0] == MARK + 1);
        text_probe[0] = MARK + 2;
        CHECK(text_probe[0] == MARK + 2);
        quit(0);
    }
    reap(pid);
    CHECK(text_probe[0] == MARK + 1 && text_probe[4096] == MARK);
    quit(0);
}
#else
static void execute(const char *path) {
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        const char *args[] = {path, 0};
        SYS(221, path, args, 0, 0, 0, 0);
        quit(2);
    }
    reap(pid);
}

void _start(void) {
    for (int i = 0; i < 4; ++i) {
        execute("/one");
        execute("/one");
        execute("/two");
        execute("/two");
        // Hit an older image, evict the least recently used, then reload.
        execute("/three");
        execute("/one");
        execute("/four");
        execute("/two");
    }
    SAY("RV exec text and private fork pages verified\n");
    quit(0);
}
#endif
