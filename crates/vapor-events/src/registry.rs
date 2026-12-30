// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The one list of built-in event types, grouped by family, with each family's
//! append guarantee, and the feature list a daemon serves at `GET /v2/meta`.

use crate::envelope::Class;
use serde::Serialize;

/// How a family's events are tied to the change they describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Guarantee {
    /// Appended in the store transaction of the change.
    Atomic,
    /// The producer commits first, then appends with an id derived from the change,
    /// and re-sends at start what the log lacks.
    Keyed,
    /// Appended after an in-memory change, and corrected at start by reconciliation.
    After,
    /// What the daemon saw when it saw it. Nothing is reconstructed after a crash.
    Observed,
}

/// One registered event type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TypeSpec {
    pub name: &'static str,
    pub class: Class,
    /// `true` when this daemon emits the type today. The rest are registered so
    /// the names are settled before their producers ship.
    pub emitted: bool,
}

/// A family of built-in types that share a producer and an append guarantee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Family {
    pub name: &'static str,
    pub guarantee: Guarantee,
    pub producer: &'static str,
    pub types: &'static [TypeSpec],
}

const fn fact(name: &'static str) -> TypeSpec {
    TypeSpec {
        name,
        class: Class::Fact,
        emitted: false,
    }
}

const fn state(name: &'static str) -> TypeSpec {
    TypeSpec {
        name,
        class: Class::State,
        emitted: false,
    }
}

const fn live(spec: TypeSpec) -> TypeSpec {
    TypeSpec {
        emitted: true,
        ..spec
    }
}

