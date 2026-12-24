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

// Keep allocator reservations live while splitting guarded pthread stacks.
// Alternate requests with and without MAP_STACK, then check a late RW mmap.
static void guarded_stacks(void) {
    enum { PAGE = 4096, SIZE = (2 << 20) + PAGE, ARENA = 64 << 20 };
    enum { ARENAS = 8, STACKS = 144 };
    enum { PRIVATE_ANON = 0x22, NORESERVE = 0x4000, STACK = 0x20000 };
    i64 arenas[ARENAS], stacks[STACKS];
    for (int i = 0; i < ARENAS; ++i) {
        arenas[i] = SYS(222,0,ARENA,0,PRIVATE_ANON | NORESERVE,-1,0);
        CHECK(arenas[i] > 0);
        CHECK(SYS(226,arenas[i],PAGE,3,0,0,0) == 0);
    }
    for (int i = 0; i < STACKS; ++i) {
        i64 flags = PRIVATE_ANON | (i % 2 ? STACK : 0);
        i64 p = SYS(222,0,SIZE,0,flags,-1,0);
        CHECK(p > 0);
        CHECK(SYS(226,p+PAGE,SIZE-PAGE,3,0,0,0) == 0);
        CHECK(SYS(113,1,p,0,0,0,0) == -14); // clock_gettime cannot write the guard
        *(volatile unsigned char *)(p+SIZE-1) = i + 1;
        stacks[i] = p;
    }
    // Late worker allocations can need more than half the RV low arena.
    const i64 bytes = 40L << 20;
    i64 data = SYS(222,0,bytes,3,PRIVATE_ANON,-1,0);
    CHECK(data > 0);
    *(volatile unsigned char *)(data+bytes-1) = 73;
    CHECK(*(volatile unsigned char *)data == 0);
    CHECK(*(volatile unsigned char *)(data+bytes-1) == 73);
    CHECK(SYS(215,data,bytes,0,0,0,0) == 0);
    for (int i = STACKS - 1; i >= 0; --i) {
        CHECK(*(volatile unsigned char *)(stacks[i]+SIZE-1) == i + 1);
        CHECK(SYS(215,stacks[i],SIZE,0,0,0,0) == 0);
    }
    for (int i = ARENAS - 1; i >= 0; --i)
        CHECK(SYS(215,arenas[i],ARENA,0,0,0,0) == 0);
    SAY(ARCH " guarded stacks passed\n");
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


#define DIR "/tmp/memcheck"
#define GROUP DIR "/group"
#define CHILD DIR "/child"
#define CREATE(name) CHECK(SYS(34,-100,name,0755,0,0,0) == 0)
#define REMOVE(name) CHECK(SYS(35,-100,name,0x200,0,0,0) == 0)
#define PUT(name,s) put(name,s,sizeof(s)-1)
static void put(const char *name, const char *text, i64 len) {
    i64 fd = SYS(56,-100,name,1,0,0,0);
    CHECK(fd >= 0);
    CHECK(SYS(64,fd,text,len,0,0,0) == len);
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
}

static i64 number(const char *name) {
    char buf[96];
    i64 fd = SYS(56,-100,name,0,0,0,0);
    CHECK(fd >= 0);
    i64 n = SYS(63,fd,buf,sizeof buf,0,0,0);
    CHECK(n > 1 && buf[n-1] == '\n');
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
    i64 value = 0;
    for (int i = 0; i < n-1; i++) {
        CHECK(buf[i] >= '0' && buf[i] <= '9');
        value = value * 10 + buf[i] - '0';
    }
    return value;
}

static void accounting(void) {
    CREATE(DIR);
    CHECK(SYS(40,"cgroup2",DIR,"cgroup2",0,0,0) == 0);
    PUT(DIR "/cgroup.subtree_control","+memory");
    CREATE(GROUP);
    CREATE(CHILD);
    PUT(GROUP "/cgroup.procs","0");
    CHECK(number(GROUP "/cgroup.procs") == SYS(172,0,0,0,0,0,0));
    const char *usage = GROUP "/memory.current";
    i64 base = number(usage);
    CHECK(base > 0);
    i64 address = SYS(222,0,65536,3,0x22,-1,0);
    CHECK(address > 0 && number(usage) == base);
    volatile unsigned char *p = (volatile unsigned char *)address;
    CHECK(p[4096] == 0 && number(usage) == base);
    for (int i = 0; i < 16; i++) p[i*4096] = i;
    CHECK(number(usage) == base + 65536);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        CHECK(number(usage) >= 2 * (base + 65536));
        PUT(CHILD "/cgroup.procs","0");
        CHECK(number(usage) == base + 65536);
        CHECK(number(CHILD "/memory.current") >= base + 65536);
        CHECK(SYS(215,address,65536,0,0,0,0) == 0);
        CHECK(number(CHILD "/memory.current") == base);
        quit(0);
    }
    int status;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && !status);
    CHECK(number(CHILD "/memory.current") == 0);
    CHECK(p[15*4096] == 15);
    CHECK(SYS(215,address,65536,0,0,0,0) == 0);
    CHECK(number(usage) == base);
    PUT(DIR "/cgroup.procs","0");
    CHECK(number(usage) == 0);
    REMOVE(GROUP);
    REMOVE(CHILD);
    CHECK(SYS(39,DIR,0,0,0,0,0) == 0);

    CHECK(SYS(40,"cgroup",DIR,"cgroup",0,"memory",0) == 0);
    CREATE(GROUP);
    PUT(GROUP "/tasks","0");
    CHECK(number(GROUP "/memory.usage_in_bytes") == base);
    PUT(DIR "/tasks","0");
    CHECK(number(GROUP "/memory.usage_in_bytes") == 0);
    REMOVE(GROUP);
    CHECK(SYS(39,DIR,0,0,0,0,0) == 0);
    REMOVE(DIR);
    SAY(ARCH " cgroup accounting passed\n");
}

