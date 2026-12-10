// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Vapor's triggers, without I/O: the definition a person writes, the pattern matcher,
//! the overlap policy, the keys that make each firing unique, and the decision for one
//! event. `vapor-store` keeps triggers and firings, and `vapord` runs the evaluator
//! that reads the event log by cursor.

pub mod definition;
pub mod pattern;

pub use definition::{Action, Definition, Filter, Overlap, Source, Types};

use vapor_events::{Event, Subject, Trust};

/// The feature a daemon that serves triggers lists at `GET /v2/meta`.
pub const TRIGGERS_FEATURE: &str = "triggers";

/// The longest chain of events, each caused by the one before, that can still fire
/// a trigger. An event deeper than this suppresses the firing and says so.
pub const MAX_DEPTH: u32 = 16;

/// The event types a firing records. Each has the trigger as subject.
pub const FIRED: &str = "trigger.fired";
pub const SUPPRESSED: &str = "trigger.suppressed";

/// What makes a firing unique within its trigger. A second firing with the same key
/// is the same firing, so a repeated delivery or a restart cannot fire twice.
// spec[impl trigger.fire.once]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FiringKey {
    /// An event source: the event's position in the log.
    Event(u64),
    /// A firing by hand: the caller's idempotency id.
    Manual(String),
}

impl FiringKey {
    /// A manual key from the caller's id: 1 to 128 visible characters.
    pub fn manual(id: &str) -> Result<Self, String> {
        if (1..=128).contains(&id.len()) && !id.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            Ok(Self::Manual(id.to_owned()))
        } else {
            Err("the request id is 1 to 128 visible characters with no spaces".into())
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        if let Some(seq) = value.strip_prefix("event/") {
            return seq
                .parse()
                .map(Self::Event)
                .map_err(|_| format!("invalid firing key {value:?}"));
        }
        match value.strip_prefix("manual/") {
            Some(id) => Self::manual(id),
            None => Err(format!("invalid firing key {value:?}")),
        }
    }

    /// The firing's id: its trigger and its key. It is also the idempotency key
    /// every action of the firing carries.
    pub fn firing_id(&self, trigger: &str) -> String {
        format!("{trigger}:{self}")
    }
}

impl std::fmt::Display for FiringKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Event(seq) => write!(f, "event/{seq}"),
            Self::Manual(id) => write!(f, "manual/{id}"),
        }
    }
}

/// Why an event does not concern a trigger. Nothing is recorded for these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Miss {
    /// The trigger is disabled.
    Disabled,
    /// The event is from before the trigger was created or last enabled.
    Earlier,
    /// No source selects the event's type.
    Type,
    /// A source selects the type, and its envelope fields or data pattern do not match.
    Filter,
    /// The event came through the v1 emit route and no source names `legacy`.
    Legacy,
    /// The trigger's own firing is in the event's cause chain.
    OwnAction,
    /// The event is past the depth where a firing is suppressed. Recording another
    /// suppression would add a deeper event, so nothing is recorded.
    PastLimit,
}

impl Miss {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "the trigger is disabled",
            Self::Earlier => "the event is older than the trigger or its last enable",
            Self::Type => "no source selects this event type",
            Self::Filter => "the event does not match the source's fields or data pattern",
            Self::Legacy => {
                "the event came through the v1 emit route, and no source accepts trust legacy"
            }
            Self::OwnAction => "the trigger's own action caused this event",
            Self::PastLimit => "the event is deeper than the depth where firings are suppressed",
        }
    }
}

/// Why a matching event did not fire. These are recorded as suppressed firings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Suppressed {
    /// Overlap `skip`, and an earlier firing has not finished.
    Busy,
    /// The event is deeper in a chain of triggers than [`MAX_DEPTH`].
    TooDeep,
}

impl Suppressed {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "overlap skip: an earlier firing had not finished",
            Self::TooDeep => "the chain of triggers that led here is longer than 16 events",
        }
    }
}

/// What one event does to one trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    NoMatch(Miss),
    /// Record a new firing for the named source.
    Fire {
        source: String,
    },
    /// Merge into the newest unfinished firing.
    Merge {
        source: String,
    },
    /// Record a suppressed firing with the reason.
    Suppress {
        source: String,
        reason: Suppressed,
    },
}

