// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor's event log, without I/O: the envelope, the type registry, the mapping from
//! today's `PoolEvent` broadcasts, and the rules for appending, paging by cursor,
//! retention, and reconciliation at start. `vapor-store` keeps the rows and `vapord`
//! serves them.

pub mod envelope;
pub mod map;
#[cfg(test)]
mod paging_tests;
pub mod query;
pub mod registry;

pub use envelope::{Class, Event, EventType, MAX_DATA_BYTES, Refs, Subject, Timestamp, Trust};
pub use query::PageQuery;
pub use registry::{
    EVENTS_FEATURE, FAMILIES, Family, Feature, Guarantee, OPEN_FAMILIES, OpenFamily,
    REPORTS_FEATURE, RESERVED_PREFIXES, RESTART_IN_PLACE_FEATURE, TypeSpec, class_of, lookup,
    open_family,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// The source the daemon writes for events it records itself.
pub const DAEMON_SOURCE: &str = "daemon";

/// The most events one page carries.
pub const MAX_PAGE: usize = 500;

/// A built-in event before the daemon gives it a source, a trust mark, and a position.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub event_type: &'static str,
    pub subject: Subject,
    pub refs: Refs,
    /// When it happened, if the record says; otherwise the time it is recorded.
    pub time: Option<Timestamp>,
    pub data: Value,
}

/// One event ready to append. The store assigns `seq`, and `id` when the producer
/// has none.
#[derive(Debug, Clone, PartialEq)]
pub struct Append {
    /// The producer's own id for the change, when it has one. A producer that keeps
    /// its state outside the store derives it from the change, so re-sending after a
    /// restart is a no-op.
    pub id: Option<String>,
    pub source: String,
    pub event_type: EventType,
    pub class: Class,
    pub time: Timestamp,
    pub received: Timestamp,
    pub host: String,
    pub subject: Subject,
    pub refs: Refs,
    pub cause: Option<u64>,
    pub depth: u32,
    pub trust: Trust,
    pub data: Value,
}

/// How the daemon came to record an event: the trust mark of the ingress path, and
/// the event that led to it, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Origin {
    pub trust: Trust,
    pub cause: Option<u64>,
    pub depth: u32,
}

impl Origin {
    pub const INTERNAL: Self = Self {
        trust: Trust::Internal,
        cause: None,
        depth: 0,
    };

    /// The origin of an event that `seq` led to. It keeps the trust mark of its cause,
    /// so a change a legacy report brought about is legacy too.
    pub const fn caused_by(self, seq: u64) -> Self {
        Self {
            trust: self.trust,
            cause: Some(seq),
            depth: self.depth.saturating_add(1),
        }
    }
}

impl Append {
    /// Builds an append for a built-in draft the daemon records itself.
    pub fn built_in(
        draft: Draft,
        host: &str,
        origin: Origin,
        received: Timestamp,
    ) -> Result<Self, String> {
        let class = class_of(draft.event_type)
            .ok_or_else(|| format!("unregistered event type {}", draft.event_type))?;
        let append = Self {
            id: None,
            source: DAEMON_SOURCE.to_owned(),
            event_type: EventType::parse(draft.event_type)?,
            class,
            time: draft.time.unwrap_or(received),
            received,
            host: host.to_owned(),
            subject: draft.subject,
            refs: draft.refs,
            cause: origin.cause,
            depth: origin.depth,
            trust: origin.trust,
            data: draft.data,
        };
        append.check()?;
        Ok(append)
    }

    /// Refuses an event the log must not hold: an unregistered type, a class that
    /// differs from the registry's, data that is not a small JSON object, or an id or
    /// source in the wrong form.
    pub fn check(&self) -> Result<(), String> {
        let class = class_of(self.event_type.as_str())
            .ok_or_else(|| format!("unregistered event type {}", self.event_type))?;
        if class != self.class {
            return Err(format!("{} is a {} event", self.event_type, class.as_str()));
        }
        if !self.data.is_object() {
            return Err("event data must be a JSON object".into());
        }
        if serde_json::to_vec(&self.data).map_or(true, |bytes| bytes.len() > MAX_DATA_BYTES) {
            return Err(format!("event data exceeds {MAX_DATA_BYTES} bytes"));
        }
        let token_ok = |value: &str| {
            !value.is_empty()
                && value.len() <= 256
                && !value.chars().any(|c| c.is_whitespace() || c.is_control())
        };
        if !token_ok(&self.source) || self.id.as_deref().is_some_and(|id| !token_ok(id)) {
            return Err("event source and id must be 1 to 256 visible characters".into());
        }
        Ok(())
    }
}