// The leader exits while a worker holds the shared address space. Use a
// fresh stack without returning to a compiler frame from the old stack.
static volatile int leader_tid, worker_done;
static volatile i64 available;
static char worker_stack[16384] __attribute__((aligned(16)));
extern i64 start_worker(i64 flags, void *sp, i64 ptid, i64 arg3, i64 arg4);
extern i64 start_worker3(i64 *args, i64 size);
#ifdef __riscv
asm(".text\n.global start_worker3\nstart_worker3:\nli a7,435\necall\n"
    "bnez a0,1f\ntail run_worker\n1: ret\n");
asm(".text\n.global start_worker\nstart_worker:\nli a7,220\necall\n"
    "bnez a0,1f\ntail run_worker\n1: ret\n");
#else
asm(".text\n.global start_worker3\nstart_worker3:\nli.w $a7,435\nsyscall 0\n"
    "bnez $a0,1f\nb run_worker\n1: jirl $zero,$ra,0\n");
asm(".text\n.global start_worker\nstart_worker:\nli.w $a7,220\nsyscall 0\n"
    "bnez $a0,1f\nb run_worker\n1: jirl $zero,$ra,0\n");
#endif

enum { WORKERS = 48 };
static int gate, entered, completed, tids[WORKERS], tokens[WORKERS];

void run_worker(void) {
    if (__atomic_load_n(&gate, __ATOMIC_ACQUIRE)) {
        // Use TLS to find the matching TID. TLS and clear_tid must not swap.
        i64 tp;
#ifdef __riscv
        asm volatile("mv %0,tp" : "=r"(tp));
#else
        asm volatile("or %0,$tp,$zero" : "=r"(tp));
#endif
        CHECK(tp >= (i64)tokens && tp < (i64)(tokens + WORKERS) && !(tp & 3));
        int slot = (tp - (i64)tokens) / sizeof(int);
        CHECK(__atomic_load_n(&tids[slot], __ATOMIC_ACQUIRE) == SYS(178,0,0,0,0,0,0));
        __atomic_add_fetch(&entered, 1, __ATOMIC_RELEASE);
        while (__atomic_load_n(&gate, __ATOMIC_ACQUIRE) == 1)
            SYS(98,&gate,128,1,0,0,0);
        __atomic_add_fetch(&completed, 1, __ATOMIC_RELEASE);
        quit(0);
    }
    for (int i = 0; leader_tid && i < 128; ++i) SYS(124,0,0,0,0,0,0);
    if (leader_tid) quit(1);
#ifdef __riscv
    // One worker stack remains, replacing the dead leader's kernel stack.
    if (free_pages() + 8 < available) quit(2);
#endif
    worker_done = 1;
    SAY(ARCH " worker outlived leader\n");
    quit(0);
}

// Borrow process slots on LA and cross the RV scheduler's short queue.
// Keep all workers alive across fork/wait, then check every clear_tid.
static void many_workers(void) {
    enum { STACK = 16384, SPAN = WORKERS * STACK };
    i64 start = SYS(222,0,SPAN,3,0x22,-1,0);
    CHECK(start > 0);
    __atomic_store_n(&gate, 1, __ATOMIC_RELEASE);
    for (int i = 0; i < WORKERS; i++) {
        void *sp = (void *)(start + (i+1)*STACK);
        i64 addr = (i64)&tids[i];
        // Share the VM, fs, files, signals and semaphore undo list.
        // Request SETTLS, PARENT_SETTID and CHILD_CLEARTID on both ABIs.
        const i64 flags = 0x3d0f00;
        i64 tls = (i64)&tokens[i];
        i64 args[11] = {flags,0,addr,addr,0,(i64)sp-STACK,STACK,tls,0,0,0};
        i64 tid;
        if (i % 2)
            tid = start_worker3(args,sizeof(args));
        else
#ifdef __riscv
            tid = start_worker(flags,sp,addr,tls,addr);
#else
            tid = start_worker(flags,sp,addr,addr,tls);
#endif
        CHECK(tid > 0 && tids[i] == tid);
    }
    for (int i = 0; i < 2048 && __atomic_load_n(&entered, __ATOMIC_ACQUIRE) < WORKERS; i++)
        SYS(124,0,0,0,0,0,0);
    CHECK(__atomic_load_n(&entered, __ATOMIC_ACQUIRE) == WORKERS);
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) quit(37);
    int status = -1;
    CHECK(SYS(260,pid,&status,0,0,0,0) == pid && status == (37 << 8));
    __atomic_store_n(&gate, 2, __ATOMIC_RELEASE);
    CHECK(SYS(98,&gate,129,WORKERS,0,0,0) >= 0);
    for (int j = 0; j < WORKERS; j++) {
        for (int i = 0; i < 2048 && __atomic_load_n(&tids[j], __ATOMIC_ACQUIRE); i++)
            SYS(124,0,0,0,0,0,0);
        CHECK(__atomic_load_n(&tids[j], __ATOMIC_ACQUIRE) == 0);
    }
    CHECK(__atomic_load_n(&completed, __ATOMIC_ACQUIRE) == WORKERS);
    CHECK(SYS(215,start,SPAN,0,0,0,0) == 0);
    SAY(ARCH " concurrent workers passed\n");
}

