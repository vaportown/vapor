// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A notification's lifecycle as one state machine: open, acknowledged, resolved,
//! with a snooze as a time on an unresolved record.
//!
//! ```text
//!          acknowledge                 answer | cleared | expired | withdrawn | superseded
//!   open ──────────────▶ acknowledged ─────────────────────────────────────────────▶ resolved
//!     └─────────────────────────────────────────────────────────────────────────────▲
//! ```
//!
//! Resolved is final. The store applies each step in one transaction with the event
//! it names, conditional on the state it read, so two answers can never both apply.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use vapor_events::Timestamp;

use crate::record::{Content, Given, How, Kind, Reason, State, Urgency};

/// The first reminder comes this long after a record opens; each later one waits
/// twice as long as the one before, up to [`REMIND_MAX_MS`].
pub const REMIND_FIRST_MS: u64 = 5 * 60 * 1000;
pub const REMIND_MAX_MS: u64 = 60 * 60 * 1000;
/// The longest a snooze may last.
pub const MAX_SNOOZE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// How a record resolved, and the answer when a person gave one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolution {
    pub reason: Reason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    pub at: Timestamp,
}

/// Where a record is in its lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lifecycle {
    pub state: State,
    pub snoozed_until: Option<Timestamp>,
    pub resolution: Option<Resolution>,
    /// How many reports of the need this record has taken.
    pub count: u32,
    /// How many times it was due to be shown: 0 when it opened, one more for each
    /// reminder, each snooze that ended, and each rise in urgency. A delivery names
    /// its round.
    pub round: u32,
    /// When the next reminder is due, while one is armed.
    pub remind_at: Option<Timestamp>,
    pub opened: Timestamp,
    /// When its content last changed. A surface sends it back as `seen_updated`.
    pub updated: Timestamp,
}

/// One step a record can take.
#[derive(Debug, Clone, PartialEq)]
pub enum Command<'a> {
    /// The need was reported again with the same key; the store merged the content.
    Report {
        changed: bool,
        urgency_rose: bool,
    },
    Acknowledge,
    Snooze {
        until: Timestamp,
    },
    /// The clock reached a time the record waits for: an expiry, the end of a
    /// snooze, or a reminder.
    Due,
    Answer {
        given: &'a Given,
        seen: Option<Timestamp>,
    },
    Resolve {
        reason: Reason,
    },
}

/// Why a step was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// The record is resolved; this is how. A second answer learns which applied.
    Resolved(Resolution),
    /// The answer named a version the record no longer has.
    Stale,
    Invalid(String),
}

/// What a step did, as the events it records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Nothing changed: the step was a repeat.
    Nothing,
    Updated {
        urgency_rose: bool,
    },
    Acknowledged,
    Snoozed,
    /// Due again: `true` when a snooze ended, `false` for a reminder.
    Reminded {
        snooze_ended: bool,
    },
    Answered,
    Resolved(Reason),
}

impl Effect {
    /// The event types the step records, in order.
    pub fn events(self) -> &'static [&'static str] {
        match self {
            Self::Nothing => &[],
            Self::Updated { .. } => &["notification.updated"],
            Self::Acknowledged => &["notification.acknowledged"],
            Self::Snoozed => &["notification.snoozed"],
            Self::Reminded { .. } => &["notification.reminded"],
            Self::Answered => &["notification.answered", "notification.resolved"],
            Self::Resolved(_) => &["notification.resolved"],
        }
    }
}

/// Whether a record waits on reminders: a needs-you record that was declared and may
/// interrupt. A record Vapor detected is listed and counted, never reminded.
pub fn reminds(content: &Content) -> bool {
    content.kind == Kind::NeedsYou
        && content.urgency != Urgency::Passive
        && content.origin.how == How::Declared
}

/// The wait before the reminder after `round`.
pub fn remind_after(round: u32) -> u64 {
    REMIND_FIRST_MS
        .saturating_mul(1u64 << round.min(16))
        .min(REMIND_MAX_MS)
}

fn after(at: Timestamp, ms: u64) -> Timestamp {
    Timestamp::from_millis(at.millis().saturating_add(ms))
}

/// A time later than `previous`, and `now` when the clock allows, so a version a
/// surface saw is never given to a later change.
fn later(previous: Timestamp, now: Timestamp) -> Timestamp {
    now.max(after(previous, 1))
}