/// Every built-in family. The session and harness families exist today and are
/// appended after their change, because the pool ledger and the session table live
/// outside the store's transactions.
pub const FAMILIES: &[Family] = &[
    Family {
        name: "session",
        guarantee: Guarantee::After,
        producer: "The daemon's session table and the wrapper's reports",
        types: &[
            live(fact("session.started")),
            live(state("session.updated")),
            live(fact("session.titled")),
            live(fact("session.native.copied")),
            live(state("session.activity.changed")),
            live(fact("session.screen.redrawn")),
            fact("session.paused"),
            fact("session.resumed"),
            live(fact("session.ended")),
            live(fact("session.removed")),
        ],
    },
    Family {
        name: "session turn",
        guarantee: Guarantee::Keyed,
        producer: "The trail store",
        types: &[fact("session.turn.started"), fact("session.turn.ended")],
    },
    Family {
        name: "session switch",
        guarantee: Guarantee::After,
        producer: "The switch flow",
        types: &[
            fact("session.switch.requested"),
            live(fact("session.switch.attempt.rejected")),
            live(fact("session.switch.committed")),
            live(fact("session.switch.failed")),
            live(fact("session.switch.cancelled")),
        ],
    },
    Family {
        name: "trail",
        guarantee: Guarantee::Keyed,
        producer: "The trail store",
        types: &[
            fact("trail.opened"),
            fact("trail.extended"),
            state("trail.updated"),
            fact("trail.closed"),
            fact("trail.routing.recorded"),
            fact("trail.outcome.recorded"),
            fact("trail.adapter.unknown-seen"),
        ],
    },
    Family {
        name: "harness",
        guarantee: Guarantee::After,
        producer: "The pool ledger",
        types: &[
            live(fact("harness.added")),
            live(state("harness.updated")),
            live(fact("harness.removed")),
            live(fact("harness.held")),
            live(fact("harness.released")),
            live(fact("harness.signed_in")),
            fact("harness.signed_out"),
            live(state("harness.usage.observed")),
            live(fact("harness.limit.reached")),
            live(fact("harness.limit.reset")),
            live(fact("harness.reset.claimed")),
            live(fact("harness.reset_eligible")),
            live(fact("harness.lease.acquired")),
            live(fact("harness.lease.released")),
        ],
    },
    Family {
        name: "routing",
        guarantee: Guarantee::Keyed,
        producer: "The router",
        types: &[fact("routing.decided"), fact("routing.config.changed")],
    },
    Family {
        name: "mission",
        guarantee: Guarantee::Atomic,
        producer: "The mission store",
        types: &[
            fact("mission.created"),
            live(fact("mission.started")),
            live(fact("mission.ending")),
            live(fact("mission.moved")),
            fact("mission.updated"),
            fact("mission.woken"),
            fact("mission.run.started"),
            fact("mission.run.paused"),
            fact("mission.run.resumed"),
            fact("mission.run.ended"),
            fact("mission.run.stale"),
            fact("mission.session.ended"),
            fact("mission.paused"),
            fact("mission.resumed"),
            live(fact("mission.ended")),
        ],
    },
    Family {
        name: "fuel",
        guarantee: Guarantee::Atomic,
        producer: "The mission fuel ledger",
        types: &[
            fact("fuel.recorded"),
            fact("fuel.budget.crossed"),
            fact("fuel.replenished"),
        ],
    },
    Family {
        name: "files",
        guarantee: Guarantee::Keyed,
        producer: "The local file manifest",
        types: &[
            live(fact("file.added")),
            live(fact("file.available")),
            live(fact("file.trashed")),
            live(fact("file.restored")),
            live(fact("file.removed")),
            live(state("files.purge.paused")),
            live(state("files.quota.changed")),
        ],
    },
    Family {
        name: "plugin",
        guarantee: Guarantee::After,
        producer: "The plugin registry",
        types: &[
            fact("plugin.installed"),
            fact("plugin.updated"),
            fact("plugin.enabled"),
            fact("plugin.disabled"),
            fact("plugin.removed"),
            fact("plugin.failed"),
            fact("plugin.permission.requested"),
        ],
    },
    Family {
        name: "schedule",
        guarantee: Guarantee::Atomic,
        producer: "The clock",
        types: &[
            fact("schedule.due"),
            fact("schedule.deferred"),
            fact("schedule.missed"),
        ],
    },
    Family {
        name: "webhook",
        guarantee: Guarantee::Atomic,
        producer: "Webhook ingress",
        types: &[fact("webhook.received")],
    },
    Family {
        name: "trigger",
        guarantee: Guarantee::Atomic,
        producer: "The trigger evaluator",
        types: &[
            live(fact("trigger.created")),
            live(fact("trigger.updated")),
            live(fact("trigger.removed")),
            live(fact("trigger.fired")),
            live(fact("trigger.suppressed")),
            fact("trigger.held"),
            live(fact("trigger.action.finished")),
            live(fact("trigger.action.failed")),
        ],
    },
    Family {
        name: "approval",
        guarantee: Guarantee::After,
        producer: "The wrapper's approval supervisor",
        types: &[
            live(fact("approval.requested")),
            live(fact("approval.decided")),
        ],
    },
    Family {
        name: "approval.launch",
        guarantee: Guarantee::Observed,
        producer: "The enrolled wrapper observing its active PTY",
        types: &[live(fact("approval.launch.observed"))],
    },
    Family {
        name: "notification",
        guarantee: Guarantee::Atomic,
        producer: "The notification store",
        types: &[
            live(fact("notification.opened")),
            live(fact("notification.updated")),
            fact("notification.delivered"),
            live(fact("notification.acknowledged")),
            live(fact("notification.snoozed")),
            live(fact("notification.reminded")),
            live(fact("notification.answered")),
            live(fact("notification.resolved")),
        ],
    },
    Family {
        name: "machine",
        guarantee: Guarantee::Observed,
        producer: "The daemon's observers",
        types: &[
            fact("daemon.started"),
            fact("daemon.stopping"),
            fact("machine.woke"),
            fact("machine.sleeping"),
            fact("machine.power.changed"),
            live(fact("machine.presence.changed")),
        ],
    },
    Family {
        name: "browser",
        guarantee: Guarantee::Keyed,
        producer: "Vapor Browser",
        types: &[
            fact("browser.handoff.requested"),
            fact("browser.handoff.finished"),
        ],
    },
];

/// Top-level names only built-in producers may use. A plugin or a local program
/// cannot record an event under these with any trust mark other than `legacy`.
pub const RESERVED_PREFIXES: &[&str] = &[
    "session.",
    "trail.",
    "harness.",
    "routing.",
    "mission.",
    "fuel.",
    "file.",
    "files.",
    "forum.",
    "plugin.",
    "schedule.",
    "webhook.",
    "trigger.",
    "notification.",
    "daemon.",
    "machine.",
    "browser.",
    "approval.",
];

