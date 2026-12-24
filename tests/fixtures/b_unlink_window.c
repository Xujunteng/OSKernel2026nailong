// SPDX-License-Identifier: GPL-3.0-only
// 独立测试镜像。每次检查实际文件内容，不依赖性能测试和计时结果。
#include "a_wait_guest.h"

static const char path[] = "/tmp/hold";
static const char alias[] = "/tmp/twin";
static const char warm[] = "/tmp/free";

static i64 create(const char *file, char byte) {
    i64 fd = SYS(56, -100, file, 0302, 0600, 0, 0);
    CHECK(fd >= 0);
    CHECK(SYS(64, fd, &byte, 1, 0, 0, 0) == 1);
    return fd;
}

static void drop(i64 fd) {
    CHECK(SYS(57, fd, 0, 0, 0, 0, 0) == 0);
}

static void remove_name(const char *file) {
    CHECK(SYS(35, -100, file, 0, 0, 0, 0) == 0);
}

static void verify(i64 fd, char value) {
    char c = 0;
    CHECK(SYS(67, fd, &c, 1, 0, 0, 0) == 1 && c == value);
}

void _start(void) {
    for (int i = 1; i <= 96; i++) {
        drop(create(warm, 'w'));
        drop(create(path, i));
        remove_name(warm);
        // 删除后一条 openat 新增了持有者，不能沿用“无人持有”。
        i64 old = SYS(56, -100, path, 0, 0, 0, 0);
        CHECK(old >= 0);
        remove_name(path);
        CHECK(SYS(56, -100, path, 0, 0, 0, 0) == -2);
        i64 other = create(path, 'z');
        verify(old, i);
        verify(other, 'z');
        drop(old);
        drop(other);
        remove_name(path);
    }
    // 只留下子进程的私有表持有旧对象。用管道确认同名重建已经完成。
    int sync[2];
    CHECK(SYS(59, sync, 0, 0, 0, 0, 0) == 0);
    i64 fd = create(path, 'p');
    i64 pid = SYS(220, 17, 0, 0, 0, 0, 0);
    CHECK(pid >= 0);
    if (pid == 0) {
        char ready;
        drop(sync[1]);
        CHECK(SYS(63, sync[0], &ready, 1, 0, 0, 0) == 1 && ready == 'r');
        verify(fd, 'p');
        drop(fd);
        drop(sync[0]);
        quit(0);
    }
    drop(fd);
    drop(sync[0]);
    remove_name(path);
    drop(create(path, 'q'));
    CHECK(SYS(64, sync[1], "r", 1, 0, 0, 0) == 1);
    drop(sync[1]);
    reap(pid);
    CHECK(SYS(37, -100, path, -100, alias, 0, 0) == 0);
    remove_name(path);
    fd = SYS(56, -100, alias, 0, 0, 0, 0);
    CHECK(fd >= 0);
    verify(fd, 'q');
    drop(fd);
    remove_name(alias);

    // 映射先不触页。关闭并删除，再创建同名文件后才读旧映射。
    fd = create(path, 'a');
    volatile char *view = (void *)SYS(222, 0, 4096, 3, 1, fd, 0);
    CHECK((i64)view > 0);
    drop(fd);
    remove_name(path);
    fd = create(path, 'b');
    CHECK(view[0] == 'a');
    view[0] = 'c';
    verify(fd, 'b');
    CHECK(SYS(215, view, 4096, 0, 0, 0, 0) == 0);
    drop(fd);
    remove_name(path);
    SAY(ARCH " unlink window checks passed\n");
    quit(0);
}