/// A new record's lifecycle.
pub fn open(content: &Content, now: Timestamp) -> Lifecycle {
    Lifecycle {
        state: State::Open,
        snoozed_until: None,
        resolution: None,
        count: 1,
        round: 0,
        remind_at: reminds(content).then(|| after(now, remind_after(0))),
        opened: now,
        updated: now,
    }
}

/// The content a record keeps when the need is reported again: the declared
/// content wins over any other, and otherwise the newer report does. Returns it,
/// whether it changed, and whether its urgency rose.
pub fn merge(old: &Content, new: Content) -> (Content, bool, bool) {
    if old.origin.how == How::Declared && new.origin.how != How::Declared {
        return (old.clone(), false, false);
    }
    let changed = *old != new;
    let rose = new.urgency > old.urgency;
    (new, changed, rose)
}

/// Applies one step to a record, at `now`.
pub fn step(
    life: &Lifecycle,
    content: &Content,
    command: &Command<'_>,
    now: Timestamp,
) -> Result<(Lifecycle, Effect), Refusal> {
    let mut next = life.clone();
    if let Some(resolution) = &life.resolution {
        return match command {
            // A repeated resolve, or a timer that fires late, changes nothing.
            Command::Resolve { .. } | Command::Due => Ok((next, Effect::Nothing)),
            // spec[impl notification.answer.first-wins]
            _ => Err(Refusal::Resolved(resolution.clone())),
        };
    }
    let resolve = |next: &mut Lifecycle, reason: Reason, given: Option<&Given>| {
        next.state = State::Resolved;
        next.snoozed_until = None;
        next.remind_at = None;
        next.resolution = Some(Resolution {
            reason,
            action: given.map(|g| g.action.clone()),
            value: given.and_then(|g| g.value.clone()),
            text: given.and_then(|g| g.text.clone()),
            at: now,
        });
    };
    let effect = match command {
        Command::Report {
            changed,
            urgency_rose,
        } => {
            next.count = next.count.saturating_add(1);
            if *changed {
                next.updated = later(life.updated, now);
            }
            // A rise in urgency is shown again, as a round of its own.
            if *urgency_rose {
                next.round = next.round.saturating_add(1);
            }
            if !reminds(content) {
                next.remind_at = None;
            } else if next.remind_at.is_none() || *urgency_rose {
                next.remind_at = Some(after(now, remind_after(next.round)));
            }
            Effect::Updated {
                urgency_rose: *urgency_rose,
            }
        }
        Command::Acknowledge if life.state == State::Acknowledged => Effect::Nothing,
        // Seen, still open and still counted. Reminders go on until the record
        // resolves.
        Command::Acknowledge => {
            next.state = State::Acknowledged;
            Effect::Acknowledged
        }
        Command::Snooze { until } => {
            if *until <= now || until.millis() - now.millis() > MAX_SNOOZE_MS {
                return Err(Refusal::Invalid(
                    "a snooze ends after now and within 7 days".into(),
                ));
            }
            next.snoozed_until = Some(*until);
            Effect::Snoozed
        }
        Command::Due => {
            let expires = content.request.as_ref().and_then(|request| request.expires);
            if expires.is_some_and(|at| at <= now) {
                resolve(&mut next, Reason::Expired, None);
                Effect::Resolved(Reason::Expired)
            } else if let Some(until) = life.snoozed_until {
                if until > now {
                    return Ok((next, Effect::Nothing));
                }
                next.snoozed_until = None;
                next.round = next.round.saturating_add(1);
                if reminds(content) {
                    next.remind_at = Some(after(now, remind_after(next.round)));
                }
                Effect::Reminded { snooze_ended: true }
            } else if life.remind_at.is_some_and(|at| at <= now) {
                next.round = next.round.saturating_add(1);
                next.remind_at = Some(after(now, remind_after(next.round)));
                Effect::Reminded {
                    snooze_ended: false,
                }
            } else {
                Effect::Nothing
            }
        }
        // spec[impl notification.answer.seen-version]
        Command::Answer { seen, .. } if seen.is_some_and(|seen| seen != life.updated) => {
            return Err(Refusal::Stale);
        }
        Command::Answer { given, .. } => {
            let request = content.request.as_ref().ok_or_else(|| {
                Refusal::Invalid("this notification asks nothing to answer".into())
            })?;
            given.check(request).map_err(Refusal::Invalid)?;
            resolve(&mut next, Reason::Answered, Some(given));
            Effect::Answered
        }
        Command::Resolve {
            reason: Reason::Answered,
        } => {
            return Err(Refusal::Invalid(
                "a notification resolves as answered only through an answer".into(),
            ));
        }
        Command::Resolve { reason } => {
            resolve(&mut next, *reason, None);
            Effect::Resolved(*reason)
        }
    };
    Ok((next, effect))
}