/// Names that flat plugin manifests and v1 clients use, and the types they resolve to.
pub const V1_ALIASES: &[(&str, &[&str])] = &[
    ("session_started", &["session.started"]),
    ("session_ended", &["session.ended"]),
    ("limit_hit", &["harness.limit.reached"]),
    ("handoff_committed", &["session.switch.committed"]),
    ("native_session_copied", &["session.native.copied"]),
    (
        "switch_missed",
        &["session.switch.failed", "session.switch.cancelled"],
    ),
    (
        "switch_attempt_rejected",
        &["session.switch.attempt.rejected"],
    ),
    ("screen_redrawn", &["session.screen.redrawn"]),
    (
        "approval_updated",
        &["approval.requested", "approval.decided"],
    ),
    ("reset_eligible", &["harness.reset_eligible"]),
    ("task_updated", &["session.updated"]),
    ("task_removed", &["session.removed"]),
    (
        "task_lifecycle",
        &[
            "session.started",
            "session.titled",
            "session.activity.changed",
            "session.ended",
        ],
    ),
    ("account_updated", &["harness.updated"]),
    ("usage_observed", &["harness.usage.observed"]),
    ("lease_acquired", &["harness.lease.acquired"]),
    ("lease_released", &["harness.lease.released"]),
];

/// A family whose type names are open: any well-formed type under its prefix
/// belongs to it, and no name in it is registered one by one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OpenFamily {
    /// The prefix every type in the family starts with, such as `user.`.
    pub prefix: &'static str,
    pub class: Class,
    pub guarantee: Guarantee,
    pub producer: &'static str,
}

/// The open families. `user.<name>` holds the events a person or a script names,
/// and a trigger's `emit` action records, in the firing's transaction.
pub const OPEN_FAMILIES: &[OpenFamily] = &[OpenFamily {
    prefix: "user.",
    class: Class::Fact,
    guarantee: Guarantee::Atomic,
    producer: "Trigger emit actions",
}];

/// The open family `name` belongs to: a well-formed type with at least one segment
/// after the family's prefix.
pub fn open_family(name: &str) -> Option<&'static OpenFamily> {
    OPEN_FAMILIES.iter().find(|family| {
        name.len() > family.prefix.len()
            && name.starts_with(family.prefix)
            && crate::envelope::EventType::parse(name).is_ok()
    })
}

/// The class of a registered type or of a type in an open family.
pub fn class_of(name: &str) -> Option<Class> {
    lookup(name)
        .map(|(_, spec)| spec.class)
        .or_else(|| open_family(name).map(|family| family.class))
}

/// Finds a built-in type and its family.
pub fn lookup(name: &str) -> Option<(&'static Family, &'static TypeSpec)> {
    FAMILIES.iter().find_map(|family| {
        family
            .types
            .iter()
            .find(|spec| spec.name == name)
            .map(|spec| (family, spec))
    })
}

