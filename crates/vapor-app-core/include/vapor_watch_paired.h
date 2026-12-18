// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#ifndef VAPOR_WATCH_PAIRED_H
#define VAPOR_WATCH_PAIRED_H
#include "vapor_watch.h"
#ifdef __cplusplus
extern "C" {
#endif
// Private paired-watch feature only. No OS socket is opened. The caller
// supplies a single authenticated, bounded and revocable transport per handle.
// Poll adds output 4 followed by one outbound datagram, or 5 to request input.
// Operation 7 accepts one datagram (1 through 2047 bytes) immediately after
// output 5 and returns empty. Never retry, reassign or queue an expired packet.
VaporWatch *vapor_watch_paired_new(bool host);
#ifdef __cplusplus
}
#endif
#endif
