// SPDX-License-Identifier: GPL-3.0-only
// Freestanding LA/RV guest on a synthetic disk. No libc or contest files.
#ifdef __riscv
#define TRAP "ecall"
#define ARCH "RV"
#else
#define TRAP "syscall 0"
#define ARCH "LA"
#endif
typedef long i64;
typedef struct { i64 sec, ns; } Time;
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
#define CHECK(c) do { if (!(c)) { SAY("failed " #c "\n"); quit(1); } } while (0)
static i64 now(int id) {
    Time ts;
    CHECK(SYS(113,id,&ts,0,0,0,0) == 0);
    return ts.sec*1000000000 + ts.ns;
}
static Time split(i64 ns) {
    return (Time){ns/1000000000,ns%1000000000};
}
static void tick(int usec) {
    volatile i64 tx[26];
    for (int i = 0; i < 26; i++) tx[i] = 0;
    tx[0] = 0x4000;
    tx[11] = usec;
    CHECK(SYS(171,tx,0,0,0,0,0) >= 0);
}
static void pause_ms(int ms) {
    Time ts = split(ms*1000000);
    CHECK(SYS(115,1,0,&ts,0,0,0) == 0);
}
static void reap(i64 child) {
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == 0);
}
