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
    SAY(ARCH " sysv sem failed line " STR(__LINE__) " " #c "\n"); quit(1); \
} } while (0)

enum {
    CREATE = 01000, EXCL = 02000, NOWAIT = 04000, UNDO = 0x1000,
    RMID = 0, SET = 1, STAT = 2, GETPID = 11, GETVAL = 12, GETALL = 13,
    GETNCNT = 14, GETZCNT = 15, SETVAL = 16, SETALL = 17,
    EPERM = 1, ENOENT = 2, E2BIG = 7, EAGAIN = 11, EACCES = 13, EFAULT = 14,
    EEXIST = 17, EINVAL = 22, EFBIG = 27, ERANGE = 34, EOPNOTSUPP = 95
};
typedef unsigned short u16;
typedef struct {
    u16 num;
    short op, flags;
} Op;
typedef struct {
    int key;
    unsigned uid, gid, cuid, cgid, mode;
    u16 seq, pad;
    unsigned long reserved[2];
    long otime, ctime;
    unsigned long count, unused[2];
} Info;
_Static_assert(sizeof(Op) == 6 && sizeof(Info) == 88 &&
               __builtin_offsetof(Info, otime) == 48, "LP64 sem ABI");

#define GET(k,n,f) SYS(190,k,n,f,0,0,0)
#define CTL(s,n,c,a) SYS(191,s,n,c,a,0,0)
#define TIMED(s,p,n,t) SYS(192,s,p,n,t,0,0)
#define OPS(s,p,n) SYS(193,s,p,n,0,0,0)

static void reap(i64 child) {
    int status = -1;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == 0);
}

static void lifecycle(void) {
    const int key = -8102;
    CHECK(GET(key,1,0) == -ENOENT);
    CHECK(GET(key,0,CREATE) == -EINVAL);
    CHECK(GET(key,-1,CREATE) == -EINVAL && GET(key,32001,CREATE) == -EINVAL);
    i64 first = GET(key,2,CREATE|EXCL|0600);
    CHECK(first >= 0);
    CHECK(GET(key,0,0400) == first && GET(key,1,CREATE) == first);
    CHECK(GET(key,3,0) == -EINVAL && GET(key,2,CREATE|EXCL) == -EEXIST);
    CHECK(CTL(first,0,GETVAL,0) == 0 && CTL(first,1,GETPID,0) == 0);
    Info info;
    CHECK(CTL(first,0,STAT,&info) == 0);
    CHECK(info.count == 2 && info.key == key && info.mode == 0600);
    CHECK(info.otime == 0 && info.uid == info.cuid && info.gid == info.cgid);
    CHECK(info.reserved[0] == 0 && info.unused[1] == 0);
    i64 a = GET(0,1,0600), b = GET(0,1,0600);
    CHECK(a >= 0 && b >= 0 && a != b && first != a && first != b);
    // SETVAL reads the int member of the LP64 union semun.
    CHECK(CTL(a,0,SETVAL,0x123400000003L) == 0 && CTL(b,0,GETVAL,0) == 0);
    CHECK(CTL(first,0,RMID,0) == 0 && GET(key,0,0) == -ENOENT);
    i64 second = GET(key,1,CREATE|EXCL|0600);
    CHECK(second >= 0 && second != first);
    CHECK(CTL(first,0,GETVAL,0) == -EINVAL && CTL(first,0,RMID,0) == -EINVAL);
    CHECK(CTL(second,0,GETVAL,0) == 0 && CTL(second,0,RMID,0) == 0);
    CHECK(CTL(a,0,GETVAL,0) == 3 && CTL(a,0,RMID,0) == 0 && CTL(b,0,RMID,0) == 0);
}

static void producer_consumer(void) {
    const int key = 8103;
    i64 set = GET(key,2,CREATE|EXCL|0600);
    CHECK(set >= 0 && CTL(set,0,SETVAL,2) == 0);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        CHECK(GET(key,0,0600) == set && CTL(set,0,GETVAL,0) == 2);
        Op produce[] = {{0,-1,NOWAIT}, {1,1,0}};
        CHECK(OPS(set,produce,2) == 0);
        i64 extra = GET(key+1,1,CREATE|EXCL|0600);
        CHECK(extra >= 0 && CTL(extra,0,SETVAL,7) == 0);
        quit(0);
    }
    reap(child);
    i64 extra = GET(key+1,0,0600);
    CHECK(extra >= 0 && CTL(extra,0,GETVAL,0) == 7 && CTL(extra,0,GETPID,0) == child);
    CHECK(CTL(extra,0,RMID,0) == 0);
    CHECK(CTL(set,0,GETVAL,0) == 1 && CTL(set,1,GETVAL,0) == 1);
    Op fail[] = {{1,-1,NOWAIT}, {1,0,NOWAIT}, {0,1,0}, {0,-3,NOWAIT}};
    CHECK(OPS(set,fail,4) == -EAGAIN);
    CHECK(CTL(set,0,GETVAL,0) == 1 && CTL(set,1,GETVAL,0) == 1);
    CHECK(CTL(set,0,GETPID,0) == child && CTL(set,1,GETPID,0) == child);
    Op consume[] = {{1,-1,NOWAIT}, {1,0,NOWAIT}, {0,1,0}};
    CHECK(OPS(set,consume,3) == 0);
    CHECK(CTL(set,0,GETVAL,0) == 2 && CTL(set,1,GETVAL,0) == 0);
    CHECK(CTL(set,1,GETPID,0) == SYS(172,0,0,0,0,0,0));
    CHECK(CTL(set,0,RMID,0) == 0);
}