/// Events removed from before a reader's position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    /// The first position that is gone.
    pub from: u64,
    /// The last position that is gone.
    pub to: u64,
}

/// The gap a reader at `after` meets when retention removed every position up to
/// and including `pruned_through`.
pub const fn gap_after(after: u64, pruned_through: u64) -> Option<Gap> {
    if after < pruned_through {
        Some(Gap {
            from: after + 1,
            to: pruned_through,
        })
    } else {
        None
    }
}

/// One page of the log after a reader's position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub host: String,
    /// The identity of this log. It changes only when `vapor.db` is created again,
    /// and then every position a reader holds belongs to the old log.
    #[serde(default)]
    pub log: String,
    /// Events in position order, each after the reader's position.
    pub events: Vec<Event>,
    /// The position to ask after next. Past every event this page considered, so a
    /// filtered reader does not scan the same rows twice.
    pub next: u64,
    /// The latest position recorded on this host.
    pub head: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<Gap>,
}

impl Page {
    /// Finish a filtered page under the same snapshot that supplied the rows.
    pub fn for_reader(
        host: String,
        log: String,
        events: Vec<Event>,
        head: u64,
        gap: Option<Gap>,
        after: u64,
        limit: usize,
    ) -> Result<Self, String> {
        let next = checked_cursor(after, head, gap, limit, &events, None)?;
        Ok(Self {
            host,
            log,
            events,
            next,
            head,
            gap,
        })
    }

    /// Refuse a malformed page before the reader can advance past an event.
    pub fn check(&self, after: u64, limit: usize) -> Result<(), String> {
        checked_cursor(
            after,
            self.head,
            self.gap,
            limit,
            &self.events,
            Some(self.next),
        )
        .map(|_| ())
    }
}

fn checked_cursor(
    after: u64,
    head: u64,
    gap: Option<Gap>,
    limit: usize,
    events: &[Event],
    claimed: Option<u64>,
) -> Result<u64, String> {
    const INVALID: &str = "The daemon returned an inconsistent event page.";
    if !(1..=MAX_PAGE).contains(&limit) || events.len() > limit {
        return Err(INVALID.into());
    }
    let positions: Vec<_> = events.iter().map(|event| event.seq).collect();
    cursor(after, head, gap, limit, &positions, claimed).ok_or_else(|| INVALID.into())
}

#[cfg(feature = "blood")]
fn cursor(
    after: u64,
    head: u64,
    gap: Option<Gap>,
    limit: usize,
    positions: &[u64],
    claimed: Option<u64>,
) -> Option<u64> {
    vapor_core::event_cursor(
        after,
        head,
        gap.map(|g| (g.from, g.to)),
        limit,
        positions,
        claimed,
    )
}

#[cfg(not(feature = "blood"))]
use reference_cursor as cursor;

#[cfg(any(not(feature = "blood"), test))]
fn reference_cursor(
    after: u64,
    head: u64,
    gap: Option<Gap>,
    limit: usize,
    positions: &[u64],
    claimed: Option<u64>,
) -> Option<u64> {
    let start = if let Some(gap) = gap {
        if gap.from != after.checked_add(1)? || gap.to < gap.from || gap.to > head {
            return None;
        }
        gap.to
    } else {
        after
    };
    if !(1..=MAX_PAGE).contains(&limit)
        || positions.len() > limit
        || positions.first().is_some_and(|&first| first <= start)
        || positions.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return None;
    }
    let last = positions.last().copied().unwrap_or(start);
    let end = head.max(after);
    if let Some(next) = claimed {
        // Post-query redaction can shorten a page. Keep its progress
        // through hidden events without permitting a stall or a full
        // page that skips positions after the last visible event.
        let upper = if positions.len() == limit { last } else { end };
        (next >= last && next <= upper && next <= end && (after >= head || next > after))
            .then_some(next)
    } else if last > end {
        None
    } else {
        Some(if positions.len() == limit { last } else { end })
    }
}

/// One frame of `GET /v2/events/stream`. The first frame is always `hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum StreamFrame {
    /// The log the stream reads, and its latest position when the stream opened.
    Hello {
        host: String,
        log: String,
        head: u64,
    },
    Event {
        event: Box<Event>,
    },
    Gap {
        from: u64,
        to: u64,
    },
}

