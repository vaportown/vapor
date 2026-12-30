// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the prompt can ask about a paid start. The worker gets no prompt,
//! and the screen gets neither credentials nor access to the allowance file.

use vapor_proto::home::{OpenRouterModel, OpenRouterReview};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub fallback: bool,
    pub model: OpenRouterModel,
    pub folder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub review: OpenRouterReview,
    /// Exact dollar amounts, including the currency symbol.
    pub input_per_million: String,
    pub output_per_million: String,
    pub hold: String,
    /// A point-in-time reading. None means the weekly allowance is off.
    pub weekly_left: Option<String>,
    pub strict_zdr: bool,
    pub read_only: bool,
    pub steps: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Charge {
    MissingReceipt {
        model: String,
        hold: String,
        prior_week: bool,
    },
    Overrun {
        model: String,
        charge: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    Ready(Quote),
    Busy,
    Resolve { charge: Charge, revision: [u8; 32] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// A background check must never open a password dialog.
    Preview,
    /// The person selected a model or explicitly asked to check again.
    Refresh,
    /// A separate decision about this exact charge. Never a start.
    Resolve([u8; 32]),
}

pub type Prepare = fn(Selection, Check) -> Result<Preview, String>;
