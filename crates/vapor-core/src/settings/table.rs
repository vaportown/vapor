// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The one table of setting keys: each key's value shape, default, allowed scopes,
//! whether it bears spend, how it merges across layers, and which way is wider.
//!
//! Documentation and a describe listing can be generated from [`KEYS`]; nothing else in
//! this crate holds a second copy of a key's facts.

use serde_json::{Value, json};

use super::Scope;
use crate::mission_routing::MissionRoutingPreferences;

/// The shape a setting's value must have. `null` fits no shape.
#[derive(Debug, Clone, Copy)]
pub enum Shape {
    Bool,
    /// An integer within `min..=max`. Fractional settings are stored in hundredths.
    Int {
        min: i64,
        max: i64,
    },
    Str,
    /// One of the listed words.
    Word(&'static [&'static str]),
    List(&'static Shape),
    /// An object with named fields. `open` admits fields the table does not name;
    /// `nonempty` requires at least one field.
    Record {
        fields: &'static [Field],
        open: bool,
        nonempty: bool,
    },
    /// An object whose keys are names chosen by the writer, each value of one shape.
    Map(&'static Shape),
    /// Checked by a function that says why a value is refused, with a description.
    Checked(fn(&Value) -> Result<(), String>, &'static str),
}

/// A named field of a [`Shape::Record`].
#[derive(Debug, Clone, Copy)]
pub struct Field {
    pub name: &'static str,
    pub shape: Shape,
    pub required: bool,
}

const fn field(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: false,
    }
}

const fn required(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        shape,
        required: true,
    }
}

const fn record(fields: &'static [Field]) -> Shape {
    Shape::Record {
        fields,
        open: false,
        nonempty: false,
    }
}

/// How the values of several layers combine for one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merge {
    /// The nearest layer that sets the key gives the whole value.
    Replace,
    /// Objects merge key by key at every depth, the nearest layer winning per key;
    /// arrays and scalars inside replace whole.
    ByKey,
    /// Every layer's list applies together, farthest first.
    Collect,
}

/// Which direction of change is a widening, for spend-bearing keys.
#[derive(Debug, Clone, Copy)]
pub enum Wider {
    /// Not spend-bearing: no change is a widening.
    Never,
    /// Every change is a widening, clearing included.
    AnyChange,
    /// Every change is a widening except a change to this word.
    AnyChangeExceptTo(&'static str),
    /// Every change is a widening except a change back to the key's default.
    AnyChangeExceptToDefault,
    /// A larger integer is wider.
    Higher,
    /// A smaller integer is wider.
    Lower,
    /// Words ordered from narrowest to widest; a later word is wider.
    Order(&'static [&'static str]),
    /// `false` to `true` is wider.
    FalseToTrue,
    /// A list gaining an item it did not hold is wider.
    AddsItem,
    /// An ordered list: any change but removing items while the rest keep their order
    /// is wider, so a reordering is wider.
    Subsequence,
    /// A larger integer is wider, and unset is the widest of all: raising or clearing
    /// is wider.
    HigherOrUnset,
    /// The named fields are compared, each by its own rule; other fields never widen.
    Fields(&'static [(&'static str, Wider)]),
    /// A map gaining an entry is wider, and every entry is compared by one rule.
    Entries(&'static Wider),
    /// Fuel budget rows: a higher `limit_fuel`, a removed budget, or `on_cross` from
    /// `stop` to `debt` is wider.
    FuelBudgets,
}

/// The scopes a key may be set at. The session scope covers three layers: the child
/// template, the start arguments, and the session's own row.
pub type Scopes = &'static [Scope];

/// One setting key.
#[derive(Debug, Clone, Copy)]
pub struct Key {
    /// The dotted name, as people write it.
    pub name: &'static str,
    /// The path of object keys in a settings document. A hook point is one segment
    /// although its name holds dots.
    pub path: &'static [&'static str],
    pub about: &'static str,
    pub shape: Shape,
    /// The value of the `default` layer; `None` leaves the key unset.
    pub default: Option<fn() -> Value>,
    pub scopes: Scopes,
    /// At session scope only the person may write this key. The resolver does not know
    /// who wrote a value; the writer's check reads this.
    pub session_person_only: bool,
    pub spend_bearing: bool,
    pub merge: Merge,
    pub wider: Wider,
}

