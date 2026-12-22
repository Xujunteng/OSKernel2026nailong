// SPDX-License-Identifier: GPL-3.0-only
// Independent supervisor for a synthetic image. Timings are observations,
// never thresholds. All transfers are checked before reporting their cost.
#include "a_wait_guest.h"

enum { PAGE = 4096, BLOCK = 16 * PAGE };
static unsigned char src[BLOCK] __attribute__((aligned(PAGE)));
static unsigned char dst[BLOCK+PAGE] __attribute__((aligned(PAGE)));

asm(".pushsection .rodata.probe,\"a\"\n"
    ".balign 4096\n"
    ".global read_only_page\n"
    "read_only_page: .byte 0x5a\n"
    ".zero 4095\n"
    ".popsection\n");
extern volatile unsigned char read_only_page[];

static void report(const char *name, i64 start, int count) {
    i64 ns = (now(1) - start) / count;
    char buf[80];
    int end = 0;
    while (name[end]) { buf[end] = name[end]; end++; }
    buf[end++] = ' ';
    int pos = end;
    do { buf[pos++] = '0' + ns % 10; ns /= 10; } while (ns);
    for (int i = end, j = pos - 1; i < j; i++, j--) {
        char c = buf[i];
        buf[i] = buf[j];
        buf[j] = c;
    }
    buf[pos++] = '\n';
    CHECK(SYS(64, 1, buf, pos, 0, 0, 0) == pos);
}

static void close_fd(int fd) {
    CHECK(!SYS(57, fd, 0, 0, 0, 0, 0));
}

static void expect_signal(volatile unsigned char *page, int signal) {
    i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(child >= 0);
    if (!child) {
        (void) *page;
        quit(1);
    }
    int status = -1;
    CHECK(SYS(260, child, &status, 0, 0, 0, 0) == child);
    CHECK((status & 127) == signal);
}

static void mappings(int fd) {
    for (int i = 0; i < BLOCK; i++) src[i] = (unsigned char)(i/PAGE + 1);
    CHECK(SYS(64, fd, src, BLOCK, 0, 0, 0) == BLOCK);
    i64 base = SYS(222, 0, BLOCK, 1, 2, fd, 0);
    CHECK(base > 0);
    volatile unsigned char *p = (volatile unsigned char *)base;
    CHECK(!SYS(226, p+4*PAGE, PAGE, 0, 0, 0, 0));
    CHECK(p[0] == 1 && p[3*PAGE] == 4);
    expect_signal(p+4*PAGE, 11);
    CHECK(!SYS(226, p+4*PAGE, PAGE, 1, 0, 0, 0));
    CHECK(p[4*PAGE] == 5 && p[15*PAGE] == 16);
    i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(child >= 0);
    if (!child) {
        CHECK(!SYS(226, p+PAGE, PAGE, 3, 0, 0, 0));
        p[PAGE] = 0xab;
        CHECK(!SYS(226, read_only_page, PAGE, 3, 0, 0, 0));
        read_only_page[0] = 0xcd;
        CHECK(read_only_page[0] == 0xcd && p[PAGE] == 0xab);
        quit(0);
    }
    reap(child);
    CHECK(read_only_page[0] == 0x5a && p[PAGE] == 2);
    CHECK(SYS(67, fd, dst, 1, PAGE, 0, 0) == 1 && dst[0] == 2);
    CHECK(!SYS(46, fd, 8*PAGE, 0, 0, 0, 0));
    CHECK(p[7*PAGE] == 8);
    expect_signal(p+8*PAGE, 7);
    CHECK(!SYS(215, p, BLOCK, 0, 0, 0, 0));

    // Require many address-space tag wraparounds without reusing stale
    // writable leaves. The VFS may not store into a protected neighbor.
    base = SYS(222, 0, PAGE*2, 3, 0x22, -1, 0);
    CHECK(base > 0);
    p = (volatile unsigned char *)base;
    p[PAGE] = 0x17;
    for (int k = 0; k < 1100; k++) {
        CHECK(!SYS(226, p+PAGE, PAGE, 1, 0, 0, 0));
        CHECK(SYS(80, fd, p+PAGE, 0, 0, 0, 0) == -14);
        CHECK(p[PAGE] == 0x17);
        CHECK(!SYS(226, p+PAGE, PAGE, 3, 0, 0, 0));
        p[PAGE] = 0x17;
    }
    CHECK(!SYS(215, p, PAGE*2, 0, 0, 0, 0));
}