/// How long the log keeps events, and how many it keeps at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    pub max_age_ms: u64,
    pub max_rows: u64,
}

impl Retention {
    /// Thirty days, and at most 250,000 events.
    pub const DEFAULT: Self = Self {
        max_age_ms: 30 * 24 * 60 * 60 * 1000,
        max_rows: 250_000,
    };

    /// The position to prune through. Retention removes a prefix of the log, so a
    /// reader learns of every removal through one gap at its position.
    ///
    /// `aged_through` is the latest position recorded before the age limit, `head`
    /// the latest position, and `pruned_through` what earlier runs removed.
    pub fn prune_through(self, aged_through: Option<u64>, head: u64, pruned_through: u64) -> u64 {
        #[cfg(feature = "blood")]
        {
            vapor_core::retained_prefix(
                aged_through.unwrap_or(0),
                head,
                pruned_through,
                self.max_rows,
            )
        }
        #[cfg(not(feature = "blood"))]
        {
            reference_prefix(aged_through, head, pruned_through, self.max_rows)
        }
    }
}

#[cfg(any(not(feature = "blood"), test))]
fn reference_prefix(aged: Option<u64>, head: u64, previous: u64, capacity: u64) -> u64 {
    aged.unwrap_or(0)
        .max(head.saturating_sub(capacity))
        .max(previous)
        .min(head)
}

/// The two families whose state lives outside the store and is reconciled at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    Harness,
    Session,
}

impl Reconciled {
    pub const fn updated(self) -> &'static str {
        match self {
            Self::Harness => "harness.updated",
            Self::Session => "session.updated",
        }
    }

    pub const fn removed(self) -> &'static str {
        match self {
            Self::Harness => "harness.removed",
            Self::Session => "session.removed",
        }
    }

    const fn kind(self) -> &'static str {
        match self {
            Self::Harness => "harness",
            Self::Session => "session",
        }
    }
}

/// The last `updated` or `removed` event the log holds for one subject.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub event_type: String,
    pub data: Value,
}

/// The state of one harness or session as the daemon loaded it.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub subject: Subject,
    pub refs: Refs,
    pub data: Value,
}

fn without_reconciled(data: &Value) -> Value {
    let mut data = data.clone();
    if let Some(map) = data.as_object_mut() {
        map.remove("reconciled");
    }
    data
}

/// The correcting events for one family: an `updated` event with
/// `data.reconciled: true` for each loaded record that differs from the last one
/// recorded, and a `removed` event for each recorded one that did not load.
///
/// The session and harness families are appended after their in-memory change,
/// which a crash can lose; the daemon runs this at start to record what differs.
pub fn reconcile(
    family: Reconciled,
    loaded: &[Loaded],
    recorded: &BTreeMap<String, Recorded>,
) -> Vec<Draft> {
    let mut out = Vec::new();
    let mut present = std::collections::BTreeSet::new();
    for item in loaded {
        let key = item.subject.to_string();
        present.insert(key.clone());
        let same = recorded.get(&key).is_some_and(|last| {
            last.event_type == family.updated() && without_reconciled(&last.data) == item.data
        });
        if !same {
            let mut data = item.data.clone();
            if let Some(map) = data.as_object_mut() {
                map.insert("reconciled".into(), Value::Bool(true));
            }
            out.push(Draft {
                event_type: family.updated(),
                subject: item.subject.clone(),
                refs: item.refs.clone(),
                time: None,
                data,
            });
        }
    }
    for (key, last) in recorded {
        if present.contains(key) || last.event_type == family.removed() {
            continue;
        }
        let Ok(subject) = Subject::parse(key) else {
            continue;
        };
        if subject.kind() != family.kind() {
            continue;
        }
        let id = Some(subject.id().to_owned());
        let refs = match family {
            Reconciled::Harness => Refs {
                harness: id,
                ..Refs::default()
            },
            Reconciled::Session => Refs {
                session: id,
                ..Refs::default()
            },
        };
        out.push(Draft {
            event_type: family.removed(),
            subject,
            refs,
            time: None,
            data: serde_json::json!({ "reconciled": true }),
        });
    }
    out
}

/// One built-in type as `GET /v2/meta` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaType {
    pub name: String,
    pub family: String,
    pub class: Class,
    pub guarantee: String,
    pub emitted: bool,
}