#ifdef __riscv
// Short repeated calls must use the ordinary thread's mask and list.
// On unblocking a pending signal the kernel must dispatch it before exit.
static void thread_state(void) {
    i64 original, observed, saved, size;
    i64 list[3] = {0,0,0};
    list[0]=(i64)list;
    CHECK(SYS(135,0,0,&original,8,0,0)==0);
    CHECK(SYS(100,0,&saved,&size,0,0,0)==0 && size==24);
    i64 mask=1L<<9, empty=0;
    CHECK(SYS(135,2,&empty,0,8,0,0)==0);
    for (int i=0; i<72; ++i) {
        i64 both=mask | (1L<<8) | (1L<<18);
        CHECK(SYS(135,2,&both,&both,8,0,0)==0 && both==0);
        CHECK(SYS(99,list,24,0,0,0,0)==0);
        CHECK(SYS(135,0,0,&observed,8,0,0)==0 && observed==mask);
        CHECK(SYS(135,1,&mask,&observed,8,0,0)==0 && observed==mask);
    }
    CHECK(SYS(135,2,&mask,-1,8,0,0)==-14);
    CHECK(SYS(135,2,-1,&observed,8,0,0)==-14);
    CHECK(SYS(135,3,&mask,0,8,0,0)==-22);
    CHECK(SYS(135,0,0,&observed,8,0,0)==0 && observed==0);
    CHECK(SYS(99,0,23,0,0,0,0)==-22);
    CHECK(SYS(100,0,&observed,&size,0,0,0)==0 && observed==(i64)list && size==24);
    CHECK(SYS(99,saved,24,0,0,0,0)==0);
    i64 pid=SYS(220,17,0,0,0,0,0);
    CHECK(pid>=0);
    if (!pid) {
        CHECK(SYS(135,0,&mask,0,8,0,0)==0);
        CHECK(SYS(129,SYS(172,0,0,0,0,0,0),10,0,0,0,0)==0);
        CHECK(SYS(135,0,0,&observed,8,0,0)==0 && observed==mask);
        SYS(135,1,&mask,0,8,0,0);
        quit(2);
    }
    int status=0;
    CHECK(SYS(260,pid,&status,0,0,0,0)==pid && (status&127)==10);
    CHECK(SYS(135,2,&original,0,8,0,0)==0);
    SAY("RV thread state passed\n");
}

// Consecutive first writes cross both page and trap-window boundaries.
// The faulting store must replay exactly. Its input registers must survive.
static void zero_stores(void) {
    enum { PAGES = 640, PAGE = 4096 };
    i64 r = SYS(222,0,PAGES*PAGE,3,0x22,-1,0);
    CHECK(r > 0);
    volatile i64 *p = (volatile i64 *)r;
    for (int n=0; n<2; ++n) {
        for (i64 i=0; i<PAGES; ++i) {
            i64 index = n ? PAGES-i-1 : i;
            register i64 value asm("a0") = 0x123400L + index;
            register i64 addr asm("a1") = r + index*PAGE;
            asm volatile("sd %0, 0(%1)" : "+r"(value), "+r"(addr) : : "memory");
            CHECK(value == 0x123400L + index && addr == r + index*PAGE);
        }
        for (i64 i=0; i<PAGES; ++i) {
            CHECK(p[i*PAGE/8] == 0x123400L+i);
            CHECK(p[i*PAGE/8+1] == 0);
        }
        CHECK(SYS(233,r,PAGES*PAGE,4,0,0,0) == 0);
        for (i64 i=0; i<PAGES; ++i) CHECK(!p[i*PAGE/8]);
    }
    CHECK(SYS(215,r,PAGES*PAGE,0,0,0,0) == 0);
    // Read-only zero pages must never gain write permission on a retry.
    // The adjacent writable page arms the same sequence of user stores.
    for (int prot=0; prot<=1; ++prot) {
        i64 q=SYS(222,0,8192,3,0x22,-1,0);
        CHECK(q>0 && SYS(226,q+4096,4096,prot,0,0,0)==0);
        i64 child=SYS(220,17,0,0,0,0,0);
        CHECK(child>=0);
        if (!child) {
            *(volatile unsigned char *)q=5;
            *(volatile unsigned char *)(q+4096)=7;
            quit(3);
        }
        int status=0;
        CHECK(SYS(260,child,&status,0,0,0,0)==child && (status&127)==11);
        CHECK(SYS(226,q+4096,4096,3,0,0,0)==0);
        CHECK(!*(volatile unsigned char *)q && !*(volatile unsigned char *)(q+4096));
        CHECK(SYS(215,q,8192,0,0,0,0)==0);
    }
    SAY("RV private stores passed\n");
}

