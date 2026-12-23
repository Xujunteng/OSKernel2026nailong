// SPDX-License-Identifier: GPL-3.0-only
// 连续创建可回收线程，创建阶段不 join、不让出、不重试。
// 线程退出和新线程登记会竞争 musl 的线程链表锁。
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>

enum { COUNT = 2048 };
static pthread_t handles[COUNT];
static uintptr_t answers[COUNT];
static _Thread_local volatile uintptr_t cookie;

static void *worker(void *arg)
{
    uintptr_t id = (uintptr_t)arg;
    if (cookie != 0)
        return NULL;
    cookie = id * 17 + 3;
    answers[id - 1] = cookie;
    return arg;
}

int main(void)
{
    // join 前用户栈仍占映射。默认栈加保护页和 TLS 需要约 280 MiB，
    // 超过 RV 的 128 MiB 地址预算。这里每线程约 44 KiB，保留保护页。
    pthread_attr_t attr;
    if (pthread_attr_init(&attr) || pthread_attr_setstacksize(&attr, 32 * 1024))
        return 2;
    unsigned created = 0, checked = 0;
    for (; created < COUNT; ++created) {
        uintptr_t id = created + 1;
        int rc = pthread_create(&handles[created], &attr, worker, (void *)id);
        if (rc) {
            printf("failed create at %u, rc=%d\n", created, rc);
            break;
        }
    }
    // 即使创建失败也逐个回收，不能把少执行的工作算成成功。
    for (unsigned i = 0; i < created; ++i) {
        uintptr_t id = i + 1;
        void *result = NULL;
        int rc = pthread_join(handles[i], &result);
        if (rc || result != (void *)id || answers[i] != id * 17 + 3) {
            printf("failed join or result at %u, rc=%d\n", i, rc);
            continue;
        }
        ++checked;
    }
    printf("rv thread pressure created=%u checked=%u\n", created, checked);
    if (pthread_attr_destroy(&attr))
        return 3;
    return created != COUNT || checked != COUNT || cookie != 0;
}
