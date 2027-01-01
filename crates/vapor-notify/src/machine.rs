// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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

use crate::record::{Content, Given, How, Reason, State};

mod decision;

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
    },
    Acknowledge,
    Snooze {
        until: Timestamp,
    },
    /// The clock reached a time the record waits for: an expiry, or the end of a snooze.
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
    Updated,
    Acknowledged,
    Snoozed,
    SnoozeEnded,
    Answered,
    Resolved(Reason),
}

impl Effect {
    /// The event types the step records, in order.
    pub fn events(self) -> &'static [&'static str] {
        match self {
            Self::Nothing => &[],
            Self::Updated => &["notification.updated"],
            Self::Acknowledged => &["notification.acknowledged"],
            Self::Snoozed => &["notification.snoozed"],
            // The name is from the time when Vapor also sent reminders.
            Self::SnoozeEnded => &["notification.reminded"],
            Self::Answered => &["notification.answered", "notification.resolved"],
            Self::Resolved(_) => &["notification.resolved"],
        }
    }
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
pub fn open(now: Timestamp) -> Lifecycle {
    Lifecycle {
        state: State::Open,
        snoozed_until: None,
        resolution: None,
        count: 1,
        opened: now,
        updated: now,
    }
}

/// The content a record keeps when the need is reported again: the declared
/// content wins over any other, and otherwise the newer report does. Returns it, and
/// whether it changed.
pub fn merge(old: &Content, new: Content) -> (Content, bool) {
    if old.origin.how == How::Declared && new.origin.how != How::Declared {
        return (old.clone(), false);
    }
    let changed = *old != new;
    (new, changed)
}

/// Applies one step to a record, at `now`.
pub fn step(
    life: &Lifecycle,
    content: &Content,
    command: &Command<'_>,
    now: Timestamp,
) -> Result<(Lifecycle, Effect), Refusal> {
    let plan = decision::plan(life, content, command, now);
    apply(life, content, command, now, plan)
}

fn apply(
    life: &Lifecycle,
    content: &Content,
    command: &Command<'_>,
    now: Timestamp,
    plan: Option<decision::Decision>,
) -> Result<(Lifecycle, Effect), Refusal> {
    use decision::Decision::*;
    let invalid = || Refusal::Invalid("Vapor could not check this notification.".into());
    let plan = plan.ok_or_else(invalid)?;
    let mut next = life.clone();
    if let Some(resolution) = &life.resolution {
        return match (plan, command) {
            (Nothing, Command::Resolve { .. } | Command::Due) => Ok((next, Effect::Nothing)),
            (Finished, _) => Err(Refusal::Resolved(resolution.clone())),
            _ => Err(invalid()),
        };
    }
    let resolve = |next: &mut Lifecycle, reason: Reason, given: Option<&Given>| {
        next.state = State::Resolved;
        next.snoozed_until = None;
        next.resolution = Some(Resolution {
            reason,
            action: given.map(|g| g.action.clone()),
            value: given.and_then(|g| g.value.clone()),
            text: given.and_then(|g| g.text.clone()),
            at: now,
        });
    };
    let effect = match (plan, command) {
        (Count, Command::Report { changed: false })
        | (Refresh, Command::Report { changed: true }) => {
            next.count = next.count.saturating_add(1);
            if plan == Refresh {
                next.updated = later(life.updated, now);
                // The person put off what it said before, and has not read this.
                next.snoozed_until = None;
            }
            Effect::Updated
        }
        (Nothing, Command::Acknowledge | Command::Due) => Effect::Nothing,
        // Seen, still open and still counted.
        (Mark, Command::Acknowledge) => {
            next.state = State::Acknowledged;
            Effect::Acknowledged
        }
        (BadTime, Command::Snooze { .. }) => {
            return Err(Refusal::Invalid(
                "a snooze ends after now and within 7 days".into(),
            ));
        }
        (Postpone, Command::Snooze { until }) => {
            next.snoozed_until = Some(*until);
            Effect::Snoozed
        }
        (Expire, Command::Due) => {
            resolve(&mut next, Reason::Expired, None);
            Effect::Resolved(Reason::Expired)
        }
        (Wake, Command::Due) => {
            next.snoozed_until = None;
            Effect::SnoozeEnded
        }
        (Stale, Command::Answer { .. }) => return Err(Refusal::Stale),
        (CheckAnswer, Command::Answer { given, .. }) => {
            let request = content.request.as_ref().ok_or_else(|| {
                Refusal::Invalid("this notification asks nothing to answer".into())
            })?;
            given.check(request).map_err(Refusal::Invalid)?;
            resolve(&mut next, Reason::Answered, Some(given));
            Effect::Answered
        }
        (
            BadReason,
            Command::Resolve {
                reason: Reason::Answered,
            },
        ) => {
            return Err(Refusal::Invalid(
                "a notification resolves as answered only through an answer".into(),
            ));
        }
        (Close, Command::Resolve { reason }) if *reason != Reason::Answered => {
            resolve(&mut next, *reason, None);
            Effect::Resolved(*reason)
        }
        _ => return Err(invalid()),
    };
    Ok((next, effect))
}