// MADV_DONTNEED must reset only the selected private pages, even when
// fork shares their frames and the interval straddles an Sv39 leaf table.
static void discard_private(void) {
    enum { PAGE = 4096, SIZE = 6 << 20 };
    i64 base = SYS(222,0,SIZE,3,0x22,-1,0);
    CHECK(base > 0);
    i64 edge = (base + (4L << 20)) & ~((2L << 20) - 1);
    volatile char *p = (volatile char *)edge;
    for (int j=-3; j<=2; ++j) p[j*PAGE] = 10+j;
    CHECK(SYS(226,edge-PAGE,PAGE,1,0,0,0) == 0);
    CHECK(SYS(226,edge,PAGE,0,0,0,0) == 0);
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        for (int j=0; j<2; ++j) {
            CHECK(SYS(233,edge-2*PAGE,4*PAGE,4,0,0,0) == 0);
            CHECK(p[-3*PAGE] == 7 && p[2*PAGE] == 12);
            CHECK(!p[-2*PAGE] && !p[-PAGE] && !p[PAGE]);
            CHECK(SYS(113,1,edge-PAGE,0,0,0,0) == -14);
            CHECK(SYS(113,1,edge,0,0,0,0) == -14);
            p[PAGE] = 42;
        }
        CHECK(SYS(226,edge-PAGE,2*PAGE,3,0,0,0) == 0);
        CHECK(!p[-PAGE] && !p[0]);
        p[0] = 17;
        CHECK(!p[-PAGE] && p[PAGE] == 42);
        quit(0);
    }
    int status;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && !status);
    CHECK(SYS(226,edge-PAGE,2*PAGE,3,0,0,0) == 0);
    for (int j=-3; j<=2; ++j) CHECK(p[j*PAGE] == 10+j);
    CHECK(SYS(215,base,SIZE,0,0,0,0) == 0);
    SAY("RV private discard passed\n");
}

// A large writable reservation spans many leaf tables. Exercise both ends,
// a leaf boundary, a hole, and fresh zeroes after reuse.
static void wide_private(void) {
    enum { SIZE = 80 << 20, PAGE = 4096 };
    for (int pass = 0; pass < 2; pass++) {
        i64 p = SYS(222,0,SIZE,3,0x22,-1,0);
        CHECK(p > 0);
        i64 edge = (p + (2 << 20)) & ~((2L << 20) - 1);
        volatile char *a = (volatile char *)p;
        volatile char *b = (volatile char *)edge;
        CHECK(!a[0] && !a[SIZE-1] && !b[-1] && !b[0]);
        a[0] = a[SIZE-1] = b[-1] = b[0] = 1;
        CHECK(SYS(215,edge-PAGE,2*PAGE,0,0,0,0) == 0);
        CHECK(SYS(222,edge-PAGE,2*PAGE,3,0x32,-1,0) == edge-PAGE);
        CHECK(!b[-1] && !b[0] && a[SIZE-1] == 1);
        CHECK(SYS(215,p,SIZE,0,0,0,0) == 0);
    }
    SAY("RV wide private mapping passed\n");
}
#endif

static void leader_exit(void) {
    i64 child = SYS(220,17,0,0,0,0,0);
    CHECK(child >= 0);
    if (!child) {
        leader_tid = SYS(96,&leader_tid,0,0,0,0,0);
        CHECK(leader_tid > 0);
        available = free_pages();
        CHECK(start_worker(0x10900,worker_stack + sizeof(worker_stack),0,0,0) > 0);
        quit(13);
    }
    int status;
    CHECK(SYS(260,child,&status,0,0,0,0) == child && status == (13 << 8));
    CHECK(worker_done == 0);
    SAY(ARCH " leader exit passed\n");
}

