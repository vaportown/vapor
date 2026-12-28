// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] A poll compares one authorized source on a blocking worker.
//! Only a comparison, fixed explanations, and opaque versions reach the manager.
use crate::state::DaemonState;
use sha2::{Digest, Sha256};
use std::{cmp::Ordering, path::Path, time::Duration};
use vapor_core::contracts::Sample;
use vapor_proto::{
    missions::MissionRecord,
    watches::{Kind, Source, Test},
};
use vapor_store::VaporStore;

mod github;
mod http;
mod local;
mod native;
#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_secs(5);
const INVALID: &str = "Invalid observer settings.";
type Reading = Result<Sample, &'static str>;

pub(super) fn sample(
    state: &DaemonState,
    db: &VaporStore,
    mission: &MissionRecord,
    source: &Source,
    cursor: Option<&str>,
    now: u64,
) -> Sample {
    use Kind::*;
    if source.check().is_err() {
        return unknown(INVALID);
    }
    let reading = match source.kind {
        File | Directory | Command | Git => local::observe(Path::new(&mission.folder), source),
        GithubRun | PullRequest | Release => github::observe(state, source),
        Http => http::observe(source),
        Event => native::event(db, &state.host_id().0, source, cursor),
        Calendar => vapor_os::terminal::utc_offset(now)
            .and_then(|offset| now.checked_add_signed(i64::from(offset)))
            .ok_or("Local time unavailable.")
            .and_then(|local| native::calendar(source, local, cursor)),
        Field | Work | Landing | Session | Mission | Idle => {
            native::observe(state, db, mission, source, now)
        }
        Capacity | Signal => Err("Waiting for a reading."),
    };
    reading.unwrap_or_else(unknown)
}

fn unknown(summary: &'static str) -> Sample {
    Sample {
        matched: None,
        stamp: String::new(),
        summary: summary.into(),
        cursor: None,
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn numeric(left: &str, right: &str) -> Option<Ordering> {
    if let (Ok(left), Ok(right)) = (left.parse::<i128>(), right.parse::<i128>()) {
        return Some(left.cmp(&right));
    }
    let (left, right) = (left.parse::<f64>().ok()?, right.parse::<f64>().ok()?);
    if !left.is_finite() || !right.is_finite() {
        return None;
    }
    left.partial_cmp(&right)
}

fn reading(s: &Source, value: &str, ready: bool) -> Reading {
    use Test::*;
    let matched = match s.test {
        Ready => ready,
        Changed => false, // Only the reducer knows the previous stamp.
        Eq => value == s.value,
        Ne => value != s.value,
        op => {
            let order = numeric(value, &s.value).ok_or("Expected a number for this comparison.")?;
            matches!(
                (op, order),
                (Lt | Le, Ordering::Less)
                    | (Gt | Ge, Ordering::Greater)
                    | (Le | Ge, Ordering::Equal)
            )
        }
    };
    let summary = if s.test == Changed {
        "Recorded a version."
    } else if matched {
        "Condition met."
    } else {
        "Condition pending."
    };
    Ok(Sample {
        matched: Some(matched),
        stamp: digest(value.as_bytes()),
        summary: summary.into(),
        cursor: None,
    })
}

/// A script or selected JSON field may supply one value. Comparisons other
/// than Ready can name other states explicitly without echoing them.
fn scalar(s: &Source, value: &str) -> Reading {
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err("Expected one short value.");
    }
    let ready = match value {
        "true" | "ready" | "ok" | "success" | "done" | "healthy" => true,
        _ => value
            .parse::<f64>()
            .is_ok_and(|n| n.is_finite() && n != 0.0),
    };
    reading(s, value, ready)
}

/// The scheduler runs polls on Tokio blocking workers. Local file and
/// database observations work even without an active runtime.
fn runtime() -> Result<tokio::runtime::Handle, &'static str> {
    tokio::runtime::Handle::try_current().map_err(|_| "Observer runtime unavailable.")
}