/// Vapor's effort scale, narrowest first.
pub const EFFORTS: &[&str] = &[
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "persistent",
    "max",
];
/// Ultra mode sizes, narrowest first.
pub const SIZES: &[&str] = &["small", "medium", "large"];
/// Model families today's routing knows.
pub const FAMILIES: &[&str] = &[
    "fable", "opus", "astra", "carbon", "sol", "neon", "sonnet", "terra", "hydrogen",
];

const EFFORT: Shape = Shape::Word(EFFORTS);
const SECS: Shape = Shape::Int {
    min: 0,
    max: 1 << 53,
};
/// A grade from 0 to 10, in hundredths.
const GRADE: Shape = Shape::Int { min: 0, max: 1000 };
/// A fraction from 0 to 1, in hundredths.
const PCT: Shape = Shape::Int { min: 0, max: 100 };
const POSITIVE: Shape = Shape::Int {
    min: 1,
    max: 1 << 53,
};
const UP_TO_64: Shape = Shape::Int { min: 1, max: 64 };
const STRINGS: Shape = Shape::List(&Shape::Str);

const ALL: Scopes = &[
    Scope::Global,
    Scope::Project,
    Scope::Mission,
    Scope::Session,
];
const GPM: Scopes = &[Scope::Global, Scope::Project, Scope::Mission];
const GP: Scopes = &[Scope::Global, Scope::Project];
const GM: Scopes = &[Scope::Global, Scope::Mission];
const PM: Scopes = &[Scope::Project, Scope::Mission];
const G: Scopes = &[Scope::Global];
const M: Scopes = &[Scope::Mission];

const MODEL_SET: Shape = record(&[
    field("families", STRINGS),
    field("order", Shape::Word(&["strict", "balanced"])),
]);

const PROVIDERS: &[&str] = &["claude", "codex", "antigravity"];

const JUDGE: Shape = record(&[
    required("provider", Shape::Word(PROVIDERS)),
    required("model", Shape::Str),
]);

const FUEL_BUDGET: Shape = Shape::Record {
    fields: &[
        required("id", Shape::Str),
        required("kind", Shape::Str),
        required("limit_fuel", SECS),
        required("on_cross", Shape::Word(&["stop", "debt"])),
    ],
    open: false,
    nonempty: true,
};

fn placement_rules(value: &Value) -> Result<(), String> {
    crate::RoutingConfig::parse_json(&json!({ "rules": value }).to_string()).map(|_| ())
}

fn placement_buckets(value: &Value) -> Result<(), String> {
    crate::RoutingConfig::parse_json(&json!({ "buckets": value }).to_string()).map(|_| ())
}

fn class_orders(value: &Value) -> Result<(), String> {
    let Some(orders) = value.as_object() else {
        return Err("expected an object".into());
    };
    // The classes left out keep their defaults; today's reader checks the rest.
    let mut prefs = json!(MissionRoutingPreferences::default());
    for (class, list) in orders {
        if !matches!(class.as_str(), "taste" | "complex" | "routine") {
            return Err(format!("unknown work class {class:?}"));
        }
        prefs[class] = list.clone();
    }
    MissionRoutingPreferences::parse(prefs.to_string().as_bytes()).map(|_| ())
}

fn project_reference(value: &Value) -> Result<(), String> {
    match value.as_str() {
        Some(s) if s.len() > "project/".len() && s.starts_with("project/") => Ok(()),
        _ => Err("expected a reference project/<id>".into()),
    }
}

fn absolute_path(value: &Value) -> Result<(), String> {
    match value.as_str() {
        Some(s) if s.starts_with('/') => Ok(()),
        _ => Err("expected an absolute path".into()),
    }
}

/// The class orders of today's mission routing file when nobody customised it.
#[must_use]
pub fn default_class_orders() -> Value {
    let prefs = MissionRoutingPreferences::default();
    json!({"taste": prefs.taste, "complex": prefs.complex, "routine": prefs.routine})
}