/// An open family as `GET /v2/meta` lists it: any well-formed type under `prefix`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetaOpenFamily {
    pub prefix: String,
    pub class: Class,
    pub guarantee: String,
}

/// The state of this host's log as `GET /v2/meta` reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogStatus {
    /// The identity of the log; see [`Page::log`].
    pub id: String,
    /// The latest position recorded.
    pub head: u64,
    /// Broadcasts since the daemon started that the log failed to record. Live
    /// readers received them; the log does not hold them.
    pub lost: u64,
    /// When the latest of those was lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_lost: Option<Timestamp>,
}

/// The body of `GET /v2/meta`: what this daemon serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub host: String,
    pub features: Vec<Feature>,
    #[serde(default)]
    pub log: LogStatus,
    #[serde(default)]
    pub event_types: Vec<MetaType>,
    #[serde(default)]
    pub open_families: Vec<MetaOpenFamily>,
    #[serde(default)]
    pub reserved_prefixes: Vec<String>,
    #[serde(default)]
    pub v1_aliases: BTreeMap<String, Vec<String>>,
    /// The daemon's release version. Clients gate on `features`, never on this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The daemon protocol versions this release speaks.
    #[serde(
        default,
        rename = "daemonProtocol",
        skip_serializing_if = "Option::is_none"
    )]
    pub daemon_protocol: Option<ProtocolRange>,
    /// A release the daemon has installed and restarts into once no manager is thinking,
    /// or `null`. Absent from a daemon older than self-update.
    #[serde(
        default,
        rename = "updatePending",
        skip_serializing_if = "Option::is_none"
    )]
    pub update_pending: Option<Option<PendingUpdate>>,
    /// Sessions the daemon knows are running. A restart doesn't end them.
    #[serde(
        default,
        rename = "liveSessions",
        skip_serializing_if = "Option::is_none"
    )]
    pub live_sessions: Option<u32>,
    /// Work that a restart would cut short: turns of managers, and landings that are
    /// being advanced. An update waits until this is zero.
    #[serde(
        default,
        rename = "runningJobs",
        skip_serializing_if = "Option::is_none"
    )]
    pub running_jobs: Option<u32>,
}

/// The range of daemon protocol versions a release speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolRange {
    pub min: u32,
    pub max: u32,
}

/// The daemon protocol range of this build.
pub const DAEMON_PROTOCOL: ProtocolRange = ProtocolRange { min: 1, max: 1 };

/// A release waiting for the daemon to restart into it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdate {
    pub version: String,
}

impl Meta {
    /// The meta document for a daemon that serves the event log.
    pub fn for_host(host: &str, log: LogStatus) -> Self {
        let guarantee = |g: Guarantee| {
            serde_json::to_value(g)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        };
        Self {
            host: host.to_owned(),
            features: vec![Feature {
                name: EVENTS_FEATURE.to_owned(),
                levels: Vec::new(),
            }],
            log,
            event_types: FAMILIES
                .iter()
                .flat_map(|family| {
                    family.types.iter().map(move |spec| MetaType {
                        name: spec.name.to_owned(),
                        family: family.name.to_owned(),
                        class: spec.class,
                        guarantee: guarantee(family.guarantee),
                        emitted: spec.emitted,
                    })
                })
                .collect(),
            open_families: OPEN_FAMILIES
                .iter()
                .map(|family| MetaOpenFamily {
                    prefix: family.prefix.to_owned(),
                    class: family.class,
                    guarantee: guarantee(family.guarantee),
                })
                .collect(),
            reserved_prefixes: RESERVED_PREFIXES.iter().map(|p| (*p).to_owned()).collect(),
            v1_aliases: registry::V1_ALIASES
                .iter()
                .map(|(name, targets)| {
                    (
                        (*name).to_owned(),
                        targets.iter().map(|t| (*t).to_owned()).collect(),
                    )
                })
                .collect(),
            version: None,
            daemon_protocol: None,
            update_pending: None,
            live_sessions: None,
            running_jobs: None,
        }
    }

