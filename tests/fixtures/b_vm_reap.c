// SPDX-License-Identifier: GPL-3.0-only
// Freestanding RV64/LA64 probe. The syscall convention follows a_la_waits.c.
#ifdef __riscv
#define TRAP "ecall"
#define ARCH "RV"
#elif defined(__loongarch__)
#define TRAP "syscall 0"
#define ARCH "LA"
#else
#error "Expected RV64 or LA64"
#endif

typedef long i64;
static i64 call(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
    register i64 x0 asm("a0") = a, x1 asm("a1") = b, x2 asm("a2") = c;
    register i64 x3 asm("a3") = d, x4 asm("a4") = e, x5 asm("a5") = f;
    register i64 nr asm("a7") = n;
    asm volatile(TRAP : "+r"(x0) : "r"(nr), "r"(x1), "r"(x2),
                 "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
}
#define SYS(n,a,b,c,d,e,f) call(n,(i64)(a),(i64)(b),(i64)(c),(i64)(d),(i64)(e),(i64)(f))
#define SAY(s) SYS(64,1,s,sizeof(s)-1,0,0,0)
static void quit(int status) {
    SYS(93,status,0,0,0,0,0);
    __builtin_unreachable();
}
#define STR1(n) #n
#define STR(n) STR1(n)
#define CHECK(c) do { if (!(c)) { \
    SAY(ARCH " memory probe failed line " STR(__LINE__) " " #c "\n"); quit(1); \
} } while (0)


// Hold exited children without reaping them. The kernel stacks should be
// gone, but the exit code must still be available on every WNOWAIT read.
static i64 free_pages(void) {
    i64 info[14];
    CHECK(SYS(179,info,0,0,0,0,0) == 0);
    return info[5];
}

static void stack_lifetime(void) {
    int children[24], status;
    int si[32];
    i64 start = free_pages();
    for (int i = 0; i < 24; i++) {
        i64 child = SYS(220,17,0,0,0,0,0);
        CHECK(child >= 0);
        if (!child) quit(i + 1);
        children[i] = child;
        for (int j = 0; j < 2; j++) {
            CHECK(SYS(95,1,child,si,0x1000004,0,0) == 0);
            CHECK(si[4] == child && si[6] == i + 1);
        }
    }
#ifdef __riscv
    // Allow a few new kernel stack directory pages, not 24 live stacks.
    CHECK(free_pages() + 8 >= start);
#else
    (void)start;
#endif
    for (int i = 23; i >= 0; i--) {
        CHECK(SYS(260,children[i],&status,0,0,0,0) == children[i]);
        CHECK(status == (i + 1) * 256);
    }
    CHECK(SYS(260,-1,&status,1,0,0,0) == -10);
    SAY(ARCH " delayed wait passed\n");
}

static void vm_range(void) {
    const i64 size = 640L << 20, span = 2L << 20;
    const i64 r = SYS(222,0,size,1,0x8022,-1,0);
    CHECK(r > 0);
    volatile unsigned char *a = (volatile unsigned char *)r;
    CHECK(a[0] == 0 && a[size - 1] == 0);
    CHECK(SYS(226,r,4096,3,0,0,0) == 0);
    a[0] = 31;
    // Access more leaf tables than fit in the LA translation pool.
    for (i64 i = span; i < size; i += span) CHECK(a[i] == 0);
    CHECK(a[0] == 31);
    CHECK(SYS(226,r+span,4096,3,0,0,0) == 0);
    a[span] = 57;
    for (int n = 0; n < 3; n++) {
        i64 child = SYS(220,17,0,0,0,0,0);
        CHECK(child >= 0);
        if (!child) {
            CHECK(a[0] == 31 && a[span] == 57);
            a[0] = 29;
            for (i64 i = 2*span; i < size; i += span) CHECK(a[i] == 0);
            CHECK(a[0] == 29);
            quit(0);
        }
        int s;
        CHECK(SYS(260,child,&s,0,0,0,0) == child && !s);
        CHECK(a[0] == 31 && a[span] == 57);
    }
    CHECK(SYS(226,r,4096,0,0,0,0) == 0);
    CHECK(SYS(226,r,4096,1,0,0,0) == 0 && a[0] == 31);
    CHECK(SYS(215,r+span,4096,0,0,0,0) == 0);
    CHECK(SYS(226,r+span,4096,1,0,0,0) == -12);
    CHECK(SYS(222,r+span,4096,3,0x100022,-1,0) == r+span);
    CHECK(a[span] == 0 && a[0] == 31);
    CHECK(SYS(215,r,size,0,0,0,0) == 0);
    SAY(ARCH " sparse fork passed\n");
}

void _start(void) {
    stack_lifetime();
    vm_range();
    quit(0);
}
