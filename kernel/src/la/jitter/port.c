/* SPDX-License-Identifier: GPL-3.0-only */
/* The process loader serializes the single boot-time collection attempt. */
#include "jitterentropy.h"

#define BOOT_OSR 8
#define BOOT_FLAGS (JENT_MAX_MEMSIZE_256kB | JENT_DISABLE_INTERNAL_TIMER | JENT_FORCE_FIPS)

/* One memory-access region and the upstream collector, SHA3 and GCD contexts.
 * The first health error aborts collection, so a second collector is never needed. */
static _Alignas(16) uint8_t memory_region[256 * 1024];
static _Alignas(16) uint8_t small_regions[3][8192];
static int memory_used;
static int small_used[3];
static unsigned int reads_left;
static int failed;

void jent_memset_secure(void *ptr, size_t size)
{
    memset(ptr, 0, size);
    __asm__ volatile ("" : : "r"(ptr) : "memory");
}

void *jent_zalloc(size_t size)
{
    if (failed || !size)
        return NULL;
    if (size <= sizeof(small_regions[0])) {
        for (unsigned int i = 0; i < 3; ++i) {
            if (!small_used[i]) {
                small_used[i] = 1;
                return small_regions[i];
            }
        }
    } else if (size <= sizeof(memory_region) && !memory_used) {
        memory_used = 1;
        return memory_region;
    }
    return NULL;
}

void jent_zfree(void *ptr, size_t size)
{
    if (!ptr)
        return;
    jent_memset_secure(ptr, size);
    if (ptr == memory_region)
        memory_used = 0;
    for (unsigned int i = 0; i < 3; ++i) {
        if (ptr == small_regions[i])
            small_used[i] = 0;
    }
}

void jent_get_nstime(uint64_t *out)
{
    /* A frozen clock also triggers the upstream startup/continuous tests.
     * Bound pathological streams that repeatedly stall below their cutoff. */
    if (!reads_left || failed) {
        failed = 1;
        *out = 0;
        return;
    }
    --reads_left;
    __asm__ volatile ("rdtime.d %0, $zero" : "=r"(*out) : : "memory");
}

static void health_failure(struct rand_data *collector, unsigned int cause)
{
    (void)collector;
    (void)cause;
    failed = 1;
}

int nailong_jitter_seed(uint8_t out[32])
{
    struct rand_data *collector;
    int ret;

    memset(out, 0, 32);
    /* At OSR 8, startup needs 1,125 combined samples (17 reads each)
     * and two stages of 2,568 samples (2 reads each). Generation needs
     * another 2,569 combined samples. Allow bounded headroom for stuck
     * samples; upstream applies every startup and continuous health test. */
    reads_left = 262144;
    if (jent_set_fips_failure_callback(health_failure) ||
        jent_entropy_init_ex(BOOT_OSR, BOOT_FLAGS))
        return -1;
    collector = jent_entropy_collector_alloc(BOOT_OSR, BOOT_FLAGS);
    if (!collector)
        return -2;
    ret = jent_read_entropy(collector, (char *)out, 32) == 32 && !failed ? 0 : -3;
    jent_entropy_collector_free(collector);
    if (ret)
        jent_memset_secure(out, 32);
    return ret;
}
