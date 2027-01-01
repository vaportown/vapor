// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

// Exercise the exact private word protocol emitted by Blood's Darwin runtime.
#include <assert.h>
#include <signal.h>
#include <unistd.h>
#include "../crates/vapor-core/apple_wait.c"

static _Atomic uint32_t words[3];
enum { ROUNDS = 10000 };

static void reach(_Atomic uint32_t *word, uint32_t target) {
    while (1) {
        uint32_t seen = atomic_load(word);
        if (seen >= target) return;
        assert(os_sync_wait_on_address(word, seen, sizeof(*word), 0) == 0);
    }
}

static void signal_value(_Atomic uint32_t *word, uint32_t next) {
    atomic_store(word, next);
    assert(os_sync_wake_by_address_all(word, sizeof(*word), 0) == 0);
}

static void *worker(void *context) {
    for (uint32_t i = 1; i <= ROUNDS; i++) {
        reach(&words[0], i);
        signal_value(context, i);
    }
    return NULL;
}

int main(void) {
    alarm(30);
    assert(os_sync_wait_on_address(&words[0], 1, 4, 0) == 0);
    assert(os_sync_wait_on_address(&words[0], 0, 8, 0) == -1 && errno == EINVAL);
    assert(os_sync_wake_by_address_all(&words[0], 4, 1) == -1 && errno == EINVAL);
    pthread_t a, b;
    assert(pthread_create(&a, NULL, worker, &words[1]) == 0);
    assert(pthread_create(&b, NULL, worker, &words[2]) == 0);
    for (uint32_t i = 1; i <= ROUNDS; i++) {
        signal_value(&words[0], i);
        reach(&words[1], i);
        reach(&words[2], i);
    }
    assert(pthread_join(a, NULL) == 0);
    assert(pthread_join(b, NULL) == 0);
    return 0;
}