/// Returns `true` when `name` falls under a reserved top-level name.
pub fn is_reserved(name: &str) -> bool {
    RESERVED_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The feature this crate registers in `GET /v2/meta`.
pub const EVENTS_FEATURE: &str = "events";

/// The feature a daemon lists in `GET /v2/meta` when it takes the wrapper's
/// lifecycle reports on `POST /v2/events/reports`.
pub const REPORTS_FEATURE: &str = "reports";

/// The feature a daemon lists in `GET /v2/meta` when SIGUSR2 makes it start its command
/// again in its own place, under the same process id.
pub const RESTART_IN_PLACE_FEATURE: &str = "restart-in-place";

/// The local session approval level that accepts launch-choice receipts.
pub const LAUNCH_CHOICE_LEVEL: &str = "launch-choice-v1";

/// The local session approval level that accepts native permission requests.
pub const NATIVE_HOOK_LEVEL: &str = "native-hook-v1";

/// One entry of the feature list: a name with optional levels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Feature {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::EventType;
    use std::collections::BTreeSet;

    #[test]
    fn every_type_is_unique_well_formed_and_under_its_reserved_prefix() {
        let mut seen = BTreeSet::new();
        for family in FAMILIES {
            for spec in family.types {
                assert!(seen.insert(spec.name), "{} registered twice", spec.name);
                EventType::parse(spec.name).unwrap();
                assert!(
                    is_reserved(spec.name),
                    "{} is outside the reserved names",
                    spec.name
                );
            }
        }
        for (alias, targets) in V1_ALIASES {
            for target in *targets {
                assert!(
                    lookup(target).is_some(),
                    "{alias} resolves to unknown {target}"
                );
            }
        }
        assert!(!is_reserved("ext.forum-lens.saved"));
        assert!(is_reserved("session.anything"));
        for family in OPEN_FAMILIES {
            assert!(!is_reserved(family.prefix), "{} is reserved", family.prefix);
            assert!(
                FAMILIES
                    .iter()
                    .all(|f| f.types.iter().all(|t| !t.name.starts_with(family.prefix)))
            );
        }
    }

    /// The registry fixture: every family with its types, the open families, the
    /// reserved prefixes, and the v1 aliases, keys sorted, lists in registry order.
    fn registry_fixture() -> serde_json::Value {
        fn sorted(value: serde_json::Value) -> serde_json::Value {
            use serde_json::Value;
            match value {
                Value::Object(map) => {
                    let mut pairs: Vec<(String, Value)> = map.into_iter().collect();
                    pairs.sort_by(|a, b| a.0.cmp(&b.0));
                    Value::Object(pairs.into_iter().map(|(k, v)| (k, sorted(v))).collect())
                }
                Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
                other => other,
            }
        }
        let aliases: Vec<_> = V1_ALIASES
            .iter()
            .map(|(alias, types)| serde_json::json!({ "alias": alias, "types": types }))
            .collect();
        let text = || serde_json::json!({"type":"string"});
        let unsigned = || serde_json::json!({"type":"integer","minimum":0});
        // A recorded event's data is an open JSON object. Registry names and event
        // families impose no narrower payload schema on older or newer producers.
        let event_schema = serde_json::json!({"$defs": {
            "EventType": {"type":"string"},
            "EventRefs": {"type":"object","required":[], "properties":{
                "session": text(), "mission": text(), "harness": text(), "project": text()
            }},
            "Event": {"type":"object","required":["seq","id","source","type","time","received","host","subject","trust"],"properties":{
                "seq":unsigned(), "id":text(), "source":text(), "type":{"$ref":"#/$defs/EventType"},
                "time":text(), "received":text(), "host":text(), "subject":text(),
                "refs":{"$ref":"#/$defs/EventRefs","default":{}}, "cause":{"anyOf":[unsigned(),{"type":"null"}],"default":null},
                "depth":{"type":"integer","minimum":0,"maximum":4294967295u64,"default":0}, "trust":{"type":"string","enum":["internal","declared","detected","external","legacy"]},
                "verified":{"anyOf":[text(),{"type":"null"}],"default":null}, "data":{"type":"object","default":{}}
            }}
        }});
        let event: crate::Event = serde_json::from_value(serde_json::json!({
            "seq":1, "id":"event-1", "source":"daemon","type":"session.started",
            "time":"2026-01-01T00:00:00.000Z","received":"2026-01-01T00:00:00.000Z",
            "host":"example","subject":"session/example","trust":"internal","data":{"generation":1}
        }))
        .unwrap();
        sorted(serde_json::json!({
            "registry": 1,
            "wire_schema": event_schema,
            "event_example": event,
            "families": FAMILIES,
            "open_families": OPEN_FAMILIES,
            "reserved_prefixes": RESERVED_PREFIXES,
            "v1_aliases": aliases,
        }))
    }

    /// `tests/fixtures/registry-1.json` is the registry, rendered. When they differ,
    /// the generated file is written under the system's temporary folder and named.
    #[test]
    fn the_registry_fixture_is_generated_from_the_code() {
        const FIXTURE: &str = include_str!("../tests/fixtures/registry-1.json");
        let mut rendered = serde_json::to_string_pretty(&registry_fixture()).unwrap();
        rendered.push('\n');
        if rendered != FIXTURE {
            let dir = std::env::temp_dir().join("vapor-events-fixtures");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("registry-1.json");
            std::fs::write(&path, &rendered).unwrap();
            panic!(
                "tests/fixtures/registry-1.json differs from the registry; the generated file is at {} (copy it over the fixture if the change is meant)",
                path.display()
            );
        }
        let parsed: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        assert_eq!(parsed, registry_fixture());
        let names: Vec<&str> = parsed["families"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["types"].as_array().unwrap())
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for name in &names {
            assert!(lookup(name).is_some(), "{name}");
        }
        let registered: usize = FAMILIES.iter().map(|f| f.types.len()).sum();
        assert_eq!(names.len(), registered);
    }

    #[test]
    fn an_open_family_takes_any_well_formed_name_under_its_prefix() {
        assert_eq!(class_of("user.deploy-done"), Some(Class::Fact));
        assert_eq!(class_of("user.build.finished"), Some(Class::Fact));
        assert_eq!(class_of("session.ended"), Some(Class::Fact));
        for refused in [
            "user.",
            "user",
            "user.Deploy",
            "user..x",
            "user.a b",
            "sesion.ended",
        ] {
            assert_eq!(class_of(refused), None, "{refused}");
        }
    }
}