/// A stored trigger as the evaluator sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Armed {
    pub id: String,
    pub definition: Definition,
    pub enabled: bool,
    /// The log position of the trigger's creation or last enable. It matches only
    /// events after it.
    pub since: u64,
    /// The stored revision the definition was read at.
    pub revision: u64,
}

fn field_ok(wanted: &[String], actual: Option<&str>) -> bool {
    wanted.is_empty() || actual.is_some_and(|a| wanted.iter().any(|w| w == a))
}

/// Whether `event` passes `filter`'s envelope fields and data pattern. The legacy
/// rule is applied by [`decide`].
// spec[impl trigger.match.patterns]
pub fn filter_matches(filter: &Filter, event: &Event) -> bool {
    let subject = event.subject.to_string();
    field_ok(&filter.subject, Some(&subject))
        && field_ok(&filter.source, Some(&event.source))
        && field_ok(&filter.session, event.refs.session.as_deref())
        && field_ok(&filter.mission, event.refs.mission.as_deref())
        && field_ok(&filter.harness, event.refs.harness.as_deref())
        && field_ok(&filter.project, event.refs.project.as_deref())
        && (filter.trust.is_empty() || filter.trust.contains(&event.trust))
        && filter
            .data
            .as_ref()
            .is_none_or(|p| pattern::matches(p, &event.data))
}

/// Decides what `event` does to `trigger`.
///
/// `chain` lists the triggers whose firings caused the event, from
/// [`chain_triggers`]. `unfinished` is how many of the trigger's firings have not
/// finished their actions: recorded and waiting, or running a command. Only a
/// trigger with a `run` action has firings that stay unfinished while later events
/// are decided; `emit` and `notify` finish in the pass that records them.
// spec[impl trigger.match.no-legacy]
// spec[impl trigger.loop.self]
// spec[impl trigger.loop.depth]
pub fn decide(trigger: &Armed, event: &Event, chain: &[String], unfinished: usize) -> Outcome {
    if !trigger.enabled {
        return Outcome::NoMatch(Miss::Disabled);
    }
    if event.seq <= trigger.since {
        return Outcome::NoMatch(Miss::Earlier);
    }
    let typed: Vec<&Source> = trigger
        .definition
        .on
        .iter()
        .filter(|s| s.types.covers(event.event_type.as_str()))
        .collect();
    if typed.is_empty() {
        return Outcome::NoMatch(Miss::Type);
    }
    let mut miss = Miss::Filter;
    let source = typed.into_iter().find(|s| {
        if event.trust == Trust::Legacy && !s.filter.trust.contains(&Trust::Legacy) {
            miss = Miss::Legacy;
            return false;
        }
        filter_matches(&s.filter, event)
    });
    let Some(source) = source else {
        return Outcome::NoMatch(miss);
    };
    if !trigger.definition.reentrant && chain.contains(&trigger.id) {
        return Outcome::NoMatch(Miss::OwnAction);
    }
    let source = source.id.clone();
    // A suppression is recorded once, at the first depth past the limit. Its own
    // event is deeper still, so a reentrant trigger on it cannot go on forever.
    if event.depth > MAX_DEPTH + 1 {
        return Outcome::NoMatch(Miss::PastLimit);
    }
    if event.depth > MAX_DEPTH {
        return Outcome::Suppress {
            source,
            reason: Suppressed::TooDeep,
        };
    }
    match trigger.definition.overlap {
        _ if unfinished == 0 => Outcome::Fire { source },
        Overlap::Coalesce => Outcome::Merge { source },
        Overlap::Skip => Outcome::Suppress {
            source,
            reason: Suppressed::Busy,
        },
        Overlap::Parallel(n) if unfinished < n as usize => Outcome::Fire { source },
        Overlap::Parallel(_) => Outcome::Merge { source },
    }
}

