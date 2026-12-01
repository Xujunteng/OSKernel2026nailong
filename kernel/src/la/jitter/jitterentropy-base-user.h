/* SPDX-License-Identifier: GPL-3.0-only */
#ifndef NAILONG_JITTERENTROPY_BASE_USER_H
#define NAILONG_JITTERENTROPY_BASE_USER_H

#include <stddef.h>
#include <stdint.h>

typedef ptrdiff_t ssize_t;
#define EAGAIN 11

void *memcpy(void *, const void *, size_t);
void *memset(void *, int, size_t);
void *jent_zalloc(size_t size);
void jent_zfree(void *ptr, size_t size);
void jent_memset_secure(void *ptr, size_t size);
void jent_get_nstime(uint64_t *out);
static inline int jent_fips_enabled(void) { return 1; }
static inline uint32_t jent_cache_size_roundup(int all) { (void)all; return 0; }
static inline uint64_t rol64(uint64_t x, int n)
{
    return (x << n) | (x >> ((64 - n) & 63));
}

#endif
