// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Private, opt-in development Health. Events stay outside the shared store,
//! product analytics, routing score, and operator activity log.

mod capture;
mod compare;
pub use compare::{Comparison, Metric, Signal, Unit};
mod observations;
mod observer;
pub use observer::Observer;
mod report;

pub use capture::{Development, Permit, build};
pub use observations::*;
pub use report::*;
use serde::Serialize;

const MAX_ROWS: u64 = 8192;
const WINDOW_SECS: u64 = 7 * 24 * 60 * 60;

#[derive(Debug, Serialize)]
pub struct Report {
    pub enabled: bool,
    pub at_secs: u64,
    pub retention_secs: u64,
    pub max_observations: u64,
    pub current: Window,
    pub previous: Option<Window>,
    pub comparisons: Vec<Comparison>,
    pub other_build_observations: usize,
}

impl Report {
    fn empty(build: &str, at_secs: u64) -> Self {
        Self {
            enabled: false,
            at_secs,
            retention_secs: WINDOW_SECS,
            max_observations: MAX_ROWS,
            current: Window::from_rows(build, std::iter::empty()),
            previous: None,
            comparisons: Vec::new(),
            other_build_observations: 0,
        }
    }
}

#[cfg(test)]
mod tests;
