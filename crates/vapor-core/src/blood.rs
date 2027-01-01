// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The only boundary with the Blood policy library. The build checks its generated header.
//! Inputs are scalars. The exports retain nothing and receive no host capabilities.

use crate::capacity::Change;

unsafe extern "C" {
    fn vapor_held_v1(first: u64, at: u64) -> u8;
    fn vapor_observe_v1(flags: u8, reserve: u64, recover: u64, prior: u64, current: u64) -> u8;
    fn vaporpolicy_rt_last_trap_code() -> i32;
}

pub(crate) fn held(first: u64, at: u64) -> Option<bool> {
    // SAFETY: The export accepts every pair of timestamps. Only this thread can read
    // the trap for this call. No other Blood call may come between the two.
    match unsafe { (vapor_held_v1(first, at), vaporpolicy_rt_last_trap_code()) } {
        (1, 0) => Some(false),
        (2, 0) => Some(true),
        _ => None,
    }
}

pub(crate) fn observe(
    low: bool,
    reserve: u64,
    recover: u64,
    previous: Option<u64>,
    current: Option<u64>,
) -> Option<Change> {
    let flags =
        u8::from(low) | (u8::from(previous.is_some()) << 1) | (u8::from(current.is_some()) << 2);
    // SAFETY: The presence bits are in 0..=7. Every sample value, including zero,
    // is legal. Read the return value and the same thread's trap together.
    let (result, trap) = unsafe {
        let value = vapor_observe_v1(
            flags,
            reserve,
            recover,
            previous.unwrap_or_default(),
            current.unwrap_or_default(),
        );
        (value, vaporpolicy_rt_last_trap_code())
    };
    match (result, trap) {
        (1, 0) => Some(Change::Open),
        (2, 0) => Some(Change::Recover),
        (3, 0) => Some(Change::Keep),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capacity, presentation};

    const VALUES: [u64; 16] = [
        0,
        1,
        2,
        398,
        399,
        400,
        401,
        799,
        800,
        801,
        1 << 32,
        1 << 63,
        u64::MAX - 400,
        u64::MAX - 399,
        u64::MAX - 1,
        u64::MAX,
    ];

    #[test]
    fn invalid_tags_refuse_without_raising_a_trap() {
        for flags in 8..=255 {
            // SAFETY: the boundary explicitly accepts and refuses every reserved tag.
            assert_eq!(unsafe { vapor_observe_v1(flags, 0, 0, 0, 0) }, 0);
            // SAFETY: read this thread's trap immediately after the call.
            assert_eq!(unsafe { vaporpolicy_rt_last_trap_code() }, 0);
        }
    }

    #[test]
    fn screen_guard_matches_the_reference_at_and_around_the_boundary() {
        for first in VALUES {
            for at in VALUES
                .into_iter()
                .chain([399, 400, 401].map(|n| first.saturating_add(n)))
            {
                let expected = at.saturating_sub(first) >= presentation::HOLD_MS;
                assert_eq!(held(first, at), Some(expected), "shown={first} tap={at}");
                assert_eq!(presentation::held(first, at), expected);
            }
        }
    }

    #[test]
    fn shepherd_disk_matches_the_reference_across_missing_samples_and_overflow_edges() {
        let samples = || std::iter::once(None).chain(VALUES.map(Some));
        for low in [false, true] {
            for reserve in VALUES {
                for recover in VALUES {
                    for previous in samples() {
                        for current in samples() {
                            let expected =
                                capacity::observe_rust(low, reserve, recover, previous, current);
                            assert_eq!(
                                observe(low, reserve, recover, previous, current),
                                Some(expected),
                                "low={low} reserve={reserve} recover={recover} previous={previous:?} current={current:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