    pub fn has_feature(&self, name: &str) -> bool {
        self.features.iter().any(|feature| feature.name == name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn loaded(kind: &str, id: &str, data: Value) -> Loaded {
        Loaded {
            subject: Subject::new(kind, id).unwrap(),
            refs: Refs::default(),
            data,
        }
    }

    #[test]
    fn reconciliation_corrects_only_what_differs() {
        let recorded = BTreeMap::from([
            (
                "harness/a".to_owned(),
                Recorded {
                    event_type: "harness.updated".into(),
                    data: json!({"readiness": "ready"}),
                },
            ),
            (
                "harness/b".to_owned(),
                Recorded {
                    event_type: "harness.updated".into(),
                    data: json!({"readiness": "ready", "reconciled": true}),
                },
            ),
            (
                "harness/gone".to_owned(),
                Recorded {
                    event_type: "harness.updated".into(),
                    data: json!({}),
                },
            ),
            (
                "harness/old".to_owned(),
                Recorded {
                    event_type: "harness.removed".into(),
                    data: json!({}),
                },
            ),
        ]);
        let now = [
            loaded("harness", "a", json!({"readiness": "held"})),
            loaded("harness", "b", json!({"readiness": "ready"})),
            loaded("harness", "new", json!({"readiness": "ready"})),
        ];
        let drafts = reconcile(Reconciled::Harness, &now, &recorded);
        let summary: Vec<(String, &str, Value)> = drafts
            .iter()
            .map(|d| (d.subject.to_string(), d.event_type, d.data.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "harness/a".into(),
                    "harness.updated",
                    json!({"readiness": "held", "reconciled": true})
                ),
                (
                    "harness/new".into(),
                    "harness.updated",
                    json!({"readiness": "ready", "reconciled": true})
                ),
                (
                    "harness/gone".into(),
                    "harness.removed",
                    json!({"reconciled": true})
                ),
            ]
        );
        // Reconciling again against what it just recorded changes nothing.
        let mut after = recorded.clone();
        for draft in &drafts {
            after.insert(
                draft.subject.to_string(),
                Recorded {
                    event_type: draft.event_type.into(),
                    data: draft.data.clone(),
                },
            );
        }
        assert!(reconcile(Reconciled::Harness, &now, &after).is_empty());
    }

    #[test]
    fn retention_prunes_a_prefix_and_never_moves_back() {
        let policy = Retention {
            max_age_ms: 1000,
            max_rows: 10,
        };
        assert_eq!(policy.prune_through(None, 5, 0), 0);
        assert_eq!(policy.prune_through(Some(3), 5, 0), 3);
        assert_eq!(policy.prune_through(None, 25, 0), 15);
        assert_eq!(policy.prune_through(Some(2), 25, 18), 18);
        assert_eq!(policy.prune_through(Some(99), 25, 0), 25);
        assert_eq!(gap_after(4, 3), None);
        assert_eq!(gap_after(1, 3), Some(Gap { from: 2, to: 3 }));
    }

    #[test]
    fn an_append_for_an_unregistered_type_or_wrong_class_is_refused() {
        let draft = Draft {
            event_type: "session.updated",
            subject: Subject::new("session", "t1").unwrap(),
            refs: Refs::default(),
            time: None,
            data: json!({}),
        };
        let at = Timestamp::from_millis(5);
        let mut append = Append::built_in(draft.clone(), "h", Origin::INTERNAL, at).unwrap();
        assert_eq!(append.class, Class::State);
        assert_eq!(append.time, at);
        append.class = Class::Fact;
        assert!(append.check().is_err());
        let unknown = Draft {
            event_type: "session.exploded",
            ..draft.clone()
        };
        assert!(Append::built_in(unknown, "h", Origin::INTERNAL, at).is_err());
        let big = Draft {
            data: json!({ "x": "y".repeat(MAX_DATA_BYTES) }),
            ..draft
        };
        assert!(Append::built_in(big, "h", Origin::INTERNAL, at).is_err());
    }

    #[test]
    fn caused_events_keep_the_trust_of_their_cause() {
        let legacy = Origin {
            trust: Trust::Legacy,
            cause: None,
            depth: 0,
        };
        let caused = legacy.caused_by(41);
        assert_eq!(caused.trust, Trust::Legacy);
        assert_eq!((caused.cause, caused.depth), (Some(41), 1));
    }

    #[test]
    fn meta_lists_the_events_feature_and_every_type() {
        let meta = Meta::for_host("h", LogStatus::default());
        assert!(meta.has_feature(EVENTS_FEATURE));
        let count: usize = FAMILIES.iter().map(|f| f.types.len()).sum();
        assert_eq!(meta.event_types.len(), count);
        let bytes = serde_json::to_vec(&meta).unwrap();
        assert_eq!(serde_json::from_slice::<Meta>(&bytes).unwrap(), meta);
    }
}
