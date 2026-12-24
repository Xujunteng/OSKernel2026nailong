// SPDX-License-Identifier: GPL-3.0-only
// 独立小盘：逐个覆盖信号帧的所有 16 字节对齐跨页位置，以及页内和贴边布局。
#include "a_wait_guest.h"

typedef unsigned long U;
typedef struct { U sp, flags, size; } Stack;
typedef struct { U handler, flags, mask, reserved; } Action;
enum { PAGE = 4096, SPACE = PAGE * 4, MARK = 1 << 3, FLAGS = 0x08000004 };
#ifdef __riscv
enum { FRAME = 1088, SAVED_SP = 22 + 2 };
#else
enum { FRAME = 1136, SAVED_SP = 22 + 1 + 3 };
#endif

static unsigned char arena[SPACE + PAGE * 2] __attribute__((aligned(PAGE)));
static volatile U top, self, count, nested;

static void catch_signal(int signo, const unsigned *info, volatile U *uc) {
    U addr = (U)info, ceiling = top;
    CHECK(addr % 16 == 0 && addr > ceiling - SPACE && addr + FRAME <= ceiling);
    CHECK((U)uc == addr + 128 && *info == (unsigned)signo);
    CHECK(uc[2] == ceiling - SPACE && uc[4] == SPACE);
    CHECK(uc[22] != 0);  // 被中断的 PC。
    if (signo == 12) {
        CHECK(addr + FRAME <= ceiling - FRAME);
        CHECK(uc[SAVED_SP] > ceiling - SPACE && uc[SAVED_SP] <= ceiling - FRAME);
        CHECK(uc[5] & (1ul << 9));  // 外层处理信号 10 时自动阻塞它。
        nested++;
        return;
    }
    CHECK(signo == 10 && addr + FRAME == ceiling);
    CHECK(uc[5] == 0 && (uc[SAVED_SP] < ceiling - SPACE || uc[SAVED_SP] >= ceiling));
    CHECK(SYS(129, self, 12, 0, 0, 0, 0) == 0);
    // 用户态修改返回屏蔽字，验证 sigreturn 确实重读了栈帧。
    uc[5] = MARK;
    count++;
}

void _start(void) {
    Action action = {(U)catch_signal, FLAGS, 0, 0};
    U zero = 0, old = 0, n = 0;
    self = SYS(172, 0, 0, 0, 0, 0, 0);
    CHECK(SYS(135, 2, &zero, &old, 8, 0, 0) == 0);
    CHECK(SYS(134, 10, &action, 0, 8, 0, 0) == 0);
    CHECK(SYS(134, 12, &action, 0, 8, 0, 0) == 0);
    for (U offset = 0; offset <= FRAME + 16; offset += 16) {
        unsigned char *base = arena + PAGE + offset;
        Stack stack = {(U)base, 0, SPACE};
        top = stack.sp + SPACE;
        for (U i = 0; i < 32; ++i) base[SPACE + i] = (unsigned char)(i + offset);
        CHECK(SYS(132, &stack, 0, 0, 0, 0, 0) == 0);
        CHECK(SYS(129, self, 10, 0, 0, 0, 0) == 0);
        ++n;
        CHECK(count == n && nested == n);
        U changed = 0;
        CHECK(SYS(135, 2, &zero, &changed, 8, 0, 0) == 0 && changed == MARK);
        for (U i = 0; i < 32; ++i) CHECK(base[SPACE + i] == (unsigned char)(i + offset));
    }
    CHECK(SYS(135, 2, &old, 0, 8, 0, 0) == 0);
    SAY(ARCH " nested signal frames passed\n");
    quit(0);
}
