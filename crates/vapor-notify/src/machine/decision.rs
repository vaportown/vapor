// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A decision is not a write. The caller still validates the actual answer,
//! constructs the updated record and commits its events in one transaction.

use super::{Command, Content, Lifecycle, Reason, State, Timestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Nothing,
    Count,
    Refresh,
    Mark,
    Postpone,
    Wake,
    Expire,
    CheckAnswer,
    Close,
    Finished,
    BadTime,
    Stale,
    BadReason,
}

#[cfg(any(test, not(feature = "blood")))]
pub(super) fn reference(
    life: &Lifecycle,
    content: &Content,
    command: &Command<'_>,
    now: Timestamp,
) -> Decision {
    use Decision::*;
    if life.resolution.is_some() {
        return match command {
            Command::Resolve { .. } | Command::Due => Nothing,
            _ => Finished,
        };
    }
    match command {
        Command::Report { changed: true } => Refresh,
        Command::Report { changed: false } => Count,
        Command::Acknowledge if life.state == State::Acknowledged => Nothing,
        Command::Acknowledge => Mark,
        Command::Snooze { until } => {
            if *until <= now || until.millis() - now.millis() > super::MAX_SNOOZE_MS {
                BadTime
            } else {
                Postpone
            }
        }
        Command::Due => {
            if expiry(content).is_some_and(|at| at <= now) {
                Expire
            } else if life.snoozed_until.is_some_and(|until| until <= now) {
                Wake
            } else {
                Nothing
            }
        }
        Command::Answer { seen, .. } if seen.is_some_and(|seen| seen != life.updated) => Stale,
        Command::Answer { .. } => CheckAnswer,
        Command::Resolve {
            reason: Reason::Answered,
        } => BadReason,
        Command::Resolve { .. } => Close,
    }
}

fn expiry(content: &Content) -> Option<Timestamp> {
    content.request.as_ref().and_then(|r| r.expires)
}

#[cfg(feature = "blood")]
fn decide(
    life: &Lifecycle,
    content: &Content,
    op: u8,
    now: Timestamp,
    arg: Option<Timestamp>,
) -> Option<u8> {
    let expires = expiry(content);
    let flags = u8::from(life.resolution.is_some())
        | u8::from(life.state == State::Acknowledged) << 1
        | u8::from(life.snoozed_until.is_some()) << 2
        | u8::from(expires.is_some()) << 3
        | u8::from(arg.is_some()) << 4;
    vapor_core::notification_step(
        op,
        flags,
        [
            now.millis(),
            life.updated.millis(),
            life.snoozed_until.map_or(0, Timestamp::millis),
            expires.map_or(0, Timestamp::millis),
            arg.map_or(0, Timestamp::millis),
        ],
    )
}

pub(super) fn plan(
    life: &Lifecycle,
    content: &Content,
    command: &Command<'_>,
    now: Timestamp,
) -> Option<Decision> {
    #[cfg(not(feature = "blood"))]
    return Some(reference(life, content, command, now));

    #[cfg(feature = "blood")]
    {
        use Decision::*;
        let (op, arg) = match command {
            Command::Report { changed } => (if *changed { 2 } else { 1 }, None),
            Command::Acknowledge => (3, None),
            Command::Snooze { until } => (4, Some(*until)),
            Command::Due => (5, None),
            Command::Answer { seen, .. } => (6, *seen),
            Command::Resolve { reason } => (if *reason == Reason::Answered { 8 } else { 7 }, None),
        };
        // No fallback after a failed call on the path to a write.
        Some(match decide(life, content, op, now, arg)? {
            1 => Nothing,
            2 => Count,
            3 => Refresh,
            4 => Mark,
            5 => Postpone,
            6 => Wake,
            7 => Expire,
            8 => CheckAnswer,
            9 => Close,
            10 => Finished,
            11 => BadTime,
            12 => Stale,
            13 => BadReason,
            _ => return None,
        })
    }
}

pub(super) fn due_at(life: &Lifecycle, content: &Content) -> Option<Timestamp> {
    if life.state == State::Resolved {
        return None;
    }
    let expires = expiry(content);
    #[cfg(feature = "blood")]
    match decide(life, content, 9, life.updated, None) {
        Some(1) if life.snoozed_until.is_none() && expires.is_none() => return None,
        Some(14) if life.snoozed_until.is_some() => return life.snoozed_until,
        Some(15) if expires.is_some() => return expires,
        // A read-only query can reuse its original timestamps on an adapter error.
        _ => {}
    }
    [expires, life.snoozed_until].into_iter().flatten().min()
}