/// When the record next needs the clock: its expiry or the end of its snooze, whichever
/// is first. `None` once resolved.
pub fn due_at(life: &Lifecycle, content: &Content) -> Option<Timestamp> {
    decision::due_at(life, content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{
        AnswerKind, AnswerPath, Need, Origin, Refs, Request, RequestAction, Urgency,
    };
    use proptest::prelude::*;
    use serde_json::json;

    fn content() -> Content {
        Content {
            need: Need::Question,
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

    #[test]
    fn the_first_answer_applies_and_the_second_learns_which() {
        let c = content();
        let life = open(t(0));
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

    #[test]
    fn an_answer_to_a_version_the_record_left_is_refused() {
        let c = content();
        let life = open(t(0));
        let (changed, _) = step(&life, &c, &Command::Report { changed: true }, t(0)).unwrap();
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
        let (same, _) = step(&changed, &c, &Command::Report { changed: false }, t(9)).unwrap();
        assert_eq!(same.updated, changed.updated);
        assert_eq!(same.count, 3);
    }

    #[test]
    fn acknowledging_keeps_the_record_open() {
        let c = content();
        let life = open(t(0));
        let (acked, effect) = step(&life, &c, &Command::Acknowledge, t(1)).unwrap();
        assert_eq!(effect, Effect::Acknowledged);
        assert_eq!(acked.state, State::Acknowledged);
        assert!(acked.resolution.is_none());
        assert_eq!(due_at(&acked, &c), None);
        assert_eq!(
            step(&acked, &c, &Command::Acknowledge, t(2)).unwrap().1,
            Effect::Nothing
        );
    }

    #[test]
    fn a_snooze_that_ends_on_an_open_record_makes_it_due_again() {
        let c = content();
        let life = open(t(0));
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
        assert_eq!(effect, Effect::SnoozeEnded);
        assert_eq!(back.snoozed_until, None);
        for bad in [t(2), t(1), t(2 + MAX_SNOOZE_MS + 1)] {
            assert!(step(&acked, &c, &Command::Snooze { until: bad }, t(2)).is_err());
        }
    }

    #[test]
    fn an_expired_request_resolves_as_expired() {
        let mut c = content();
        c.request.as_mut().unwrap().expires = Some(t(1000));
        let life = open(t(0));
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
        let (kept, changed) = merge(&declared, detected.clone());
        assert_eq!(kept, declared);
        assert!(!changed);
        let (taken, changed) = merge(&detected, declared.clone());
        assert_eq!(taken, declared);
        assert!(changed);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Ack,
        Resolve(usize),
        Due,
        Snooze(u64),
        Answer(usize, bool),
        Report(bool),
    }

    #[test]
    fn a_missing_or_mismatched_rule_cannot_write_an_answer() {
        let c = content();
        let before = open(t(0));
        let given = choose("staging");
        let command = Command::Answer {
            given: &given,
            seen: Some(before.updated),
        };
        for plan in [
            None,
            Some(decision::Decision::Close),
            Some(decision::Decision::Wake),
        ] {
            assert!(matches!(
                apply(&before, &c, &command, t(1), plan),
                Err(Refusal::Invalid(_))
            ));
        }
        let closed = step(&before, &c, &command, t(1)).unwrap().0;
        assert!(matches!(
            apply(
                &closed,
                &c,
                &command,
                t(1),
                Some(decision::Decision::CheckAnswer)
            ),
            Err(Refusal::Invalid(_))
        ));
        assert_eq!(
            step(&closed, &c, &command, t(2)),
            Err(Refusal::Resolved(closed.resolution.unwrap()))
        );
    }

    #[test]
    fn expiry_at_the_snooze_deadline_resolves_once_without_a_reminder() {
        let mut c = content();
        c.request.as_mut().unwrap().expires = Some(t(3));
        let snoozed = step(&open(t(0)), &c, &Command::Snooze { until: t(3) }, t(0))
            .unwrap()
            .0;
        assert_eq!(due_at(&snoozed, &c), Some(t(3)));
        let (closed, effect) = step(&snoozed, &c, &Command::Due, t(3)).unwrap();
        assert_eq!(effect, Effect::Resolved(Reason::Expired));
        assert_eq!(effect.events(), &["notification.resolved"]);
        assert_eq!(due_at(&closed, &c), None);
        assert_eq!(
            step(&closed, &c, &Command::Due, t(9)),
            Ok((closed, Effect::Nothing))
        );
    }

    #[cfg(feature = "blood")]
    #[test]
    fn the_linked_rule_agrees_on_every_command_and_clock_boundary() {
        let given = choose("staging");
        let invalid = choose("unknown");
        let zero = Timestamp::from_millis(0);
        let max = Timestamp::from_millis(u64::MAX);
        let mut c = content();
        for now in [zero, t(0), max] {
            let at = [
                None,
                Some(zero),
                Some(t(0)),
                Some(t(1)),
                Some(now),
                Some(max),
            ];
            let plain = open(t(0));
            let mut seen = plain.clone();
            seen.state = State::Acknowledged;
            let closed = step(
                &plain,
                &c,
                &Command::Resolve {
                    reason: Reason::Cleared,
                },
                now,
            )
            .unwrap()
            .0;
            for mut life in [plain, seen, closed] {
                for snooze in at {
                    life.snoozed_until = snooze;
                    for expiry in at {
                        c.request.as_mut().unwrap().expires = expiry;
                        let expected = if life.state == State::Resolved {
                            None
                        } else {
                            snooze.into_iter().chain(expiry).min()
                        };
                        assert_eq!(due_at(&life, &c), expected);
                        for command in [
                            Command::Report { changed: false },
                            Command::Report { changed: true },
                            Command::Acknowledge,
                            Command::Snooze { until: now },
                            Command::Snooze {
                                until: after(now, 1),
                            },
                            Command::Snooze {
                                until: after(now, MAX_SNOOZE_MS),
                            },
                            Command::Snooze {
                                until: after(now, MAX_SNOOZE_MS + 1),
                            },
                            Command::Due,
                            Command::Answer {
                                given: &given,
                                seen: None,
                            },
                            Command::Answer {
                                given: &given,
                                seen: Some(life.updated),
                            },
                            Command::Answer {
                                given: &given,
                                seen: Some(t(1)),
                            },
                            Command::Answer {
                                given: &invalid,
                                seen: Some(t(1)),
                            },
                            Command::Answer {
                                given: &invalid,
                                seen: Some(life.updated),
                            },
                            Command::Resolve {
                                reason: Reason::Answered,
                            },
                            Command::Resolve {
                                reason: Reason::Cleared,
                            },
                        ] {
                            let expected = decision::reference(&life, &c, &command, now);
                            assert_eq!(decision::plan(&life, &c, &command, now), Some(expected));
                            assert_eq!(
                                step(&life, &c, &command, now),
                                apply(&life, &c, &command, now, Some(expected))
                            );
                        }
                    }
                }
            }
        }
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
        fn the_lifecycle_keeps_its_rules(ops in proptest::collection::vec((op(), 0u64..MAX_SNOOZE_MS), 1..40)) {
            let c = content();
            let options = ["staging", "production", "qa"];
            let mut now = t(0);
            let mut life = open(now);
            let mut applied: Option<Resolution> = None;
            for (op, wait) in ops {
                now = after(now, wait);
                let before = life.clone();
                let given = match &op {
                    Op::Answer(i, _) => Some(choose(options[*i])),
                    _ => None,
                };
                let command = match &op {
                    Op::Report(changed) => Command::Report { changed: *changed },
                    Op::Ack => Command::Acknowledge,
                    Op::Snooze(ms) => Command::Snooze { until: after(now, *ms) },
                    Op::Due => Command::Due,
                    Op::Answer(_, seen) => Command::Answer {
                        given: given.as_ref().unwrap(),
                        seen: seen.then_some(before.updated),
                    },
                    Op::Resolve(i) => Command::Resolve { reason: Reason::ALL[*i] },
                };
                let plan = decision::reference(&before, &c, &command, now);
                prop_assert_eq!(decision::plan(&before, &c, &command, now), Some(plan));
                match step(&before, &c, &command, now) {
                    Ok((next, effect)) => {
                        prop_assert!(next.count >= before.count);
                        prop_assert!(next.updated >= before.updated);
                        if before.state == State::Resolved {
                            prop_assert_eq!(&next, &before);
                            prop_assert_eq!(effect, Effect::Nothing);
                        }
                        if before.state == State::Acknowledged {
                            prop_assert_ne!(next.state, State::Open);
                        }
                        if next.state == State::Resolved {
                            prop_assert_eq!(due_at(&next, &c), None);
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