#ifdef __loongarch__
// 让一批子进程持有私有副本，另一批进程退出并复用槽位。分别覆盖可缓存和
// 超过备用页表数量的情况。只有收到共享页里的通知后，子进程才会继续写入。
static void parked_roots(void) {
    enum { page = 4096 };
    volatile unsigned char *private =
        (volatile unsigned char *)SYS(222,0,2*page,3,0x22,-1,0);
    volatile unsigned char *gate =
        (volatile unsigned char *)SYS(222,0,page,3,0x21,-1,0);
    CHECK((i64)private > 0 && (i64)gate > 0);
    int fd = SYS(56,-100,"/tmp/b-parked-roots",0x242,0600,0,0);
    CHECK(fd >= 0 && SYS(46,fd,2*page,0,0,0,0) == 0);
    volatile unsigned char *shared =
        (volatile unsigned char *)SYS(222,0,2*page,3,1,fd,0);
    volatile unsigned char *own =
        (volatile unsigned char *)SYS(222,0,2*page,3,2,fd,0);
    CHECK((i64)shared > 0 && (i64)own > 0);
    shared[0] = 41;
    own[0] = 47;
    CHECK(shared[0] == 41);

    int code = -1;
    for (int n = 4; n <= 9; n += 5) {
        int children[9];
        private[0] = n;
        private[page] = 7;
        for (int i = 0; i <= n; i++) gate[i] = 0;
        for (int i = 0; i < n; i++) {
            int pid = SYS(220,17,0,0,0,0,0);
            CHECK(pid >= 0);
            if (!pid) {
                CHECK(private[0] == n && own[0] == 47 && shared[0] == 41);
                private[0] = 60+i;
                own[0] = 80+i;
                gate[i] = 1;
                for (int k = 0; !gate[n]; k++) {
                    CHECK(k < 8192);
                    SYS(124,0,0,0,0,0,0);
                }
                CHECK(private[0] == 60+i && own[0] == 80+i);
                CHECK(private[page] == 7);
                private[page] = 99;
                shared[42+i] = 100+i;
                quit(30+i);
            }
            children[i] = pid;
        }
        for (int i = 0; i < n; i++) {
            for (int k = 0; !gate[i]; k++) {
                CHECK(k < 8192);
                SYS(124,0,0,0,0,0,0);
            }
        }
        for (int i = 0; i < 3; i++) {
            int pid = SYS(220,17,0,0,0,0,0);
            CHECK(pid >= 0);
            if (!pid) {
                CHECK(private[0] == n && own[0] == 47);
                private[0] = 200;
                own[0] = 199;
                quit(i+1);
            }
            CHECK(SYS(260,pid,&code,0,0,0,0) == pid && code == (i+1)*256);
            CHECK(private[0] == n && own[0] == 47 && shared[0] == 41);
        }
        private[page] = 203;
        gate[n] = 1;
        for (int i = n-1; i >= 0; i--) {
            CHECK(SYS(260,children[i],&code,0,0,0,0) == children[i]);
            CHECK(code == (i+30)*256 && shared[42+i] == 100+i);
            shared[42+i] = 0;
        }
        CHECK(private[page] == 203 && private[0] == n && own[0] == 47);
    }
    SAY("LA parked COW and shared file passed\n");

    // 父进程挂起时截断文件并恢复长度，旧页不得在返回时重新可见。
    shared[page] = 202;
    int pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(shared[page] == 202);
        CHECK(SYS(46,fd,page,0,0,0,0) == 0);
        CHECK(SYS(46,fd,2*page,0,0,0,0) == 0);
        quit(0);
    }
    CHECK(SYS(260,pid,&code,0,0,0,0) == pid && code == 0);
    CHECK(shared[page] == 0 && shared[0] == 41 && own[0] == 47);
    CHECK(SYS(215,private,2*page,0,0,0,0) == 0);
    CHECK(SYS(215,gate,page,0,0,0,0) == 0);
    CHECK(SYS(215,shared,2*page,0,0,0,0) == 0);
    CHECK(SYS(215,own,2*page,0,0,0,0) == 0);
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
    CHECK(SYS(35,-100,"/tmp/b-parked-roots",0,0,0,0) == 0);
    SAY("LA parked truncate passed\n");
}

// Exercise the high anonymous window on the 1 GiB virt machine. A second
// mapping must see zeroes, and only resident pages may consume high RAM.
static void large_private(void) {
    const i64 bytes = 50L << 20, pages = bytes / 4096;
    const i64 before = free_pages();
    for (int pass = 0; pass < 2; ++pass) {
        i64 base = SYS(222,0,bytes,3,0x22,-1,0);
        CHECK(base > 0);
        volatile unsigned char *mem = (volatile unsigned char *)base;
        CHECK(free_pages() == before);
        for (i64 off = 0; off < bytes; off += 4096)
            CHECK(mem[off] == 0);
        CHECK(free_pages() == before);
        for (i64 off = 0; off < bytes; off += 4096)
            mem[off] = (off / 4096) % 251 + 1;
        CHECK(free_pages() + pages == before);
        i64 pid = SYS(220,17,0,0,0,0,0);
        CHECK(pid >= 0);
        if (!pid) {
            mem[0] = 99;
            mem[bytes-4096] = 0;
            CHECK(mem[0] == 99 && mem[bytes-4096] == 0);
            quit(0);
        }
        int status = -1;
        CHECK(SYS(260,pid,&status,0,0,0,0) == pid && status == 0);
        for (i64 off = 0; off < bytes; off += 4096)
            CHECK(mem[off] == (off / 4096) % 251 + 1);
        CHECK(SYS(215,base,bytes,0,0,0,0) == 0);
        CHECK(free_pages() == before);
    }
    SAY("LA high anonymous mapping passed\n");
}
#endif

