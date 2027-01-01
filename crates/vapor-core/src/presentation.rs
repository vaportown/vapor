// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Minimum exposure for a new or moved target, measured from its actual presentation.

#[cfg(feature = "blood")]
pub use crate::blood::{
    Availability, Control, Navigation, Paragraph, Reader, correspond, navigation, read_to, replace,
    style,
};

pub const HOLD_MS: u64 = 400;

/// An invalid result leaves the control unavailable.
pub fn held(first: u64, at: u64) -> bool {
    #[cfg(feature = "blood")]
    {
        crate::blood::held(first, at).unwrap_or(false)
    }
    #[cfg(not(feature = "blood"))]
    {
        at.saturating_sub(first) >= HOLD_MS
    }
}