/// When the record next needs the clock: its expiry, the end of its snooze, or its
/// next reminder, whichever is first. `None` once resolved.
pub fn due_at(life: &Lifecycle, content: &Content) -> Option<Timestamp> {
    if life.state == State::Resolved {
        return None;
    }
    let expires = content.request.as_ref().and_then(|r| r.expires);
    // A snoozed record is silent until the snooze ends, whatever its reminder says.
    let wake = life.snoozed_until.or(life.remind_at);
    [expires, wake].into_iter().flatten().min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{AnswerKind, AnswerPath, Need, Origin, Refs, Request, RequestAction};
    use proptest::prelude::*;
    use serde_json::json;

    fn content() -> Content {
        Content {
            kind: Kind::NeedsYou,
            need: Some(Need::Question),
            origin: Origin {
                how: How::Declared,
                signal: "agent".into(),
            },
            urgency: Urgency::Active,
            title: "Which database?".into(),
            body: None,
            detail: None,
            request: Some(Request {
                answer: Some(crate::record::Answer {
                    kind: AnswerKind::Choice,
                    options: vec!["staging".into(), "production".into()],
                }),
                actions: ["choose", "reply", "dismiss", "open"]
                    .iter()
                    .map(|id| RequestAction {
                        id: (*id).into(),
                        label: (*id).into(),
                        surfaces: Vec::new(),
                    })
                    .collect(),
                answer_path: AnswerPath::Mailbox,
                answer_action: None,
                purpose: None,
                expires: None,
            }),
            group: None,
            refs: Refs::default(),
        }
    }

    fn t(ms: u64) -> Timestamp {
        Timestamp::from_millis(1_800_000_000_000 + ms)
    }

    fn choose(option: &str) -> Given {
        Given {
            action: "choose".into(),
            value: Some(json!(option)),
            text: None,
        }
    }

    // spec[verify notification.answer.first-wins]
    #[test]
    fn the_first_answer_applies_and_the_second_learns_which() {
        let c = content();
        let life = open(&c, t(0));
        let first = choose("staging");
        let (life, effect) = step(
            &life,
            &c,
            &Command::Answer {
                given: &first,
                seen: None,
            },
            t(1),
        )
        .unwrap();
        assert_eq!(effect, Effect::Answered);
        assert_eq!(life.state, State::Resolved);
        let second = choose("production");
        let Err(Refusal::Resolved(applied)) = step(
            &life,
            &c,
            &Command::Answer {
                given: &second,
                seen: None,
            },
            t(2),
        ) else {
            panic!("a second answer must be refused");
        };
        assert_eq!(applied.action.as_deref(), Some("choose"));
        assert_eq!(applied.value, Some(json!("staging")));
        assert_eq!(applied.reason, Reason::Answered);
    }

    // spec[verify notification.answer.seen-version]
    #[test]
    fn an_answer_to_a_version_the_record_left_is_refused() {
        let c = content();
        let life = open(&c, t(0));
        let (changed, _) = step(
            &life,
            &c,
            &Command::Report {
                changed: true,
                urgency_rose: false,
            },
            t(0),
        )
        .unwrap();
        assert!(
            changed.updated > life.updated,
            "a change in the same ms still moves the version"
        );
        let given = choose("staging");
        let stale = step(
            &changed,
            &c,
            &Command::Answer {
                given: &given,
                seen: Some(life.updated),
            },
            t(5),
        );
        assert_eq!(stale, Err(Refusal::Stale));
        let (_, effect) = step(
            &changed,
            &c,
            &Command::Answer {
                given: &given,
                seen: Some(changed.updated),
            },
            t(5),
        )
        .unwrap();
        assert_eq!(effect, Effect::Answered);
        // A repeat that changes nothing keeps the version a surface drew.
        let (same, _) = step(
            &changed,
            &c,
            &Command::Report {
                changed: false,
                urgency_rose: false,
            },
            t(9),
        )
        .unwrap();
        assert_eq!(same.updated, changed.updated);
        assert_eq!(same.count, 3);
    }

    // Acknowledged means seen: the record stays open, and it is reminded until it
    // resolves.
    // spec[verify notification.needs-you.reminds+2]
    #[test]
    fn acknowledging_keeps_the_record_open_and_reminded() {
        let c = content();
        let life = open(&c, t(0));
        assert_eq!(life.remind_at, Some(t(REMIND_FIRST_MS)));
        let (acked, effect) = step(&life, &c, &Command::Acknowledge, t(1)).unwrap();
        assert_eq!(effect, Effect::Acknowledged);
        assert_eq!(acked.state, State::Acknowledged);
        assert!(acked.resolution.is_none());
        let (_, again) = step(&acked, &c, &Command::Due, t(REMIND_FIRST_MS)).unwrap();
        assert_eq!(
            again,
            Effect::Reminded {
                snooze_ended: false
            }
        );
        assert_eq!(
            step(&acked, &c, &Command::Acknowledge, t(2)).unwrap().1,
            Effect::Nothing
        );
    }

    #[test]
    fn a_snooze_that_ends_on_an_open_record_makes_it_due_again() {
        let c = content();
        let life = open(&c, t(0));
        let (acked, _) = step(&life, &c, &Command::Acknowledge, t(1)).unwrap();
        let (snoozed, effect) =
            step(&acked, &c, &Command::Snooze { until: t(60_000) }, t(2)).unwrap();
        assert_eq!(effect, Effect::Snoozed);
        assert_eq!(due_at(&snoozed, &c), Some(t(60_000)));
        assert_eq!(
            step(&snoozed, &c, &Command::Due, t(59_999)).unwrap().1,
            Effect::Nothing
        );
        let (back, effect) = step(&snoozed, &c, &Command::Due, t(60_000)).unwrap();
        assert_eq!(effect, Effect::Reminded { snooze_ended: true });
        assert_eq!(back.round, 1);
        assert_eq!(back.snoozed_until, None);
        for bad in [t(2), t(1), t(2 + MAX_SNOOZE_MS + 1)] {
            assert!(step(&acked, &c, &Command::Snooze { until: bad }, t(2)).is_err());
        }
    }

    // spec[verify notification.needs-you.reminds+2]
    #[test]
    fn an_open_record_is_reminded_on_a_widening_schedule() {
        let c = content();
        let mut life = open(&c, t(0));
        let mut at = t(0);
        let mut waits = Vec::new();
        for _ in 0..6 {
            let due = due_at(&life, &c).unwrap();
            waits.push(due.millis() - at.millis());
            let (next, effect) = step(&life, &c, &Command::Due, due).unwrap();
            assert_eq!(
                effect,
                Effect::Reminded {
                    snooze_ended: false
                }
            );
            (life, at) = (next, due);
        }
        let minutes: Vec<u64> = waits.iter().map(|ms| ms / 60_000).collect();
        assert_eq!(minutes, [5, 10, 20, 40, 60, 60]);
        let mut passive = c.clone();
        passive.urgency = Urgency::Passive;
        assert_eq!(open(&passive, t(0)).remind_at, None);
        let mut detected = c.clone();
        detected.origin.how = How::Detected;
        assert_eq!(
            open(&detected, t(0)).remind_at,
            None,
            "detected records are not reminded"
        );
    }

    #[test]
    fn a_rise_in_urgency_is_a_round_of_its_own() {
        let mut c = content();
        c.urgency = Urgency::Passive;
        let life = open(&c, t(0));
        let mut louder = c.clone();
        louder.urgency = Urgency::Active;
        let (next, effect) = step(
            &life,
            &louder,
            &Command::Report {
                changed: true,
                urgency_rose: true,
            },
            t(5),
        )
        .unwrap();
        assert_eq!(effect, Effect::Updated { urgency_rose: true });
        assert_eq!(next.round, 1);
        assert_eq!(next.remind_at, Some(t(5 + remind_after(1))));
    }

    #[test]
    fn an_expired_request_resolves_as_expired() {
        let mut c = content();
        c.request.as_mut().unwrap().expires = Some(t(1000));
        let life = open(&c, t(0));
        assert_eq!(due_at(&life, &c), Some(t(1000)));
        let (gone, effect) = step(&life, &c, &Command::Due, t(1000)).unwrap();
        assert_eq!(effect, Effect::Resolved(Reason::Expired));
        assert_eq!(gone.resolution.unwrap().reason, Reason::Expired);
    }

    #[test]
    fn declared_content_wins_over_a_detected_report() {
        let declared = content();
        let mut detected = content();
        detected.origin = Origin {
            how: How::Detected,
            signal: "terminal".into(),
        };
        detected.title = "A session asks a question".into();
        let (kept, changed, _) = merge(&declared, detected.clone());
        assert_eq!(kept, declared);
        assert!(!changed);
        let (taken, changed, _) = merge(&detected, declared.clone());
        assert_eq!(taken, declared);
        assert!(changed);
        let mut louder = declared.clone();
        louder.urgency = Urgency::TimeSensitive;
        assert!(merge(&declared, louder).2);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Report(bool),
        Ack,
        Snooze(u64),
        Due,
        Answer(usize, bool),
        Resolve(usize),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            any::<bool>().prop_map(Op::Report),
            Just(Op::Ack),
            (1u64..MAX_SNOOZE_MS).prop_map(Op::Snooze),
            Just(Op::Due),
            (0usize..3, any::<bool>()).prop_map(|(i, seen)| Op::Answer(i, seen)),
            (0usize..5).prop_map(Op::Resolve),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 64,
            rng_seed: proptest::test_runner::RngSeed::Fixed(0x6e6f74),
            ..ProptestConfig::default()
        })]
        // Any sequence of steps, at any pace: resolved is final, the first answer is
        // the one every later answer is told, and counts and versions never go back.
        #[test]
        fn the_lifecycle_keeps_its_rules(ops in proptest::collection::vec((op(), 0u64..REMIND_MAX_MS * 2), 1..40)) {
            let c = content();
            let options = ["staging", "production", "qa"];
            let mut now = t(0);
            let mut life = open(&c, now);
            let mut applied: Option<Resolution> = None;
            for (op, wait) in ops {
                now = after(now, wait);
                let before = life.clone();
                let given = match &op {
                    Op::Answer(i, _) => Some(choose(options[*i])),
                    _ => None,
                };
                let command = match &op {
                    Op::Report(changed) => Command::Report { changed: *changed, urgency_rose: false },
                    Op::Ack => Command::Acknowledge,
                    Op::Snooze(ms) => Command::Snooze { until: after(now, *ms) },
                    Op::Due => Command::Due,
                    Op::Answer(_, seen) => Command::Answer {
                        given: given.as_ref().unwrap(),
                        seen: seen.then_some(before.updated),
                    },
                    Op::Resolve(i) => Command::Resolve { reason: Reason::ALL[*i] },
                };
                match step(&before, &c, &command, now) {
                    Ok((next, effect)) => {
                        prop_assert!(next.count >= before.count);
                        prop_assert!(next.updated >= before.updated);
                        prop_assert!(next.round >= before.round);
                        if before.state == State::Resolved {
                            prop_assert_eq!(&next, &before);
                            prop_assert_eq!(effect, Effect::Nothing);
                        }
                        if before.state == State::Acknowledged {
                            prop_assert_ne!(next.state, State::Open);
                        }
                        if next.state == State::Resolved {
                            prop_assert_eq!(next.remind_at, None);
                        }
                        if effect == Effect::Answered {
                            prop_assert!(applied.is_none());
                            applied = next.resolution.clone();
                        }
                        prop_assert_eq!(next.state == State::Resolved, next.resolution.is_some());
                        life = next;
                    }
                    Err(Refusal::Resolved(resolution)) => {
                        prop_assert_eq!(Some(&resolution), before.resolution.as_ref());
                        if let Some(first) = &applied {
                            prop_assert_eq!(&resolution, first);
                        }
                    }
                    Err(Refusal::Stale) => prop_assert!(false, "the surface saw the current version"),
                    Err(Refusal::Invalid(_)) => {
                        prop_assert!(matches!(op, Op::Answer(2, _) | Op::Resolve(0)));
                    }
                }
            }
        }
    }
}