// A private MAP_FIXED guard may replace part of brk without moving it.
static void heap_guard(void) {
    i64 base = SYS(214,0,0,0,0,0,0);
    i64 end = base + 8192;
    CHECK(base > 0 && SYS(214,end,0,0,0,0,0) == end);
    volatile char *p = (volatile char *)base;
    p[0] = 3;
    p[4096] = 7;
    CHECK(SYS(222,base,4096,0,0x32,-1,0) == base);
    CHECK(SYS(113,1,base,0,0,0,0) == -14);
    CHECK(SYS(214,0,0,0,0,0,0) == end && p[4096] == 7);
    CHECK(SYS(226,base,4096,3,0,0,0) == 0);
    CHECK(!p[0] && p[4096] == 7);
    CHECK(SYS(214,base,0,0,0,0,0) == base);
    SAY(ARCH " heap guard passed\n");
}

// 文件映射可以跨分配批次，但每页的写时复制、缓存引用和释放必须独立。
static void file_mapping_lifetime(void) {
    enum { P = 4096, N = 129, OFF = 2 * P };
    const char name[] = "/tmp/b-mapping-lifetime";
    const int sizes[] = { 1, 2, 31, 32, 33, 67, N };
    i64 fd = SYS(56,-100,name,01102,0600,0,0);
    CHECK(fd >= 3 && SYS(46,fd,OFF+N*P,0,0,0,0) == 0);
    i64 seed = SYS(222,0,N*P,3,1,fd,OFF);
    CHECK(seed > 0);
    volatile unsigned char *src = (void *)seed;
    for (int i=0; i<N; ++i) src[i*P+7] = i+1;
    for (unsigned k=0; k<sizeof(sizes)/sizeof(sizes[0]); ++k) {
        int n = sizes[k], last = (n-1)*P;
        i64 base = SYS(222,0,n*P,1,2,fd,OFF);
        CHECK(base > 0);
        volatile unsigned char *p = (void *)base;
        for (int i=n-1; i>=0; --i) CHECK(p[i*P+7] == i+1);
        CHECK(SYS(226,base+last,P,3,0,0,0) == 0);
        p[last+7] = 201;
        CHECK(p[last+7] == 201 && src[last+7] == n);
        if (n > 32) {
            // 跨批次撤销两个槽，再用匿名页替换其中一个。相邻页仍属于文件。
            CHECK(SYS(215,base+31*P,2*P,0,0,0,0) == 0);
            CHECK(SYS(222,base+31*P,P,3,0x32,-1,0) == base+31*P);
            CHECK(p[30*P+7] == 31 && !p[31*P+7]);
            p[31*P+7] = 170;
            CHECK(SYS(222,base+32*P,P,1,0x12,fd,OFF+32*P) == base+32*P);
            CHECK(p[32*P+7] == 33 && src[31*P+7] == 32);
            if (n > 33) CHECK(p[33*P+7] == 34 && p[last+7] == 201);
        }
        CHECK(SYS(215,base,n*P,0,0,0,0) == 0);
    }
    // 让一批完整描述符跨过两张末级页表，在缺页预取范围内插入保护页。
    i64 arena = SYS(222,0,4L<<20,3,0x22,-1,0);
    CHECK(arena > 0);
    i64 edge = (arena+(3L<<20)) & ~((2L<<20)-1);
    i64 start = edge-13*P;
    volatile unsigned char *a = (void *)start;
    a[-1] = 91;
    a[67*P] = 92;
    CHECK(SYS(222,start,67*P,1,0x12,fd,OFF) == start);
    CHECK(SYS(226,edge+P,P,0,0,0,0) == 0);
    CHECK(a[7] == 1 && a[12*P+7] == 13 && a[13*P+7] == 14);
    CHECK(SYS(68,fd,edge+P,1,0,0,0) == -14);
    CHECK(SYS(226,edge+P,P,1,0,0,0) == 0);
    for (int j=0; j<67; j++) CHECK(a[j*P+7] == j+1);
    CHECK(a[-1] == 91 && a[67*P] == 92);
    // 解除有空洞的整段，再覆盖其中一段，检查边界外的匿名页不受影响。
    CHECK(SYS(215,start+2*P,4*P,0,0,0,0) == 0);
    CHECK(SYS(215,start+63*P,2*P,0,0,0,0) == 0);
    CHECK(a[P+7] == 2 && a[6*P+7] == 7 && a[65*P+7] == 66);
    CHECK(SYS(215,start,67*P,0,0,0,0) == 0);
    CHECK(SYS(222,start+P,65*P,1,0x12,fd,OFF+P) == start+P);
    CHECK(a[P+7] == 2 && a[64*P+7] == 65 && a[65*P+7] == 66);
    CHECK(a[-1] == 91 && a[67*P] == 92);
    CHECK(SYS(215,arena,4L<<20,0,0,0,0) == 0);
    // 初始可写的私有映射在 fork 后独立，写入共享映射要能从文件读回。
    i64 rw = SYS(222,0,N*P,3,2,fd,OFF);
    CHECK(rw > 0);
    volatile unsigned char *r = (void *)rw;
    r[31*P+7] = 216;
    i64 worker = SYS(220,17,0,0,0,0,0);
    CHECK(worker >= 0);
    if (!worker) {
        CHECK(r[31*P+7] == 216 && r[32*P+7] == 33);
        r[31*P+7] = 217;
        r[32*P+7] = 218;
        src[64*P+7] = 219;
        CHECK(r[31*P+7] == 217 && r[32*P+7] == 218);
        CHECK(SYS(215,rw+31*P,2*P,0,0,0,0) == 0);
        quit(0);
    }
    int code = -1;
    CHECK(SYS(260,worker,&code,0,0,0,0) == worker && !code);
    CHECK(r[31*P+7] == 216 && r[32*P+7] == 33 && src[31*P+7] == 32);
    unsigned char value = 0;
    CHECK(SYS(227,seed+64*P,P,4,0,0,0) == 0);
    CHECK(SYS(67,fd,&value,1,OFF+64*P+7,0,0) == 1 && value == 219);
    src[64*P+7] = 65;
    CHECK(SYS(215,rw,N*P,0,0,0,0) == 0);
    i64 pv = SYS(222,0,N*P,1,2,fd,OFF);
    i64 sh = SYS(222,0,N*P,1,1,fd,OFF);
    CHECK(pv > 0 && sh > 0);
    volatile unsigned char *p = (void *)pv, *s = (void *)sh;
    CHECK(p[31*P+7] == 32 && s[32*P+7] == 33);
    CHECK(SYS(226,pv+31*P,2*P,3,0,0,0) == 0);
    CHECK(SYS(226,sh+32*P,P,3,0,0,0) == 0);
    p[31*P+7] = 202;
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(p[31*P+7] == 202 && p[32*P+7] == 33);
        p[31*P+7] = 203;
        p[32*P+7] = 204;
        s[32*P+7] = 205;
        CHECK(p[31*P+7] == 203 && p[32*P+7] == 204 && src[32*P+7] == 205);
        CHECK(SYS(215,pv,P*64,0,0,0,0) == 0 && p[64*P+7] == 65);
        quit(0);
    }
    int status = -1;
    CHECK(SYS(260,pid,&status,0,0,0,0) == pid && !status);
    CHECK(p[31*P+7] == 202 && s[31*P+7] == 32 && src[32*P+7] == 205);
    CHECK(SYS(233,pv+31*P,2*P,4,0,0,0) == 0);
    CHECK(p[31*P+7] == 32 && p[32*P+7] == 205);
    CHECK(s[64*P+7] == 65 && p[64*P+7] == 65);
    CHECK(SYS(46,fd,OFF+64*P,0,0,0,0) == 0);
    CHECK(SYS(46,fd,OFF+N*P,0,0,0,0) == 0);
    CHECK(!p[64*P+7] && !s[64*P+7] && s[63*P+7] == 64);
    CHECK(SYS(57,fd,0,0,0,0,0) == 0);
    CHECK(SYS(35,-100,name,0,0,0,0) == 0);
    CHECK(SYS(215,seed,N*P,0,0,0,0) == 0);
    CHECK(p[63*P+7] == 64 && s[32*P+7] == 205);
    CHECK(SYS(215,sh,N*P,0,0,0,0) == 0);
    CHECK(SYS(215,pv,N*P,0,0,0,0) == 0);
    SAY(ARCH " file mapping lifetime passed\n");
}