static void write_pages(void) {
    const int bytes = 4 * PAGE;
    unsigned char *p = (void *)SYS(222, 0, 5*PAGE, 3, 0x22, -1, 0);
    CHECK((i64)p > 0);
    for (int j = 0; j < 5*PAGE; j++) p[j] = (unsigned char)(j*19 + j/PAGE);
    CHECK(!SYS(226, p, 5*PAGE, 1, 0, 0, 0));
    const char *path = "/tmp/test-write-pages";
    int fd = SYS(56, -100, path, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    CHECK(SYS(64, fd, p+31, bytes, 0, 0, 0) == bytes);
    CHECK(!SYS(226, p+bytes, PAGE, 0, 0, 0, 0));
    CHECK(SYS(64, fd, p+31, bytes, 0, 0, 0) == bytes-31);
    CHECK(SYS(62, fd, 0, 1, 0, 0, 0) == bytes*2-31);
    CHECK(!SYS(62, fd, 0, 0, 0, 0, 0));
    CHECK(SYS(63, fd, dst, bytes*2, 0, 0, 0) == bytes*2-31);
    for (int j = 0; j < bytes*2-31; j++) {
        int offset = j%bytes+31;
        CHECK(dst[j] == (unsigned char)(offset*19 + offset/PAGE));
    }
    close_fd(fd);
    CHECK(!SYS(35, -100, path, 0, 0, 0, 0));
    CHECK(!SYS(215, p, 5*PAGE, 0, 0, 0, 0));
}

static void files(void) {
    int fd = SYS(56, -100, "/tmp/f", 0102|01000, 0600, 0, 0);
    CHECK(fd >= 3);
    mappings(fd);
    i64 start = now(1);
    for (int i = 0; i < 512; i++) {
        i64 stat[16];
        CHECK(!SYS(80, fd, stat, 0, 0, 0, 0));
        CHECK(stat[6] == 8*PAGE);
    }
    report(ARCH " fstat ns", start, 512);
    CHECK(!SYS(62, fd, 0, 0, 0, 0, 0));
    for (int i = 0; i < 8; i++)
        CHECK(SYS(64, fd, src, BLOCK, 0, 0, 0) == BLOCK);
    start = now(1);
    for (int i = 0; i < 32; i++) {
        i64 p = SYS(222, 0, 8*BLOCK, 1, 2, fd, 0);
        CHECK(p > 0);
        for (int j = 0; j < 8*BLOCK; j += PAGE)
            CHECK(*(volatile unsigned char *)(p+j) == j/PAGE%16+1);
        CHECK(!SYS(215, p, 8*BLOCK, 0, 0, 0, 0));
    }
    report(ARCH " mmap512k ns", start, 32);
    close_fd(fd);
    CHECK(!SYS(35, -100, "/tmp/f", 0, 0, 0, 0));
}

static void ring(int n, int trips, const char *name) {
    i64 children[32];
    int pipe[32][2];
    for (int i = 0; i < n; i++) CHECK(!SYS(59, pipe[i], 0, 0, 0, 0, 0));
    for (int i = 1; i < n; i++) {
        i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
        CHECK(child >= 0);
        if (!child) {
            src[0] = i;
            for (int k = 0; k < trips; k++) {
                int value = -1;
                CHECK(SYS(63, pipe[i][0], &value, 4, 0, 0, 0) == 4);
                CHECK(value == k+i-1 && src[0] == i);
                value++;
                CHECK(SYS(64, pipe[(i+1)%n][1], &value, 4, 0, 0, 0) == 4);
            }
            quit(0);
        }
        children[i] = child;
    }
    i64 start = now(1);
    for (int k = 0; k < trips; k++) {
        int value = k;
        CHECK(SYS(64, pipe[1][1], &value, 4, 0, 0, 0) == 4);
        CHECK(SYS(63, pipe[0][0], &value, 4, 0, 0, 0) == 4);
        CHECK(value == k+n-1);
    }
    report(name, start, n*trips);
    for (int i = 1; i < n; i++) reap(children[i]);
    for (int i = 0; i < n; i++) {
        close_fd(pipe[i][0]);
        close_fd(pipe[i][1]);
    }
}

static void path_window(void) {
    const char *a = "/tmp/window-a", *b = "/tmp/window-b";
    const char *names[] = { "/tmp/window-a/x", "/tmp/window-a/z", "/tmp/window-b/x" };
    i64 st[16];
    CHECK(!SYS(34, -100, a, 0700, 0, 0, 0));
    CHECK(!SYS(34, -100, b, 0700, 0, 0, 0));
    for (int i = 0; i < 24; i++) {
        const char *name = names[i % 3];
        int fd = SYS(56, -100, name, 0302, 0600, 0, 0);
        CHECK(fd >= 3);
        close_fd(fd);
        fd = SYS(56, -100, name, 02000000, 0, 0, 0);
        CHECK(fd >= 3);
        CHECK(SYS(25, fd, 1, 0, 0, 0, 0) == 1); // F_GETFD, FD_CLOEXEC
        CHECK(SYS(64, fd, name, 1, 0, 0, 0) == -9);
        close_fd(fd);
        CHECK(!SYS(35, -100, name, 0, 0, 0, 0));
        CHECK(SYS(56, -100, name, 0, 0, 0, 0) == -2);
    }
    int fd = SYS(56, -100, names[0], 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    close_fd(fd);
    CHECK(SYS(56, -100, "/tmp/window-a/.", 0302, 0600, 0, 0) < 0);
    CHECK(SYS(56, fd, "z", 0302, 0600, 0, 0) == -9);
    // Relative leaves must follow chdir, even if the last leaf is identical.
    CHECK(!SYS(49, a, 0, 0, 0, 0, 0));
    fd = SYS(56, -100, "z", 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    close_fd(fd);
    CHECK(!SYS(49, b, 0, 0, 0, 0, 0));
    fd = SYS(56, -100, "z", 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    close_fd(fd);
    CHECK(!SYS(35, -100, "z", 0, 0, 0, 0));
    CHECK(!SYS(79, -100, names[1], st, 0, 0, 0));
    CHECK(SYS(79, -100, "z", st, 0, 0, 0) == -2);
    CHECK(!SYS(49, "/", 0, 0, 0, 0, 0));
    for (int i = 0; i < 2; i++) CHECK(!SYS(35, -100, names[i], 0, 0, 0, 0));
    CHECK(!SYS(35, -100, a, 0x200, 0, 0, 0));
    CHECK(!SYS(35, -100, b, 0x200, 0, 0, 0));
}

// Exercise all three entry points on the same live inode. This also checks
// that a cache hit never relaxes copyout permissions or follows a stale name.
static void metadata(void) {
    const char path[] = "/tmp/guest-stat";
    int fd = SYS(56, -100, path, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    int alias = SYS(23, fd, 0, 0, 0, 0, 0);
    CHECK(alias >= 3);
    i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(child >= 0);
    if (!child) {
        CHECK(!SYS(46, alias, PAGE+1, 0, 0, 0, 0));
        CHECK(!SYS(52, alias, 0640, 0, 0, 0, 0));
        quit(0);
    }
    reap(child);
    i64 st[16], named[16], sx[32];
    CHECK(!SYS(80, fd, st, 0, 0, 0, 0));
    CHECK(st[6] == PAGE+1 && (st[2] & 0777) == 0640);
    CHECK(!SYS(79, -100, path, named, 0, 0, 0));
    for (int i = 0; i < 16; i++) CHECK(st[i] == named[i]);
    CHECK(!SYS(79, alias, "", named, 0x1000, 0, 0));
    for (int i = 0; i < 16; i++) CHECK(st[i] == named[i]);
    CHECK(!SYS(291, -100, path, 0x800, 0x7ff, sx, 0));
    CHECK(sx[4] == st[1] && sx[5] == st[6] && sx[6] == st[8]);
    CHECK(!SYS(291, alias, "", 0x1800, 0x7ff, sx, 0));
    CHECK(sx[4] == st[1] && sx[5] == st[6]);
    CHECK(SYS(291, -100, path, 0, 0x80000000U, sx, 0) == -22);
    CHECK(SYS(79, -100, path, st, 0x6000, 0, 0) == -22);
    CHECK(SYS(79, -100, path, read_only_page, 0, 0, 0) == -14);
    // The pathname may overlap an unaligned output buffer.
    for (unsigned i = 0; i < sizeof(path); i++) dst[1+i] = path[i];
    dst[0] = 0x77;
    dst[129] = 0x33;
    CHECK(!SYS(79, -100, dst+1, dst+1, 0, 0, 0));
    for (int i = 0; i < 128; i++) CHECK(dst[1+i] == ((unsigned char *)st)[i]);
    CHECK(dst[0] == 0x77 && dst[129] == 0x33);
    i64 start = SYS(222, 0, PAGE*2, 3, 0x22, -1, 0);
    CHECK(start > 0);
    volatile unsigned char *p = (volatile unsigned char *)start;
    p[PAGE] = 0x5a;
    CHECK(!SYS(226, p+PAGE, PAGE, 1, 0, 0, 0));
    CHECK(SYS(79, -100, path, p+PAGE-8, 0, 0, 0) == -14);
    CHECK(SYS(291, -100, path, 0, 0x7ff, p+PAGE-8, 0) == -14);
    CHECK(p[PAGE] == 0x5a);
    CHECK(!SYS(226, p+PAGE, PAGE, 3, 0, 0, 0));
    CHECK(!SYS(79, -100, path, p+PAGE-8, 0, 0, 0));
    for (int i = 0; i < 128; i++) CHECK(p[PAGE-8+i] == ((unsigned char *)st)[i]);
    CHECK(!SYS(215, p, PAGE*2, 0, 0, 0, 0));
    CHECK(!SYS(35, -100, path, 0, 0, 0, 0));
    CHECK(SYS(79, -100, path, named, 0, 0, 0) == -2);
    int fresh = SYS(56, -100, path, 0302, 0600, 0, 0);
    CHECK(fresh >= 3);
    CHECK(!SYS(79, -100, path, named, 0, 0, 0));
    CHECK(named[1] != st[1] && named[6] == 0);
    CHECK(!SYS(80, alias, st, 0, 0, 0, 0));
    CHECK(st[6] == PAGE+1 && (st[2] >> 32) == 0);
    close_fd(fresh);
    close_fd(alias);
    close_fd(fd);
    CHECK(!SYS(35, -100, path, 0, 0, 0, 0));
    SAY(ARCH " live metadata checks passed\n");
}

static void names(void) {
    const char *file = "/tmp/test-resident";
    for (int n = 0; n < 64; n++) {
        int fd = SYS(56, -100, file, 01101, 0600, 0, 0);
        CHECK(fd >= 3);
        CHECK(SYS(64, fd, src, 128, 0, 0, 0) == 128);
        close_fd(fd);
        CHECK(!SYS(35, -100, file, 0, 0, 0, 0));
    }
    int fd = SYS(56, -100, file, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    CHECK(SYS(56, -100, file, 0302, 0600, 0, 0) == -17);
    CHECK(SYS(64, fd, src, PAGE, 0, 0, 0) == PAGE);
    int other = SYS(23, fd, 0, 0, 0, 0, 0);
    CHECK(other >= 3);
    close_fd(fd);
    CHECK(!SYS(35, -100, file, 0, 0, 0, 0));
    CHECK(SYS(35, -100, file, 0, 0, 0, 0) == -2);
    fd = SYS(56, -100, file, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    i64 st[16];
    CHECK(!SYS(80, fd, st, 0, 0, 0, 0) && st[6] == 0);
    CHECK(!SYS(80, other, st, 0, 0, 0, 0) && st[6] == PAGE);
    close_fd(other);
    close_fd(fd);
    CHECK(!SYS(35, -100, file, 0, 0, 0, 0));
    // A pathname spanning two pages goes through the normal path walk.
    char *split = (char *)dst + PAGE - 5;
    for (unsigned n = 0; n < sizeof("/tmp/test-resident"); n++) split[n] = file[n];
    fd = SYS(56, -100, split, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    close_fd(fd);
    CHECK(!SYS(35, -100, file, 0, 0, 0, 0));
    // Anonymous names may be readable without being writable. The
    // supervisor must recheck protection on every use and fall back to
    // the full copy if the terminating NUL is in another page.
    char *mapped = (char *)SYS(222, 0, PAGE * 2, 3, 0x22, -1, 0);
    CHECK((i64)mapped > 0);
    const char path[] = "/tmp/test-mapped-name";
    char *cross = mapped + PAGE - 3;
    for (unsigned n = 0; n < sizeof(path); n++) {
        mapped[n] = path[n];
        cross[n] = path[n];
    }
    CHECK(!SYS(226, mapped, PAGE, 0, 0, 0, 0));
    CHECK(SYS(56, -100, mapped, 0302, 0600, 0, 0) == -14);
    CHECK(!SYS(226, mapped, PAGE, 1, 0, 0, 0));
    fd = SYS(56, -100, mapped, 0302, 0600, 0, 0);
    CHECK(fd >= 3);
    close_fd(fd);
    CHECK(!SYS(226, mapped + PAGE, PAGE, 0, 0, 0, 0));
    CHECK(SYS(35, -100, cross, 0, 0, 0, 0) == -14);
    CHECK(SYS(56, -100, mapped, 0302, 0600, 0, 0) == -17);
    CHECK(!SYS(226, mapped + PAGE, PAGE, 1, 0, 0, 0));
    CHECK(!SYS(35, -100, cross, 0, 0, 0, 0));
    CHECK(SYS(35, -100, mapped, 0, 0, 0, 0) == -2);
    CHECK(!SYS(215, mapped, PAGE * 2, 0, 0, 0, 0));
}

static volatile int hits, change_return;
static volatile i64 sender;
static void receive(int signo, int *info, i64 *uc) {
    CHECK(signo == 10 && info[0] == 10 && info[2] == 0 && info[4] == sender);
    hits++;
    if (change_return) {
        // mcontext begins 176 bytes from uc. LA also stores r0 after PC.
#ifdef __riscv
        i64 *result = uc + 22 + 10;
#else
        i64 *result = uc + 22 + 1 + 4;
#endif
        CHECK(*result == 0);
        *result = 77;
    }
}

static void signals(void) {
    sender = SYS(172, 0, 0, 0, 0, 0, 0);
    i64 action[4] = {(i64)receive, 4}, old[4];
    CHECK(!SYS(134, 10, action, 0, 8, 0, 0));
    change_return = 1;
    for (int i = 1; i <= 256; i++) {
        CHECK(SYS(129, sender, 10, 0, 0, 0, 0) == 77);
        CHECK(hits == i);
    }
    change_return = 0;
    i64 mask = 1 << 9;
    CHECK(!SYS(135, 0, &mask, 0, 8, 0, 0));
    CHECK(!SYS(129, sender, 10, 0, 0, 0, 0));
    CHECK(!SYS(129, sender, 10, 0, 0, 0, 0) && hits == 256);
    CHECK(!SYS(135, 1, &mask, 0, 8, 0, 0) && hits == 257);
    action[1] |= 0x80000000UL; // SA_RESETHAND
    CHECK(!SYS(134, 10, action, 0, 8, 0, 0));
    CHECK(!SYS(129, sender, 10, 0, 0, 0, 0) && hits == 258);
    CHECK(!SYS(134, 10, 0, old, 8, 0, 0) && old[0] == 0);
}

// After waking a blocked reader the writer does not trap voluntarily.
// A new normal peer must receive a quantum even in an inline write.
static void wake_reader(void) {
    int fds[2];
    CHECK(!SYS(59, fds, 0, 0, 0, 0, 0));
    i64 addr = SYS(222, 0, PAGE, 3, 0x21, -1, 0);
    CHECK(addr > 0);
    volatile int *seen = (volatile int *)addr;
    *seen = 0;
    i64 child = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(child >= 0);
    if (!child) {
        int value = 0;
        *seen = 1;
        CHECK(SYS(63, fds[0], &value, 4, 0, 0, 0) == 4);
        *seen = value;
        quit(0);
    }
    int value = 123;
    pause_ms(25);
    CHECK(*seen == 1);
    CHECK(SYS(64, fds[1], &value, 4, 0, 0, 0) == 4);
    for (int i = 0; i < 100000000 && *seen == 1; i++) {}
    CHECK(*seen == value);
    reap(child);
    close_fd(fds[0]);
    close_fd(fds[1]);
    CHECK(!SYS(215, addr, PAGE, 0, 0, 0, 0));
}

// Adjacent virtual pages can reside in disjoint COW frames. An invalid
// first page must leave a pipe untouched, even if the rest is writable.
static void pipe_pages(void) {
    int fd[2];
    CHECK(!SYS(59,fd,0,0,0,0,0));
    i64 map = SYS(222,0,BLOCK+PAGE,3,0x22,-1,0);
    CHECK(map > 0);
    unsigned char *p = (unsigned char *)map;
    for (int i=0; i<BLOCK+PAGE; i++) p[i]=(unsigned char)(i*43+7);
    i64 pid = SYS(220,17,0,0,0,0,0);
    CHECK(pid>=0);
    if (!pid) {
        close_fd(fd[0]);
        for (int off=3; off<=16; off+=13) {
            p[off]=(unsigned char)off;
            p[off+BLOCK-1]=(unsigned char)~off;
            CHECK(SYS(64,fd[1],p+off,BLOCK,0,0,0)==BLOCK);
            p[off]=(unsigned char)(off*43+7);
            p[off+BLOCK-1]=(unsigned char)((off+BLOCK-1)*43+7);
        }
        close_fd(fd[1]);
        quit(0);
    }
    close_fd(fd[1]);
    CHECK(!SYS(226,p,PAGE,1,0,0,0));
    CHECK(SYS(63,fd[0],p+16,BLOCK,0,0,0)==-14);
    CHECK(p[3]==(unsigned char)(3*43+7));
    CHECK(!SYS(226,p,PAGE,3,0,0,0));
    for (int off=3; off<=16; off+=13) {
        unsigned char guard=p[BLOCK+16];
        CHECK(SYS(63,fd[0],p+16,BLOCK,0,0,0)==BLOCK);
        CHECK(p[16]==(unsigned char)off && p[BLOCK+15]==(unsigned char)~off);
        for (int i=1; i<BLOCK-1; i++) CHECK(p[i+16]==(unsigned char)((off+i)*43+7));
        CHECK(p[BLOCK+16]==guard && p[15]==(unsigned char)(15*43+7));
    }
    CHECK(SYS(63,fd[0],p,1,0,0,0)==0);
    close_fd(fd[0]);
    reap(pid);

    // A fault after a complete first page returns the prefix. Retrying
    // must deliver the second page exactly once, with no silent skip.
    CHECK(!SYS(59,fd,0,0,0,0,0));
    for (int i=0; i<2*PAGE; i++) src[i]=(unsigned char)(i/PAGE+2);
    CHECK(SYS(64,fd[1],src,PAGE*2,0,0,0)==PAGE*2);
    close_fd(fd[1]);
    CHECK(!SYS(226,p+PAGE,PAGE,1,0,0,0));
    CHECK(SYS(63,fd[0],p,PAGE*2,0,0,0)==PAGE);
    CHECK(!SYS(226,p+PAGE,PAGE,3,0,0,0));
    CHECK(SYS(63,fd[0],p+PAGE,PAGE,0,0,0)==PAGE);
    for (int i=0; i<2*PAGE; i++) CHECK(p[i]==src[i]);
    CHECK(!SYS(63,fd[0],p,PAGE,0,0,0));
    close_fd(fd[0]);
    CHECK(!SYS(215,p,BLOCK+PAGE,0,0,0,0));
}

void _start(void) {
    files();
    pipe_pages();
    names();
    metadata();
    path_window();
    write_pages();
    signals();
    wake_reader();
    int pipe[2];
    CHECK(!SYS(59, pipe, 0, 0, 0, 0, 0));
    for (int i = 0; i < BLOCK; i++) src[i] = (unsigned char)(i*3);
    for (int k = 0; k < 16; k++) {
        src[10] = k;
        CHECK(SYS(64, pipe[1], src, BLOCK, 0, 0, 0) == BLOCK);
        CHECK(SYS(63, pipe[0], dst+16, BLOCK, 0, 0, 0) == BLOCK);
        for (int i = 0; i < BLOCK; i++) CHECK(dst[16+i] == src[i]);
    }
    close_fd(pipe[0]);
    close_fd(pipe[1]);
    ring(2, 128, ARCH " ring2 ns/hop");
    ring(32, 8, ARCH " ring32 ns/hop");
    SAY(ARCH " resident checks passed\n");
    quit(0);
}