/// A hook point's key: global, project, or mission; `builtin` by default; any change
/// but to `builtin` is wider.
const fn hook(name: &'static str, path: &'static [&'static str], about: &'static str) -> Key {
    Key {
        name,
        path,
        about,
        shape: Shape::Str,
        default: Some(|| json!("builtin")),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChangeExceptTo("builtin"),
    }
}

/// A kernel limit at global, project, and mission scope; spend-bearing.
const fn limit(
    name: &'static str,
    path: &'static [&'static str],
    about: &'static str,
    shape: Shape,
    default: fn() -> Value,
    wider: Wider,
) -> Key {
    Key {
        name,
        path,
        about,
        shape,
        default: Some(default),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider,
    }
}

/// Every setting key, in the order a listing shows them.
pub const KEYS: &[Key] = &[
    Key {
        name: "route.pin",
        path: &["route", "pin"],
        about: "Use this harness, this model, or both, and skip grading. Replaced whole by a nearer scope.",
        shape: Shape::Record {
            fields: &[field("harness", Shape::Str), field("model", Shape::Str)],
            open: false,
            nonempty: true,
        },
        default: None,
        scopes: ALL,
        session_person_only: true,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChange,
    },
    Key {
        name: "route.effort",
        path: &["route", "effort"],
        about: "A fixed effort instead of the graded one.",
        shape: EFFORT,
        default: None,
        scopes: ALL,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Order(EFFORTS),
    },
    Key {
        name: "route.effort_levels",
        path: &["route", "effort_levels"],
        about: "The graded effort: light below a complexity grade (in hundredths), the default, hard, and the ceiling.",
        shape: record(&[
            field("light_below", GRADE),
            field("light", EFFORT),
            field("default", EFFORT),
            field("hard", EFFORT),
            field("ceiling", EFFORT),
        ]),
        default: Some(
            || json!({"light_below": 300, "light": "medium", "default": "high", "hard": "xhigh", "ceiling": "xhigh"}),
        ),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Fields(&[
            ("light_below", Wider::Lower),
            ("light", Wider::Order(EFFORTS)),
            ("default", Wider::Order(EFFORTS)),
            ("hard", Wider::Order(EFFORTS)),
            ("ceiling", Wider::Order(EFFORTS)),
        ]),
    },
    Key {
        name: "route.sets",
        path: &["route", "sets"],
        about: "Named model sets: their families and whether order is strict or balanced.",
        shape: Shape::Map(&MODEL_SET),
        default: Some(|| {
            json!({
                "tasteful": {"families": ["fable", "opus"], "order": "strict"},
                "best": {"families": ["fable", "astra", "carbon"], "order": "balanced"},
                "mid": {"families": ["sol", "opus", "neon"], "order": "balanced"}
            })
        }),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Entries(&Wider::Fields(&[
            ("families", Wider::Subsequence),
            ("order", Wider::AnyChange),
        ])),
    },
    Key {
        name: "route.thresholds",
        path: &["route", "thresholds"],
        about: "Grades (in hundredths) at or above which taste, hard engineering, and parallel work apply.",
        shape: record(&[
            field("taste", GRADE),
            field("complexity", GRADE),
            field("parallel", GRADE),
        ]),
        default: Some(|| json!({"taste": 600, "complexity": 700, "parallel": 700})),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Fields(&[
            ("taste", Wider::Lower),
            ("complexity", Wider::Lower),
            ("parallel", Wider::Lower),
        ]),
    },
    Key {
        name: "route.ultra",
        path: &["route", "ultra"],
        about: "Ultra mode: whether it turns on by itself, its sets, sizes, caps, and headroom (in hundredths).",
        shape: record(&[
            field("auto", Shape::Bool),
            field("lead", Shape::Str),
            field("lanes", Shape::Str),
            field("auto_max_size", Shape::Word(SIZES)),
            field(
                "caps",
                record(&[
                    field("small", POSITIVE),
                    field("medium", POSITIVE),
                    field("large", POSITIVE),
                ]),
            ),
            field("per_login", POSITIVE),
            field(
                "headroom",
                record(&[
                    field("primary_used_below", PCT),
                    field("weekly_used_below", PCT),
                ]),
            ),
        ]),
        default: Some(|| {
            json!({"auto": true, "lead": "mid", "lanes": "mid", "auto_max_size": "medium",
                   "caps": {"small": 4, "medium": 8, "large": 16}, "per_login": 1,
                   "headroom": {"primary_used_below": 50, "weekly_used_below": 80}})
        }),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Fields(&[
            ("auto", Wider::FalseToTrue),
            ("lead", Wider::AnyChangeExceptTo("mid")),
            ("lanes", Wider::AnyChangeExceptTo("mid")),
            ("auto_max_size", Wider::Order(SIZES)),
            (
                "caps",
                Wider::Fields(&[
                    ("small", Wider::Higher),
                    ("medium", Wider::Higher),
                    ("large", Wider::Higher),
                ]),
            ),
            ("per_login", Wider::Higher),
            (
                "headroom",
                Wider::Fields(&[
                    ("primary_used_below", Wider::Higher),
                    ("weekly_used_below", Wider::Higher),
                ]),
            ),
        ]),
    },
    Key {
        name: "route.limits",
        path: &["route", "limits"],
        about: "Fixed routing limits: crossing providers, stepping down, billing beyond the plan, and ultra mode at a limit.",
        shape: record(&[
            field("cross_provider", Shape::Bool),
            field("step_down", Shape::Bool),
            field("extra_billing", Shape::Word(&["never", "person"])),
            field("ultra_without", Shape::Word(&["continue", "stop"])),
        ]),
        default: Some(
            || json!({"cross_provider": true, "step_down": true, "extra_billing": "never", "ultra_without": "continue"}),
        ),
        scopes: G,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::AnyChange,
    },
    Key {
        name: "route.grader",
        path: &["route", "grader"],
        about: "Which graders run, in what order, their deadline, and the low-confidence bar (in hundredths).",
        shape: record(&[
            field(
                "order",
                Shape::List(&Shape::Word(&["local", "harness", "keywords"])),
            ),
            field("escalate", Shape::Bool),
            field("deadline_secs", SECS),
            field("low_confidence_below", PCT),
        ]),
        default: Some(|| {
            json!({"order": ["local", "harness", "keywords"], "escalate": true, "deadline_secs": 8,
                   "low_confidence_below": 50})
        }),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::ByKey,
        wider: Wider::Never,
    },
    Key {
        name: "route.switch",
        path: &["route", "switch"],
        about: "How long a manual switch request stands.",
        shape: record(&[field("expire_secs", SECS)]),
        default: Some(|| json!({"expire_secs": 600})),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::ByKey,
        wider: Wider::Never,
    },
    Key {
        name: "route.explore",
        path: &["route", "explore"],
        about: "How often (in hundredths) the router picks at random near a threshold.",
        shape: record(&[field("rate", PCT)]),
        default: Some(|| json!({"rate": 0})),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::ByKey,
        wider: Wider::Never,
    },
    Key {
        name: "route.manager",
        path: &["route", "manager"],
        about: "The model set and effort of a mission's manager. Every family of the set must be in the resolved mid set.",
        shape: record(&[field("set", Shape::Str), field("effort", EFFORT)]),
        default: Some(|| json!({"set": "mid", "effort": "medium"})),
        scopes: GM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Fields(&[("set", Wider::AnyChange), ("effort", Wider::Order(EFFORTS))]),
    },
    Key {
        name: "route.project",
        path: &["route", "project"],
        about: "The project a prompt runs in, as project/<id>. Any change is wider: it selects placement rules that can set a provider.",
        shape: Shape::Checked(project_reference, "a reference project/<id>"),
        default: None,
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChange,
    },
    Key {
        name: "route.cwd",
        path: &["route", "cwd"],
        about: "The folder a prompt runs in, as an absolute path. Any change is wider: it selects placement rules that can set a provider.",
        shape: Shape::Checked(absolute_path, "an absolute path"),
        default: None,
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChange,
    },
    Key {
        name: "route.work_class",
        path: &["route", "work_class"],
        about: "The kind of work a mission does.",
        shape: Shape::Word(&["routine", "complex", "taste"]),
        default: None,
        scopes: M,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChangeExceptTo("routine"),
    },
    Key {
        name: "route.class_orders",
        path: &["route", "class_orders"],
        about: "Model family order per work class, carried from today's mission routing preferences for today's router.",
        shape: Shape::Checked(class_orders, "taste, complex, and routine family lists"),
        default: Some(default_class_orders),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::Fields(&[
            ("taste", Wider::Subsequence),
            ("complex", Wider::Subsequence),
            ("routine", Wider::Subsequence),
        ]),
    },
    Key {
        name: "spare_capacity",
        path: &["spare_capacity"],
        about: "Run this mission's work on capacity nothing else is using.",
        shape: Shape::Bool,
        default: Some(|| json!(false)),
        scopes: M,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::FalseToTrue,
    },
    Key {
        name: "placement.buckets",
        path: &["placement", "buckets"],
        about: "Window buckets and the words that choose them.",
        shape: Shape::Checked(placement_buckets, "a map from bucket name to words"),
        default: Some(|| json!({})),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::ByKey,
        wider: Wider::Never,
    },
    Key {
        name: "placement.max_panes_per_window",
        path: &["placement", "max_panes_per_window"],
        about: "Panes a window holds before the next window opens.",
        shape: POSITIVE,
        default: Some(|| json!(crate::DEFAULT_MAX_PANES_PER_WINDOW)),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::Replace,
        wider: Wider::Never,
    },
    Key {
        name: "placement.default_provider",
        path: &["placement", "default_provider"],
        about: "The provider placement uses when no rule names one. Not a pin.",
        shape: Shape::Word(PROVIDERS),
        default: None,
        scopes: GP,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AnyChange,
    },
    Key {
        name: "placement.rules",
        path: &["placement", "rules"],
        about: "Placement rules, the first match applying.",
        shape: Shape::Checked(placement_rules, "a list of placement rules"),
        default: Some(|| json!([])),
        scopes: GP,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::Replace,
        wider: Wider::Never,
    },
    Key {
        name: "placement.bucket",
        path: &["placement", "bucket"],
        about: "The bucket a mission's sessions open in.",
        shape: Shape::Str,
        default: None,
        scopes: M,
        session_person_only: false,
        spend_bearing: false,
        merge: Merge::Replace,
        wider: Wider::Never,
    },
    hook(
        "hooks.session.route",
        &["hooks", "session.route"],
        "The provider that may advise on a session's route.",
    ),
    hook(
        "hooks.harness.select",
        &["hooks", "harness.select"],
        "The provider that may advise on which harness a session uses.",
    ),
    hook(
        "hooks.session.name",
        &["hooks", "session.name"],
        "The provider that names sessions.",
    ),
    hook(
        "hooks.harness.claim_reset.claude",
        &["hooks", "harness.claim_reset.claude"],
        "The provider that claims Claude Code usage resets.",
    ),
    hook(
        "hooks.harness.claim_reset.codex",
        &["hooks", "harness.claim_reset.codex"],
        "The provider that claims Codex usage resets.",
    ),
    hook(
        "hooks.harness.claim_reset.antigravity",
        &["hooks", "harness.claim_reset.antigravity"],
        "The provider that claims Antigravity usage resets.",
    ),
    hook(
        "hooks.trigger.fire",
        &["hooks", "trigger.fire"],
        "The provider that may advise before a rule fires.",
    ),
    hook(
        "hooks.notification.deliver",
        &["hooks", "notification.deliver"],
        "The provider that may advise before a notification is delivered.",
    ),
    hook(
        "hooks.mission.run.authorize",
        &["hooks", "mission.run.authorize"],
        "The provider that authorizes a mission's run.",
    ),
    Key {
        name: "approvals.mode",
        path: &["approvals", "mode"],
        about: "How requests for permission are handled: off, review, or auto.",
        shape: Shape::Word(&["off", "review", "auto"]),
        default: Some(|| json!("auto")),
        scopes: ALL,
        session_person_only: true,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Order(&["off", "review", "auto"]),
    },
    Key {
        name: "approvals.judge",
        path: &["approvals", "judge"],
        about: "The judges in order, each a provider and a model, and the judge's deadline; empty keeps the built-in choice.",
        shape: record(&[
            field("judges", Shape::List(&JUDGE)),
            field("timeout_secs", Shape::Int { min: 5, max: 600 }),
        ]),
        default: Some(|| json!({})),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::ByKey,
        wider: Wider::AnyChangeExceptToDefault,
    },
    // spec[impl manager.mission.every+4]
    Key {
        name: "manager.mode",
        path: &["manager", "mode"],
        about: "Whether a manager model answers what rules and the program leave open.",
        shape: Shape::Word(&["none", "judge"]),
        default: Some(|| json!("none")),
        scopes: PM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Order(&["none", "judge"]),
    },
    Key {
        name: "manager.wakes",
        path: &["manager", "wakes"],
        about: "The entry kinds the manager is asked about.",
        shape: STRINGS,
        default: Some(|| {
            json!([
                "mission.started",
                "child.exited",
                "child.stalled",
                "child.deadline",
                "timer.fired",
                "decision.answered",
                "mailbox.overflow"
            ])
        }),
        scopes: PM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::AddsItem,
    },
    limit(
        "limits.max_parallel",
        &["limits", "max_parallel"],
        "Sessions of one mission running at once.",
        UP_TO_64,
        || json!(4),
        Wider::Higher,
    ),
    Key {
        name: "files.max_file_bytes",
        path: &["files", "max_file_bytes"],
        about: "Maximum size in bytes of one file admitted on this device.",
        shape: Shape::Int {
            min: 1,
            max: 1 << 30,
        },
        default: Some(|| json!(1i64 << 30)),
        scopes: G,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Higher,
    },
    Key {
        name: "limits.unattended",
        path: &["limits", "unattended"],
        about: "Sessions started by an effect, not a person, running at once on a host.",
        shape: UP_TO_64,
        default: Some(|| json!(8)),
        scopes: G,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Higher,
    },
    limit(
        "limits.starts_per_hour",
        &["limits", "starts_per_hour"],
        "Session starts per hour, at most 60.",
        Shape::Int { min: 1, max: 60 },
        || json!(12),
        Wider::Higher,
    ),
    limit(
        "limits.max_restarts",
        &["limits", "max_restarts"],
        "Restarts of one child within the restart window, at most 10.",
        Shape::Int { min: 0, max: 10 },
        || json!(3),
        Wider::Higher,
    ),
    limit(
        "limits.restart_window_secs",
        &["limits", "restart_window_secs"],
        "The window restarts are counted in.",
        SECS,
        || json!(3600),
        Wider::Lower,
    ),
    limit(
        "limits.steps_per_minute",
        &["limits", "steps_per_minute"],
        "Steps of one mission per minute, at most 120.",
        Shape::Int { min: 1, max: 120 },
        || json!(120),
        Wider::Higher,
    ),
    Key {
        name: "limits.stall_secs",
        path: &["limits", "stall_secs"],
        about: "Seconds without progress before a child counts as stalled. Lower is wider: more stalls, more restarts and manager turns.",
        shape: SECS,
        default: Some(|| json!(1800)),
        scopes: ALL,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::Lower,
    },
    Key {
        name: "limits.deadline_secs",
        path: &["limits", "deadline_secs"],
        about: "Seconds a child may run in all. Raising or clearing it is wider.",
        shape: SECS,
        default: None,
        scopes: ALL,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Replace,
        wider: Wider::HigherOrUnset,
    },
    Key {
        name: "fuel.budgets",
        path: &["fuel", "budgets"],
        about: "Fuel budget rows. Every scope's budgets apply together, each charged separately.",
        shape: Shape::List(&FUEL_BUDGET),
        default: Some(|| json!([])),
        scopes: GPM,
        session_person_only: false,
        spend_bearing: true,
        merge: Merge::Collect,
        wider: Wider::FuelBudgets,
    },
];

/// The key with this dotted name.
#[must_use]
pub fn key(name: &str) -> Option<&'static Key> {
    KEYS.iter().find(|k| k.name == name)
}
