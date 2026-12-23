// SPDX-License-Identifier: GPL-3.0-only
// Standalone static regression on an independent disk. Join guarantees visibility.
#include <errno.h>
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <unistd.h>
enum { PAGE = 4096, WORKERS = 4, ROUNDS = 32 };
static _Thread_local long local_value = 13579;
struct work {
    long id, done;
    unsigned char *shared;
};
static void *exercise(void *arg) {
    struct work *job = arg;
    if (local_value != 13579) return (void *)1;
    local_value = job->id;
    unsigned char *p = mmap(NULL, PAGE*3, PROT_READ|PROT_WRITE,
                            MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) return (void *)2;
    for (int i = 0; i < 3*PAGE; i++)
        if (p[i]) return (void *)3;
    for (int i = 0; i < 3*PAGE; i++)
        p[i] = (unsigned char)(job->id + 17*i);
    if (mprotect(p+PAGE, PAGE, PROT_READ)) return (void *)4;
    errno = ERANGE;
    if (close(-1) != -1 || errno != EBADF) return (void *)5;
    if (sched_yield() || errno != EBADF || local_value != job->id) return (void *)6;
    for (int i = 0; i < 3*PAGE; i++)
        if (p[i] != (unsigned char)(job->id + 17*i)) return (void *)7;
    if (munmap(p, 3*PAGE)) return (void *)8;
    job->shared[job->id % WORKERS] = (unsigned char)job->id;
    job->done = local_value;
    return job;
}
#define REQUIRE(expr) do { if (!(expr)) { printf("failed check at line %i, errno %i\n",__LINE__,errno);return 1;} } while(0)
int main(void) {
    pthread_attr_t attr;
    REQUIRE(!pthread_attr_init(&attr));
    REQUIRE(!pthread_attr_setstacksize(&attr, 256*1024));
    for (int r=0; r<ROUNDS; r++) {
        struct work jobs[WORKERS];
        pthread_t workers[WORKERS];
        unsigned char *shared = mmap(NULL, PAGE, PROT_READ|PROT_WRITE,
                                     MAP_PRIVATE|MAP_ANONYMOUS, -1, 0);
        REQUIRE(shared!=MAP_FAILED);
        for (int i=0; i<WORKERS; i++) {
            REQUIRE(!shared[i]);
            jobs[i] = (struct work){(r+1)*WORKERS+i, 0, shared};
            int rc = pthread_create(&workers[i], &attr, exercise, &jobs[i]);
            if (rc) { printf("failed create %d at %d %d\n",rc,r,i);return 1; }
        }
        local_value = -r - 1;
        errno = EDOM;
        for (int i=WORKERS-1; i>=0; i--) {
            void *result = NULL;
            REQUIRE(!pthread_join(workers[i], &result));
            if (result != &jobs[i]) {printf("failed worker %ld at %d %d\n",(long)result,r,i);return 1;}
            REQUIRE(jobs[i].done==jobs[i].id && shared[i]==(unsigned char)jobs[i].id);
            REQUIRE(errno==EDOM && local_value==-r-1);
        }
        REQUIRE(!munmap(shared, PAGE));
    }
    REQUIRE(!pthread_attr_destroy(&attr));
    puts("128 joins, per-thread errno, TLS, shared memory and zero reuse passed");
    return 0;
}
