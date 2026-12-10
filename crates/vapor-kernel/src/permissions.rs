// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Permission modes of child sessions, as words and their checks only. Which flag a
//! harness gets for each word, the grant field, and the relaunch rule belong to the
//! slices that launch sessions and hold grants.
//!
//! The order is `ask` < `reviewed` < `full_auto`; `harness` (the person's own flags,
//! passed through) counts as the widest everywhere. A value is one mode, or an
//! ordered list that only narrows from left to right (`["reviewed", "ask"]`), and
//! `harness` is never in a list.

use serde::{Deserialize, Serialize};

use crate::{Config, Rule};

/// One permission mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The harness asks before acting (its explicit asking flag).
    Ask,
    /// The harness's own automatic reviewer decides each action.
    Reviewed,
    /// The harness's no-prompt mode that keeps its own limits.
    FullAuto,
    /// The person's own flags, passed through; only in a definition the person wrote.
    Harness,
}

impl Mode {
    /// Every mode, narrowest first.
    pub const ALL: [Mode; 4] = [Mode::Ask, Mode::Reviewed, Mode::FullAuto, Mode::Harness];

    /// Its rank in the order; `harness` ranks widest.
    #[must_use]
    pub fn rank(self) -> u8 {
        match self {
            Self::Ask => 0,
            Self::Reviewed => 1,
            Self::FullAuto => 2,
            Self::Harness => 3,
        }
    }

    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Reviewed => "reviewed",
            Self::FullAuto => "full_auto",
            Self::Harness => "harness",
        }
    }

    /// Whether `self` is no wider than `ceiling`.
    #[must_use]
    pub fn within(self, ceiling: Mode) -> bool {
        self.rank() <= ceiling.rank()
    }
}

/// A `permissions` value: one mode, or a list that narrows from left to right.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Permissions {
    One(Mode),
    List(Vec<Mode>),
}

/// Why a `permissions` value is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionsRefused {
    /// A list with no entry.
    Empty,
    /// `harness` inside a list.
    HarnessInList,
    /// An entry no narrower than the one before it.
    Widens,
}

impl Permissions {
    /// Checks the value: a list is not empty, holds no `harness`, and each entry is
    /// strictly narrower than the one before.
    pub fn validate(&self, config: &Config) -> Result<(), PermissionsRefused> {
        let Self::List(modes) = self else {
            return Ok(());
        };
        if modes.is_empty() {
            return Err(PermissionsRefused::Empty);
        }
        if modes.contains(&Mode::Harness) {
            return Err(PermissionsRefused::HarnessInList);
        }
        if config.on(Rule::PermissionListsNarrow)
            && modes.windows(2).any(|w| match w {
                [a, b] => b.rank() >= a.rank(),
                _ => false,
            })
        {
            return Err(PermissionsRefused::Widens);
        }
        Ok(())
    }

    /// The widest mode it may yield: the single value, or a list's first entry.
    #[must_use]
    pub fn widest(&self) -> Option<Mode> {
        match self {
            Self::One(mode) => Some(*mode),
            Self::List(modes) => modes.first().copied(),
        }
    }

    /// The entries of a valid value that are within `ceiling`, in order. A single
    /// value wider than the ceiling yields none; a list drops its wider entries and
    /// never gains one.
    #[must_use]
    pub fn within(&self, ceiling: Mode) -> Vec<Mode> {
        match self {
            Self::One(mode) => [*mode].into_iter().filter(|m| m.within(ceiling)).collect(),
            Self::List(modes) => modes
                .iter()
                .copied()
                .filter(|m| m.within(ceiling))
                .collect(),
        }
    }
}

impl Default for Permissions {
    /// A template or start that names no mode gets `ask`.
    fn default() -> Self {
        Self::One(Mode::Ask)
    }
}
