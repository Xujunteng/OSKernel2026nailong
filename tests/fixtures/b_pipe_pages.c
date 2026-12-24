// SPDX-License-Identifier: GPL-3.0-only
// Independent pipe regression. No timing measurement or contest executables.
#include "a_wait_guest.h"

enum { P = 4096, MAX = 16 * P };
#define READ(f,p,n) SYS(63, f, p, n, 0, 0, 0)
#define WRITE(f,p,n) SYS(64, f, p, n, 0, 0, 0)
#define CLOSE(f) CHECK(SYS(57, f, 0, 0, 0, 0, 0) == 0)
#define PIPE(f) CHECK(SYS(59, f, 0, 0, 0, 0, 0) == 0)

static volatile unsigned char in[MAX + 2 * P] __attribute__((aligned(P)));
static unsigned char out[MAX + P] __attribute__((aligned(P)));
static volatile int caught;
static void handler(int sig) { caught = sig; }
static unsigned char byte_at(int i, int step) {
    return (unsigned char)(17 * i + (i >> 8) + step * 37);
}

static void pages(void) {
    int data[2], command[2];
    PIPE(data);
    PIPE(command);
    int alias = 21;
    CHECK(SYS(24, data[0], alias, 0, 0, 0, 0) == alias);
    CLOSE(data[0]);
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        CLOSE(alias);
        CLOSE(command[1]);
    } else {
        CLOSE(data[1]);
        CLOSE(command[0]);
    }
    const int offsets[] = { 0, 1, 16, 128, P - 1 };
    for (int k = 0; k < 15; ++k) {
        int count = k < 5 ? P : k < 10 ? 3 * P : MAX;
        int shift = offsets[k % 5];
        unsigned char seq = (unsigned char)(k + 1);
        if (!pid) {
            unsigned char marker;
            CHECK(READ(command[0], &marker, 1) == 1 && marker == seq);
            for (int i = 0; i < count; ++i) out[i + shift] = byte_at(i, k);
            pause_ms(2);
            CHECK(WRITE(data[1], out + shift, count) == count);
            continue;
        }
        volatile unsigned char *dst = in + P + shift;
        for (int j = 0; j < count; j += P) dst[j] = 0;
        dst[count - 1] = 0;
        dst[-1] = 0x38;
        dst[count] = 0x9b;
        CHECK(WRITE(command[1], &seq, 1) == 1);
        CHECK(READ(alias, dst, count) == count);
        for (int i = 0; i < count; ++i) CHECK(dst[i] == byte_at(i, k));
        CHECK(dst[-1] == 0x38 && dst[count] == 0x9b);
    }
    if (!pid) {
        CLOSE(data[1]);
        CLOSE(command[0]);
        quit(0);
    }
    CHECK(READ(alias, in, MAX) == 0);
    CLOSE(alias);
    CLOSE(command[1]);
    reap(pid);
}

// 先填满管道。写者用别名提交下一批数据，读者延后取走第一批。
// 依次检查满队列后的整批写入、跨页偏移、字节顺序和 EOF。
static void blocked_writer(void) {
    int f[2];
    PIPE(f);
    const int alias = 23;
    CHECK(SYS(24, f[1], alias, 0, 0, 0, 0) == alias);
    CLOSE(f[1]);
    for (int i = 0; i < MAX; ++i) out[i] = byte_at(i, 40);
    CHECK(WRITE(alias, out, MAX) == MAX);
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        CLOSE(alias);
        pause_ms(15);
        for (int seq = 40; seq <= 41; ++seq) {
            in[15] = 0x73;
            in[MAX + 16] = 0x27;
            CHECK(READ(f[0], in + 16, MAX) == MAX);
            for (int i = 0; i < MAX; ++i) CHECK(in[i + 16] == byte_at(i, seq));
            CHECK(in[15] == 0x73 && in[MAX + 16] == 0x27);
        }
        CHECK(READ(f[0], in, P) == 0);
        CLOSE(f[0]);
        quit(0);
    }
    CLOSE(f[0]);
    for (int i = 0; i < MAX; ++i) out[i + 16] = byte_at(i, 41);
    CHECK(WRITE(alias, out + 16, MAX) == MAX);
    CLOSE(alias);
    reap(pid);
}

static void interruption(void) {
    int f[2];
    PIPE(f);
    i64 action[4] = {(i64)handler};
    CHECK(SYS(134, 10, action, 0, 8, 0, 0) == 0);
    i64 parent = SYS(172, 0, 0, 0, 0, 0, 0);
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (!pid) {
        CLOSE(f[0]);
        pause_ms(15);
        CHECK(SYS(129, parent, 10, 0, 0, 0, 0) == 0);
        pause_ms(15);
        CHECK(WRITE(f[1], "end", 3) == 3);
        CLOSE(f[1]);
        quit(0);
    }
    CLOSE(f[1]);
    in[3] = 0x99;
    CHECK(READ(f[0], in, MAX) == -4 && caught == 10);
    CHECK(READ(f[0], in, MAX) == 3);
    CHECK(in[0] == 'e' && in[1] == 'n' && in[2] == 'd' && in[3] == 0x99);
    CHECK(READ(f[0], in, MAX) == 0);
    CLOSE(f[0]);
    reap(pid);
}

static void protection(void) {
    int f[2];
    PIPE(f);
    i64 mem = SYS(222, 0, 2 * P, 3, 0x22, -1, 0);
    CHECK(mem > 0);
    volatile unsigned char *ptr = (volatile unsigned char *)mem;
    ptr[0] = 0x28;
    ptr[P] = 0x39;
    CHECK(SYS(226, mem, P, 1, 0, 0, 0) == 0);
    for (int i = 0; i < 2 * P; ++i) out[i] = byte_at(i, 23);
    CHECK(WRITE(f[1], out, 2 * P) == 2 * P);
    CHECK(READ(f[0], ptr, 2 * P) == -14);
    CHECK(ptr[0] == 0x28 && ptr[P] == 0x39);
    CHECK(SYS(226, mem, P, 3, 0, 0, 0) == 0);
    CHECK(READ(f[0], ptr, 2 * P) == 2 * P);
    for (int i = 0; i < 2 * P; ++i) CHECK(ptr[i] == byte_at(i, 23));
    CHECK(!SYS(215, mem, 2 * P, 0, 0, 0, 0));
    CLOSE(f[1]);
    CLOSE(f[0]);
}

void _start(void) {
    pages();
    SAY(ARCH " 15 pipe reads with guard bytes passed\n");
    blocked_writer();
    SAY(ARCH " pipe writer FIFO and EOF passed\n");
    interruption();
    SAY(ARCH " full-page EINTR, short prefix and EOF passed\n");
    protection();
    SAY(ARCH " pipe protection and retry passed\n");
    quit(0);
}