/// Whether a firing of a trigger with this overlap policy may start its command
/// while `running` of the same trigger's commands run. `coalesce` and `skip` run one
/// at a time, so a firing merged while one ran starts once it ends; `parallel` runs
/// up to its number.
// spec[impl trigger.overlap.policy]
pub fn may_start(overlap: Overlap, running: usize) -> bool {
    match overlap {
        Overlap::Coalesce | Overlap::Skip => running == 0,
        Overlap::Parallel(n) => running < n as usize,
    }
}

/// One step of a cause chain: an event's type, subject, and cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub event_type: String,
    pub subject: Subject,
    pub cause: Option<u64>,
}

impl Link {
    pub fn of(event: &Event) -> Self {
        Self {
            event_type: event.event_type.as_str().to_owned(),
            subject: event.subject.clone(),
            cause: event.cause,
        }
    }
}

/// The triggers whose firings are in `event`'s cause chain: the event itself and
/// each cause before it, read with `cause_of`, for at most [`MAX_DEPTH`] steps. A
/// firing appears in the chain as its `trigger.fired` or `trigger.suppressed` event,
/// which names its trigger as subject; what its actions record names that event as
/// cause, so the walk reaches it. A cause retention has removed ends the walk.
///
/// Also returns the chain's root: the position of the earliest event the walk
/// reached, which every firing the chain causes is counted against.
pub fn chain_triggers(
    event: &Event,
    mut cause_of: impl FnMut(u64) -> Option<Link>,
) -> (Vec<String>, u64) {
    let mut out = Vec::new();
    let mut link = Some(Link::of(event));
    let mut root = event.seq;
    let mut steps = 0;
    while let Some(here) = link {
        if matches!(here.event_type.as_str(), FIRED | SUPPRESSED)
            && here.subject.kind() == "trigger"
            && !out.iter().any(|id| id == here.subject.id())
        {
            out.push(here.subject.id().to_owned());
        }
        steps += 1;
        if steps > MAX_DEPTH {
            break;
        }
        link = here.cause.and_then(|seq| {
            let found = cause_of(seq);
            if found.is_some() {
                root = seq;
            }
            found
        });
    }
    (out, root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use vapor_events::{EventType, Refs, Timestamp};

    fn event(seq: u64, event_type: &str, trust: Trust, data: serde_json::Value) -> Event {
        Event {
            seq,
            id: seq.to_string(),
            source: "daemon".into(),
            event_type: EventType::parse(event_type).unwrap(),
            time: Timestamp::from_millis(1),
            received: Timestamp::from_millis(1),
            host: "h".into(),
            subject: Subject::new("session", "s1").unwrap(),
            refs: Refs {
                session: Some("s1".into()),
                ..Refs::default()
            },
            cause: None,
            depth: 0,
            trust,
            verified: None,
            data,
        }
    }

    fn armed(id: &str, value: serde_json::Value) -> Armed {
        Armed {
            id: id.into(),
            definition: Definition::parse(&value).unwrap(),
            enabled: true,
            since: 0,
            revision: 1,
        }
    }

    fn on_end(overlap: serde_json::Value) -> Armed {
        let mut v = json!({"name": "on-end", "on": [{"id": "end", "event": "session.ended"}], "do": [{"emit": "done"}]});
        if let Some(map) = overlap.as_object() {
            for (k, val) in map {
                v[k] = val.clone();
            }
        }
        armed("t-1", v)
    }

    // spec[verify trigger.match.patterns]
    #[test]
    fn a_trigger_selects_by_type_session_and_data() {
        let trigger = armed(
            "t-1",
            json!({"name": "x", "on": [{"id": "fail", "event": "session.*",
                   "match": {"session": ["s1"], "data": {"exit_code": [{"anything-but": 0}]}}}],
                   "do": [{"notify": "failed"}]}),
        );
        let failed = event(5, "session.ended", Trust::Internal, json!({"exit_code": 2}));
        assert_eq!(
            decide(&trigger, &failed, &[], 0),
            Outcome::Fire {
                source: "fail".into()
            }
        );
        let ok = event(6, "session.ended", Trust::Internal, json!({"exit_code": 0}));
        assert_eq!(
            decide(&trigger, &ok, &[], 0),
            Outcome::NoMatch(Miss::Filter)
        );
        let mut other = failed.clone();
        other.refs.session = Some("s2".into());
        assert_eq!(
            decide(&trigger, &other, &[], 0),
            Outcome::NoMatch(Miss::Filter)
        );
        let harness = event(7, "harness.updated", Trust::Internal, json!({}));
        assert_eq!(
            decide(&trigger, &harness, &[], 0),
            Outcome::NoMatch(Miss::Type)
        );
    }

    // spec[verify trigger.match.no-legacy]
    #[test]
    fn a_legacy_event_matches_only_a_source_that_names_legacy() {
        let plain = on_end(json!({}));
        let legacy = event(5, "session.ended", Trust::Legacy, json!({}));
        assert_eq!(
            decide(&plain, &legacy, &[], 0),
            Outcome::NoMatch(Miss::Legacy)
        );
        let internal_only = armed(
            "t-2",
            json!({"name": "x", "on": [{"event": "session.ended", "match": {"trust": ["internal"]}}], "do": [{"notify": "x"}]}),
        );
        assert_eq!(
            decide(&internal_only, &legacy, &[], 0),
            Outcome::NoMatch(Miss::Legacy)
        );
        let named = armed(
            "t-3",
            json!({"name": "x", "on": [{"id": "old", "event": "session.ended", "match": {"trust": ["legacy"]}}], "do": [{"notify": "x"}]}),
        );
        assert_eq!(
            decide(&named, &legacy, &[], 0),
            Outcome::Fire {
                source: "old".into()
            }
        );
        let internal = event(6, "session.ended", Trust::Internal, json!({}));
        assert_eq!(
            decide(&named, &internal, &[], 0),
            Outcome::NoMatch(Miss::Filter)
        );
    }

    #[test]
    fn overlap_policies_decide_what_a_busy_trigger_does() {
        let ended = event(5, "session.ended", Trust::Internal, json!({}));
        let fire = Outcome::Fire {
            source: "end".into(),
        };
        let merge = Outcome::Merge {
            source: "end".into(),
        };
        let coalesce = on_end(json!({}));
        assert_eq!(decide(&coalesce, &ended, &[], 0), fire);
        assert_eq!(decide(&coalesce, &ended, &[], 1), merge);
        let skip = on_end(json!({"overlap": "skip"}));
        assert_eq!(
            decide(&skip, &ended, &[], 1),
            Outcome::Suppress {
                source: "end".into(),
                reason: Suppressed::Busy
            }
        );
        let parallel = on_end(json!({"overlap": "parallel", "parallel": 2}));
        assert_eq!(decide(&parallel, &ended, &[], 1), fire);
        assert_eq!(decide(&parallel, &ended, &[], 2), merge);
        assert_eq!(decide(&parallel, &ended, &[], 3), merge);
    }

    // What waits starts only when its trigger's policy lets it: one command at a
    // time for coalesce and skip, up to N for parallel.
    // spec[verify trigger.overlap.policy]
    #[test]
    fn a_waiting_firing_starts_when_its_policy_allows() {
        for one_at_a_time in [Overlap::Coalesce, Overlap::Skip] {
            assert!(may_start(one_at_a_time, 0));
            assert!(!may_start(one_at_a_time, 1));
        }
        assert!(may_start(Overlap::Parallel(3), 2));
        assert!(!may_start(Overlap::Parallel(3), 3));
    }

    #[test]
    fn disabled_and_older_events_do_not_concern_a_trigger() {
        let ended = event(5, "session.ended", Trust::Internal, json!({}));
        let mut trigger = on_end(json!({}));
        trigger.since = 5;
        assert_eq!(
            decide(&trigger, &ended, &[], 0),
            Outcome::NoMatch(Miss::Earlier)
        );
        trigger.since = 4;
        trigger.enabled = false;
        assert_eq!(
            decide(&trigger, &ended, &[], 0),
            Outcome::NoMatch(Miss::Disabled)
        );
    }

    // spec[verify trigger.loop.self]
    #[test]
    fn a_trigger_does_not_fire_on_what_its_own_action_caused_unless_reentrant() {
        let on_emitted = |reentrant: bool| {
            armed(
                "t-a",
                json!({"name": "a", "on": [{"id": "e", "event": "user.again"}], "do": [{"emit": "again"}], "reentrant": reentrant}),
            )
        };
        // t-a fired on event 1 (trigger.fired at 2), and its emit recorded event 3.
        let log = |seq: u64| -> Option<Link> {
            match seq {
                2 => Some(Link {
                    event_type: FIRED.into(),
                    subject: Subject::new("trigger", "t-a").unwrap(),
                    cause: Some(1),
                }),
                1 => Some(Link {
                    event_type: "session.ended".into(),
                    subject: Subject::new("session", "s1").unwrap(),
                    cause: None,
                }),
                _ => None,
            }
        };
        let mut emitted = event(3, "user.again", Trust::Internal, json!({}));
        emitted.subject = Subject::new("trigger", "t-a").unwrap();
        emitted.cause = Some(2);
        emitted.depth = 2;
        let (chain, root) = chain_triggers(&emitted, log);
        assert_eq!(chain, vec!["t-a".to_owned()]);
        assert_eq!(root, 1, "the session ending is the chain's root");
        assert_eq!(
            decide(&on_emitted(false), &emitted, &chain, 0),
            Outcome::NoMatch(Miss::OwnAction)
        );
        assert_eq!(
            decide(&on_emitted(true), &emitted, &chain, 0),
            Outcome::Fire { source: "e".into() }
        );
        // Another trigger fires on it.
        let other = armed(
            "t-b",
            json!({"name": "b", "on": [{"event": "user.again"}], "do": [{"notify": "x"}]}),
        );
        assert!(matches!(
            decide(&other, &emitted, &chain, 0),
            Outcome::Fire { .. }
        ));
    }

    // spec[verify trigger.loop.depth]
    #[test]
    fn a_chain_past_the_depth_limit_is_suppressed_with_its_reason() {
        let trigger = on_end(json!({}));
        let mut deep = event(9, "session.ended", Trust::Internal, json!({}));
        deep.depth = MAX_DEPTH + 1;
        assert_eq!(
            decide(&trigger, &deep, &[], 0),
            Outcome::Suppress {
                source: "end".into(),
                reason: Suppressed::TooDeep
            }
        );
        assert!(Suppressed::TooDeep.as_str().contains("16"));
        // The suppression's own event is one deeper, and a reentrant trigger listening
        // for it records nothing more: the chain ends.
        let reentrant = armed(
            "r",
            json!({"name": "r", "on": [{"event": "trigger.*"}], "do": [{"notify": "x"}], "reentrant": true}),
        );
        let mut suppressed = event(10, "trigger.suppressed", Trust::Internal, json!({}));
        suppressed.depth = MAX_DEPTH + 1;
        assert!(matches!(
            decide(&reentrant, &suppressed, &[], 0),
            Outcome::Suppress { .. }
        ));
        suppressed.depth = MAX_DEPTH + 2;
        assert_eq!(
            decide(&reentrant, &suppressed, &[], 0),
            Outcome::NoMatch(Miss::PastLimit)
        );
        // The walk itself stops at the limit, whatever the log holds.
        let mut walked = 0;
        let looped = |_: u64| {
            walked += 1;
            Some(Link {
                event_type: FIRED.into(),
                subject: Subject::new("trigger", "t-x").unwrap(),
                cause: Some(1),
            })
        };
        let mut start = deep.clone();
        start.cause = Some(1);
        assert_eq!(chain_triggers(&start, looped).0, vec!["t-x".to_owned()]);
        assert_eq!(walked, MAX_DEPTH as usize);
    }

    #[test]
    fn firing_keys_round_trip_and_name_their_firing() {
        for key in [FiringKey::Event(42), FiringKey::manual("req-1").unwrap()] {
            assert_eq!(FiringKey::parse(&key.to_string()).unwrap(), key);
        }
        assert_eq!(FiringKey::Event(42).firing_id("t-1"), "t-1:event/42");
        assert!(FiringKey::manual("has space").is_err());
        assert!(FiringKey::manual("").is_err());
        assert!(FiringKey::parse("event/x").is_err());
    }
}