#ifdef __riscv
// Repeated transfers can take the resident window. Exercise a two-page
// buffer and the ordinary short-transfer fallback at an inaccessible page.
static void file_buffers(void) {
    const char path[] = "/tmp/resident-data";
    i64 fd = SYS(56,-100,path,0102,0600,0,0);
    CHECK(fd >= 3);
    i64 dup = SYS(23,fd,0,0,0,0,0);
    CHECK(dup >= 3 && dup != fd);
    i64 map = SYS(222,0,12288,3,0x22,-1,0);
    CHECK(map > 0 && SYS(226,map+8192,4096,0,0,0,0) == 0);
    unsigned char *data = (void *)(map+4095);
    for (int i=0; i<1025; ++i) data[i]=(i*31+7)&255;
    i64 v[] = { (i64)data, 1024, -1, 0, (i64)data+1024, 1 };
    for (int i=0; i<12; ++i) CHECK(SYS(66,fd,v,3,0,0,0)==1025);
    CHECK(SYS(62,dup,0,1,0,0,0)==12300);
    CHECK(SYS(62,dup,0,0,0,0,0)==0);
    for (int i=0; i<12; ++i) {
        for (int j=0; j<1025; ++j) data[j]=0;
        CHECK(SYS(63,fd,data,1025,0,0,0)==1025);
        for (int j=0; j<1025; ++j) CHECK(data[j]==((j*31+7)&255));
    }
    CHECK(SYS(63,dup,data,4,0,0,0)==0);
    v[1]=2;
    v[4]=map+8192;
    CHECK(SYS(66,fd,v,3,0,0,0)==2);
    CHECK(SYS(66,fd,v,3,0,0,0)==2);
    CHECK(SYS(62,dup,0,1,0,0,0)==12304);
    CHECK(SYS(62,fd,0,0,0,0,0)==0);
    CHECK(SYS(63,dup,data,8,0,0,0)==8);
    CHECK(SYS(63,dup,map+8190,4,0,0,0)==2);
    CHECK(SYS(63,fd,map+8192,2,0,0,0)==-14);
    CHECK(SYS(62,fd,0,1,0,0,0)==10);
    // Preserve the shared seek position over scalar and vectored requests.
    unsigned char src[8] = { 3, 5, 7, 11, 13, 17, 19, 23 }, dst[8];
    i64 put[4] = { (i64)src,3,(i64)(src+3),5 };
    i64 get[4] = { (i64)dst,5,(i64)(dst+5),3 };
    for (i64 n=0; n<40; ++n) {
        src[0] = (unsigned char)n;
        CHECK(SYS(68,fd,src,8,4093,0,0)==8);
        CHECK(SYS(69,dup,get,2,4093,0,0)==8);
        for (int k=0;k<8;k++) CHECK(src[k]==dst[k]);
        src[1] = (unsigned char)(n+9);
        CHECK(SYS(70,dup,put,2,8189,0,0)==8);
        CHECK(SYS(67,fd,dst,8,8189,0,0)==8);
        for (int k=0;k<8;k++) CHECK(src[k]==dst[k]);
    }
    CHECK(SYS(67,fd,dst,8,-1,0,0)==-22);
    CHECK(SYS(62,dup,0,1,0,0,0)==10);
    CHECK(SYS(62,fd,4093,0,0,0,0)==4093);
    CHECK(SYS(65,dup,get,2,0,0,0)==8);
    // Guard bytes, aligned blocks, unaligned edges and a final byte
    // immediately before a PROT_NONE page.
    unsigned char *block = (void *)(map+4096);
    for (int i=0; i<4096; ++i) block[i]=(i*37+3)&255;
    CHECK(SYS(68,fd,block,4096,0,0,0)==4096);
    for (int n=1; n<=136; ++n) {
        int start=4096-n;
        block[start-1]=0xa7;
        for (int i=start; i<4096; ++i) block[i]=0xcc;
        CHECK(SYS(67,dup,block+start,n,start,0,0)==n);
        CHECK(block[start-1]==0xa7);
        for (int i=start; i<4096; ++i) CHECK(block[i]==((i*37+3)&255));
    }
    for (int i=0; i<4096; ++i) block[i]=0;
    CHECK(SYS(67,dup,block,4096,0,0,0)==4096);
    for (int i=0; i<4096; ++i) CHECK(block[i]==((i*37+3)&255));
    // The preflight covers every page, including a fault at the very end.
    unsigned char *wide=(void *)map;
    for (int k=0;k<8192;k++) wide[k]=(k*5+21)&255;
    for (int i=0;i<37;i++) {
        CHECK(SYS(68,fd,map,8192,0,0,0)==8192);
        wide[0]=wide[4095]=wide[4096]=wide[8191]=0;
        CHECK(SYS(67,dup,map,8192,0,0,0)==8192);
        CHECK(wide[0]==21 && wide[4095]==16 && wide[4096]==21 && wide[8191]==16);
    }
    CHECK(SYS(67,dup,map,8193,0,0,0)==8192);
    for (int k=0;k<8192;k++) CHECK(wide[k]==((k*5+21)&255));
    CHECK(SYS(62,fd,0,1,0,0,0)==4101);
    CHECK(SYS(215,map,12288,0,0,0,0)==0);
    CHECK(SYS(57,dup,0,0,0,0,0)==0);
    CHECK(SYS(57,fd,0,0,0,0,0)==0);
    CHECK(SYS(35,-100,path,0,0,0,0)==0);
    SAY("RV file buffers passed\n");
}
#endif


void _start(void) {
    heap_guard();
    leader_exit();
    stack_lifetime();
    many_workers();
    file_mapping_lifetime();
#ifdef __riscv
    file_buffers();
    wide_private();
    discard_private();
    zero_stores();
    thread_state();
#endif
    guarded_stacks();
    vm_range();
#ifdef __loongarch__
    parked_roots();
    large_private();
#endif
    accounting();
    quit(0);
}
