// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#ifndef VAPOR_WATCH_H
#define VAPOR_WATCH_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

// Apple builds with the optional view feature only. Transfer one connected,
// exclusively owned loopback UDP descriptor, consumed even on failure.
typedef struct VaporWatch VaporWatch;
VaporWatch *vapor_watch_new(int32_t fd, bool host);

// Serialize access, including destruction. Buffers must be disjoint.
// Returns bytes written, or -1 and closes the connection. Multi-byte integers
// use network order. Operation codes and successful replies follow.
// 1 Offer       empty -> offer digest (32), offer SDP
// 2 Answer      offer SDP -> both digests (offer first), answer SDP
// 3 Accept      signed answer payload -> both digests (offer first)
// 4 Poll        empty -> 0 idle, 1 ready, 2 data, 3 video (u32 tick, u64 age ns, Annex B)
// 5 Send data   message (1 through 12288 bytes) -> empty
// 6 Send video  one complete Annex B unit -> u32 RTP timestamp
ptrdiff_t vapor_watch_step(VaporWatch *handle, uint8_t operation,
                          const uint8_t *input, size_t count,
                          uint8_t *output, size_t capacity);
void vapor_watch_free(VaporWatch *handle);
#ifdef __cplusplus
}
#endif
#endif