static void permissions(void) {
    const int key = 8110;
    const unsigned group = 235;
    i64 set = GET(key,1,CREATE|EXCL|0600);
    CHECK(set >= 0);
    Info info;
    CHECK(CTL(set,0,STAT,&info) == 0);
    info.gid = group;
    info.mode = 0640;
    CHECK(CTL(set,0,SET,&info) == 0);
    CHECK(CTL(set,0,STAT,&info) == 0 && info.mode == 0640 && info.gid == group);
    for (int member = 0; member <= 1; member++) {
        i64 child = SYS(220,17,0,0,0,0,0);
        CHECK(child >= 0);
        if (!child) {
            CHECK(SYS(159,member,&group,0,0,0,0) == 0);
            CHECK(SYS(144,236,0,0,0,0,0) == 0);
            CHECK(SYS(146,237,0,0,0,0,0) == 0);
            CHECK(GET(key,0,0400) == (member ? set : -EACCES));
            CHECK(GET(key,0,0200) == -EACCES);
            CHECK(CTL(set,0,GETVAL,0) == (member ? 0 : -EACCES));
            Op wait_zero = {0,0,NOWAIT}, post = {0,1,0};
            CHECK(OPS(set,&wait_zero,1) == (member ? 0 : -EACCES));
            CHECK(OPS(set,&post,1) == -EACCES);
            CHECK(CTL(set,0,SETVAL,2) == -EACCES);
            CHECK(CTL(set,0,SET,&info) == -EPERM);
            CHECK(CTL(set,0,RMID,0) == -EPERM);
            i64 own = GET(0,1,0600);
            CHECK(own >= 0 && CTL(own,0,STAT,&info) == 0);
            CHECK(info.uid == 237 && info.cuid == 237 && info.gid == 236 && info.cgid == 236);
            CHECK(CTL(own,0,SETVAL,9) == 0 && CTL(own,0,GETVAL,0) == 9);
            CHECK(CTL(own,0,RMID,0) == 0);
            quit(0);
        }
        reap(child);
    }
    CHECK(CTL(set,0,GETVAL,0) == 0 && CTL(set,0,RMID,0) == 0);
}

static void errors(void) {
    i64 set = GET(0,2,0600);
    CHECK(set >= 0);
    u16 src[2] = {3,32767}, dst[2];
    CHECK(CTL(set,0,SETALL,src) == 0);
    src[0] = 5;
    src[1] = 32768;
    CHECK(CTL(set,0,SETALL,src) == -ERANGE);
    CHECK(CTL(set,0,SETVAL,-1) == -ERANGE && CTL(set,0,SETVAL,32768) == -ERANGE);
    CHECK(CTL(set,2,GETVAL,0) == -EINVAL && CTL(set,-1,SETVAL,0) == -EINVAL);
    CHECK(CTL(set,0,SETALL,0) == -EFAULT && CTL(set,0,GETALL,0) == -EFAULT);
    CHECK(CTL(set,0,SET,0) == -EFAULT && CTL(set,0,STAT,0) == -EFAULT);
    CHECK(OPS(set,0,1) == -EFAULT);
    Op zero = {0,0,NOWAIT};
    CHECK(OPS(set,&zero,0) == -EINVAL && OPS(set,&zero,501) == -E2BIG);
    CHECK(OPS(set,&zero,1) == -EAGAIN);
    Op overflow[] = {{0,1,0}, {1,1,0}};
    CHECK(OPS(set,overflow,2) == -ERANGE);
    Op invalid[] = {{0,-1,0}, {2,1,0}};
    CHECK(OPS(set,invalid,2) == -EFBIG);
    Op take = {0,-4,0};
    i64 ts[2] = {0,0};
    CHECK(TIMED(set,&take,1,ts) == -EAGAIN);
    ts[1] = 1000000000;
    CHECK(TIMED(set,&take,1,ts) == -EINVAL);
    ts[1] = 0;
    CHECK(TIMED(set,&zero,1,ts) == -EAGAIN);
    // This subset must report unsupported waits and undo without committing.
    CHECK(OPS(set,&take,1) == -EOPNOTSUPP);
    ts[0] = 1;
    CHECK(TIMED(set,&take,1,ts) == -EOPNOTSUPP);
    ts[0] = 0;
    Op undo[] = {{0,-1,0}, {0,1,UNDO}};
    CHECK(OPS(set,undo,2) == -EOPNOTSUPP);
    CHECK(CTL(set,0,GETALL,dst) == 0 && dst[0] == 3 && dst[1] == 32767);
    CHECK(CTL(set,0,GETNCNT,0) == -EOPNOTSUPP && CTL(set,0,GETZCNT,0) == -EOPNOTSUPP);
    take.op = -3;
    CHECK(TIMED(set,&take,1,ts) == 0 && OPS(set,&zero,1) == 0);
    CHECK(CTL(set,0,RMID,0) == 0);
}

void _start(void) {
    lifecycle();
    SAY(ARCH " sysv sem lifecycle passed\n");
    producer_consumer();
    SAY(ARCH " sysv sem producer-consumer passed\n");
    permissions();
    SAY(ARCH " sysv sem permissions passed\n");
    errors();
    SAY(ARCH " sysv sem errors and rollback passed\n");
    quit(0);
}
