// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Disk space for one prospective job. All amounts refer to the same volume.

use serde::Serialize;

/// Accept explicit binary units only. In particular, neither `1GB` nor a bare
/// `1` can accidentally turn a requested GiB into a smaller reservation.
pub fn bytes(size: &str) -> Option<u64> {
    let (digits, unit) = size.split_at(size.find(|c: char| !c.is_ascii_digit())?);
    let scale = match unit {
        "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    };
    digits.parse::<u64>().ok()?.checked_mul(scale)
}

/// Pending space is the part of prior commitments that has yet to be
/// written. The filesystem has already deducted the rest.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Request {
    scratch_bytes: Option<u64>,
    reserve_bytes: u64,
    pending_bytes: u64,
}

impl Request {
    pub fn new(scratch: Option<u64>, reserve: u64, pending: u64) -> Option<Self> {
        reserve
            .checked_add(pending)?
            .checked_add(scratch.unwrap_or(0))?;
        Some(Self {
            scratch_bytes: scratch,
            reserve_bytes: reserve,
            pending_bytes: pending,
        })
    }

    pub fn check(self, available: Option<u64>) -> Decision {
        let Some(scratch) = self.scratch_bytes else {
            return Decision::Unknown {
                reason: Reason::Estimate,
            };
        };
        let Some(free) = available else {
            return Decision::Unknown {
                reason: Reason::Volume,
            };
        };
        // The constructor checked both sums. An overdrawn volume has no
        // nonnegative remainder, even if the requested reserve was zero.
        let writes = self.pending_bytes + scratch;
        let required = writes + self.reserve_bytes;
        if free < required {
            Decision::Short {
                remaining_bytes: free.checked_sub(writes),
                short_by_bytes: required - free,
            }
        } else {
            Decision::Fits {
                remaining_bytes: free - writes,
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Decision {
    Fits {
        remaining_bytes: u64,
    },
    Short {
        remaining_bytes: Option<u64>,
        short_by_bytes: u64,
    },
    Unknown {
        reason: Reason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Estimate,
    Volume,
}

/// A missing sample leaves the incident alone and breaks the recovery streak.
/// Only the incident survives restart. The caller supplies the previous sample
/// only when it belongs to this watch and arrived on the preceding tick.
#[derive(Debug, Eq, PartialEq)]
pub enum Change {
    Open,
    Recover,
    Keep,
}

pub fn observe(
    low: bool,
    reserve: u64,
    recover: u64,
    previous: Option<u64>,
    current: Option<u64>,
) -> Change {
    #[cfg(feature = "blood")]
    if let Some(change) = crate::blood::observe(low, reserve, recover, previous, current) {
        return change;
    }
    // The decision has no effects. A failed library call can still use the same samples.
    observe_rust(low, reserve, recover, previous, current)
}

pub(crate) fn observe_rust(
    low: bool,
    reserve: u64,
    recover: u64,
    previous: Option<u64>,
    current: Option<u64>,
) -> Change {
    match current {
        Some(n) if !low && n < reserve => Change::Open,
        Some(n) if low && n >= recover && previous.is_some_and(|p| p >= recover) => Change::Recover,
        _ => Change::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn shepherd_disk_is_checked_at_the_last_byte() {
        let request = Request::new(Some(16), 60, 4).unwrap();
        assert_eq!(
            request.check(Some(80)),
            Decision::Fits {
                remaining_bytes: 60
            }
        );
        assert_eq!(
            request.check(Some(79)),
            Decision::Short {
                remaining_bytes: Some(59),
                short_by_bytes: 1,
            }
        );
        assert_eq!(
            request.check(Some(19)),
            Decision::Short {
                remaining_bytes: None,
                short_by_bytes: 61,
            }
        );
        assert_eq!(
            request.check(None),
            Decision::Unknown {
                reason: Reason::Volume
            }
        );
        assert_eq!(
            Request::new(None, 0, 0).unwrap().check(Some(u64::MAX)),
            Decision::Unknown {
                reason: Reason::Estimate
            }
        );
        assert!(Request::new(Some(1), u64::MAX, 0).is_none());
        assert!(Request::new(None, 1, u64::MAX).is_none());
    }

    #[test]
    fn recovery_needs_two_consecutive_readings() {
        use Change::*;
        let step = |low, last, reading| observe(low, 30, 40, last, reading);
        assert_eq!(step(false, None, Some(30)), Keep);
        assert_eq!(step(false, None, Some(29)), Open);
        assert_eq!(step(true, Some(29), Some(29)), Keep);
        assert_eq!(step(true, Some(41), Some(39)), Keep);
        assert_eq!(step(true, Some(41), None), Keep);
        assert_eq!(step(true, None, Some(40)), Keep);
        assert_eq!(step(true, Some(40), Some(41)), Recover);
    }

    #[test]
    fn sizes_need_a_unit_and_must_fit_in_bytes() {
        for (size, value) in [
            ("0B", 0),
            ("1KiB", 1024),
            ("2MiB", 2 << 20),
            ("16GiB", 16 << 30),
            ("4TiB", 4 << 40),
        ] {
            assert_eq!(bytes(size), Some(value));
        }
        for bad in [
            "",
            "B",
            "+1B",
            "-1B",
            "2GB",
            "1.5GiB",
            "1",
            "2GiB ",
            "16777216TiB",
        ] {
            assert_eq!(bytes(bad), None, "{bad}");
        }
    }

    proptest! {
        #[test]
        fn a_gap_never_recovers_or_repeats_a_warning(readings in prop::collection::vec(prop::option::of(0u64..60), 1..32)) {
            let (mut low, mut highs, mut previous) = (false, 0, None);
            for sample in readings {
                let change = observe(low, 30, 40, previous, sample);
                highs = if sample >= Some(40) { highs + 1 } else { 0 };
                let next = match sample {
                    Some(0..30) => true,
                    _ if highs >= 2 => false,
                    _ => low,
                };
                prop_assert_eq!(change == Change::Open, !low && next);
                prop_assert_eq!(change == Change::Recover, low && !next);
                low = next;
                previous = sample;
            }
        }

        #[test]
        fn size_never_wraps(n: u64, text in ".{0,36}") {
            prop_assert_eq!(bytes(&format!("{n}GiB")), n.checked_mul(1 << 30));
            if let Some(b) = bytes(&text) {
                prop_assert_eq!(bytes(&format!("{b}B")), Some(b));
            }
        }

        #[test]
        fn fit_agrees_with_wide_arithmetic(free: u64, scratch: u64, reserve: u64, pending: u64) {
            let required = scratch as u128 + reserve as u128 + pending as u128;
            let request = Request::new(Some(scratch), reserve, pending);
            prop_assert_eq!(request.is_some(), required <= u64::MAX as u128);
            if let Some(r) = request {
                let fits = matches!(r.check(Some(free)), Decision::Fits { .. });
                prop_assert_eq!(fits, free as u128 >= required);
                if !fits {
                    let less = matches!(r.check(Some(free / 2)), Decision::Fits { .. });
                    prop_assert!(!less);
                }
            }
        }
    }
}
