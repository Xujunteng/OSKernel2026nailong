// SPDX-License-Identifier: GPL-3.0-only
// The handler must not rely on the compiler preserving any vector registers.
#include "a_wait_guest.h"

typedef unsigned long Word;
#define ALIGNED(n) __attribute__((aligned(n)))
static Word seed[64] ALIGNED(16), result[64] ALIGNED(16);
static Word stack[1024] ALIGNED(4096);
volatile Word delivered;
extern void handler(void);

#define EACH_VR ".irp n,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15," \
                     "16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31\n"
#define EACH_FCC ".irp n,0,1,2,3,4,5,6,7\n"

asm(".text\n"
    "handler:\n"
    "la.local $t0, delivered\n"
    "st.d $sp,$t0,0\n"
    EACH_VR
    "vxor.v $vr\\n,$vr\\n,$vr\\n\n"
    ".endr\n"
    EACH_FCC
    "movgr2cf $fcc\\n,$zero\n"
    ".endr\n"
    "movgr2fcsr $fcsr0,$zero\n"
    "jr $ra\n");

// The test owns its whole stack and uses no floating-point C operations.
// Change SP only around the syscall. Inspect the saved bytes before reuse.
static void exercise(i64 pid, i64 nr, Word *top) {
    i64 action[] = {(i64)handler, 4, 0};
    delivered = 0;
    CHECK(SYS(134,10,action,0,8,0,0) == 0);
    register i64 rc asm("a0") = pid, sig asm("a1") = 10, op asm("a7") = nr;
    Word flags, fcsr;
    asm volatile(
        EACH_VR
        "vld $vr\\n,%[src],16*\\n\n"
        ".endr\n"
        EACH_FCC
        "li.w $t0, (\\n+1)&1\n"
        "movgr2cf $fcc\\n,$t0\n"
        ".endr\n"
        "li.w $t0,0x200\n"
        "movgr2fcsr $fcsr0,$t0\n"
        "move $t1,$sp\n"
        "move $sp,%[top]\n"
        "syscall 0\n"
        "move $sp,$t1\n"
        EACH_VR
        "vst $vr\\n,%[dst],16*\\n\n"
        ".endr\n"
        "movfcsr2gr %[fcsr],$fcsr0\n"
        "movgr2fcsr $fcsr0,$zero\n"
        "move %[flags],$zero\n"
        EACH_FCC
        "movcf2gr $t0,$fcc\\n\n"
        "slli.d $t0,$t0,8*\\n\n"
        "or %[flags],%[flags],$t0\n"
        ".endr\n"
        : "+r"(rc), [fcsr]"=&r"(fcsr), [flags]"=&r"(flags)
        : "r"(sig), "r"(op), [src]"r"(seed), [dst]"r"(result), [top]"r"(top)
        : "t0","t1","memory");
    CHECK(rc == 0 && delivered != 0);
    for (int i = 0; i < 64; i += 2) {
        CHECK(result[i] == seed[i]);
        CHECK(result[i+1] == seed[i+1]);
    }
    CHECK(flags == 0x0001000100010001UL && fcsr == 0x200);
    // siginfo + ucontext + sigcontext, then sctx_info at byte 576.
    Word *frame = top - 1136/8;
    CHECK(delivered == (Word)frame && !(delivered & 15));
    CHECK(frame[576/8] == (544UL << 32 | 0x53580001UL));
    for (int i = 0; i < 64; ++i) CHECK(frame[592/8+i] == seed[i]);
    CHECK(frame[1104/8] == flags && frame[1112/8] == fcsr);
    CHECK(frame[1120/8] == 0 && frame[1128/8] == 0);
}

void _start(void) {
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (child == 0) {
        i64 pid = SYS(172,0,0,0,0,0,0);
        CHECK(pid > 1);
        for (int i = 0; i < 64; ++i)
            seed[i] = 0x123456789abcdefUL * (i+1);
        exercise(pid, 130, stack+1024); // tkill, ordinary dispatch
        SAY("LA ordinary LSX ok\n");
        exercise(pid, 129, stack+1024); // self kill, resident frame
        SAY("LA resident LSX ok\n");
        // Top is 960 bytes into the second page. Only the expanded
        // frame crosses the boundary. Neither half may be truncated.
        exercise(pid, 129, stack+512+120);
        SAY("LA cross-page LSX ok\n");
        quit(0);
    }
    reap(child);
    SAY("LA LSX signal checks passed\n");
    quit(0);
}
