// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

// Blood 0.0.29 parks private 32-bit words with Darwin address waits, which
// first shipped on macOS 14.4. Link these functions locally into the Blood
// object on macOS 14.0. No other object in the executable sees the definitions.
// Each wake can be spurious. The caller always rechecks its own atomic word.
#include <errno.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>

static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;

__attribute__((visibility("hidden")))
int os_sync_wait_on_address(void *addr, uint64_t expected, size_t size, uint32_t flags) {
    if (!addr || ((uintptr_t)addr % 4) || size != 4 || flags || expected > UINT32_MAX) {
        errno = EINVAL;
        return -1;
    }
    pthread_mutex_lock(&gate);
    int status = 0;
    if (atomic_load_explicit((_Atomic uint32_t *)addr, memory_order_acquire) == expected)
        status = pthread_cond_wait(&changed, &gate);
    pthread_mutex_unlock(&gate);
    if (status) {
        errno = status;
        return -1;
    }
    return 0;
}

__attribute__((visibility("hidden")))
int os_sync_wake_by_address_all(void *addr, size_t size, uint32_t flags) {
    if (!addr || ((uintptr_t)addr % 4) || size != 4 || flags) {
        errno = EINVAL;
        return -1;
    }
    pthread_mutex_lock(&gate);
    int status = pthread_cond_broadcast(&changed);
    pthread_mutex_unlock(&gate);
    if (status) {
        errno = status;
        return -1;
    }
    return 0;
}
