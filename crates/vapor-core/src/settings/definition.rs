// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The global definition: its document seeded from today's files, its canonical bytes,
//! the patch between two versions, and what placement and the model route read from its
//! resolved settings.
//!
//! Everything here is pure. The caller reads the files, stores the bytes, and hashes
//! them.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{Layer, Layers, Resolved, SeedNote, TodayConfig, from_today, resolve};
use crate::RoutingConfig;
use crate::mission_routing::MissionRoutingPreferences;

/// The format word every definition document starts with.
pub const DEFINITION_FORMAT: &str = "definition/1";

/// The largest canonical definition, in bytes.
pub const MAX_DEFINITION_BYTES: usize = 64 * 1024;

/// The largest patch stored beside a version, in bytes.
pub const MAX_DIFF_BYTES: usize = 32 * 1024;

/// The largest integer magnitude a definition may hold: 2^53.
const MAX_INTEGER: u64 = 1 << 53;

/// What the global definition seeded from today's files says about itself.
const SEEDED_ABOUT: &str =
    "This host's settings, seeded from routing.toml, mission-routing.json, and approvals.json.";

/// The keys placement reads, by JSON pointer.
pub const PLACEMENT_KEYS: [&str; 4] = [
    "/placement/buckets",
    "/placement/default_provider",
    "/placement/max_panes_per_window",
    "/placement/rules",
];

/// The key the model route reads for a work class's family order.
pub const CLASS_ORDERS_KEY: &str = "/route/class_orders";

/// The canonical bytes of a definition: RFC 8785, for documents whose numbers are all
/// integers within 2^53. Object keys are sorted by their UTF-16 code units, and nothing
/// is written between tokens. The error names the JSON pointer of the first number that
/// is not such an integer.
pub fn canonical_bytes(value: &Value) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    write_canonical(value, "", &mut out)?;
    Ok(out)
}

fn write_canonical(value: &Value, at: &str, out: &mut Vec<u8>) -> Result<(), String> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => {
            out.extend_from_slice(value.to_string().as_bytes());
        }
        Value::Number(n) => {
            let fits = match (n.as_i64(), n.as_u64()) {
                (Some(i), _) => i.unsigned_abs() <= MAX_INTEGER,
                (None, Some(u)) => u <= MAX_INTEGER,
                _ => false,
            };
            if !fits {
                return Err(format!(
                    "{}: {n} is not an integer within 2^53",
                    pointer_or_root(at)
                ));
            }
            out.extend_from_slice(n.to_string().as_bytes());
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(item, &format!("{at}/{i}"), out)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                out.extend_from_slice(Value::String(k.clone()).to_string().as_bytes());
                out.push(b':');
                write_canonical(&map[k], &format!("{at}/{}", escape(k)), out)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn pointer_or_root(at: &str) -> &str {
    if at.is_empty() { "/" } else { at }
}

fn escape(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

/// The RFC 6902 patch that turns `before` into `after`: objects are compared key by key,
/// and any other value that differs is replaced whole.
#[must_use]
pub fn json_patch(before: &Value, after: &Value) -> Value {
    let mut ops = Vec::new();
    diff_into(before, after, "", &mut ops);
    Value::Array(ops)
}

fn diff_into(before: &Value, after: &Value, at: &str, ops: &mut Vec<Value>) {
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            for (k, old) in b {
                let p = format!("{at}/{}", escape(k));
                match a.get(k) {
                    None => ops.push(json!({"op": "remove", "path": p})),
                    Some(new) => diff_into(old, new, &p, ops),
                }
            }
            for (k, new) in a {
                if !b.contains_key(k) {
                    let p = format!("{at}/{}", escape(k));
                    ops.push(json!({"op": "add", "path": p, "value": new}));
                }
            }
        }
        (b, a) if b != a => ops.push(json!({"op": "replace", "path": at, "value": a})),
        _ => {}
    }
}

/// The global definition seeded from today's files.
#[derive(Debug, Clone, PartialEq)]
pub struct SeededGlobal {
    /// The whole definition document.
    pub document: Value,
    /// Its canonical bytes, which are what is stored and hashed.
    pub bytes: Vec<u8>,
    /// What the seeding changed on the way, for the seeding summary.
    pub notes: Vec<SeedNote>,
}

/// Why today's files cannot be seeded, naming the file and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeedRefusal {
    /// `routing`, `mission_routing`, `approvals`, or `definition` for the document as a
    /// whole.
    pub source: String,
    pub field: String,
    pub message: String,
}

impl std::fmt::Display for SeedRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.source, self.field, self.message)
    }
}

/// Seeds the global definition from today's files. Every value the files hold must come
/// back unchanged from the definition's resolved settings, as placement and the model
/// route read them: a value that does not is refused, by file and key, and nothing is
/// seeded. The project sections and hook points take their defaults, since none of the
/// three files sets them.
pub fn seed_global(today: &TodayConfig<'_>) -> Result<SeededGlobal, SeedRefusal> {
    let refuse = |source: &str, field: &str, message: String| SeedRefusal {
        source: source.into(),
        field: field.into(),
        message,
    };
    let seeded = from_today(today);
    let resolved = resolve(&Layers {
        global: Some(&seeded.settings),
        ..Layers::default()
    });
    if let Some(problem) = resolved.problems.first() {
        let source = match problem.path.split('/').nth(1) {
            Some("placement") => "routing",
            Some("route") => "mission_routing",
            Some("approvals") => "approvals",
            _ => "definition",
        };
        return Err(refuse(source, &problem.path, format!("{:?}", problem.kind)));
    }

    let want = today.routing.cloned().unwrap_or_default();
    let got = placement(&resolved).map_err(|e| refuse("routing", "placement", e))?;
    let fields = [
        (
            "max_panes_per_window",
            want.max_panes_per_window != got.max_panes_per_window,
        ),
        (
            "default_provider",
            want.default_provider != got.default_provider,
        ),
        ("buckets", want.buckets != got.buckets),
    ];
    if let Some((field, _)) = fields.iter().find(|(_, differs)| *differs) {
        return Err(refuse(
            "routing",
            field,
            "the value has no setting that carries it unchanged".into(),
        ));
    }
    if want.rules.len() != got.rules.len() {
        return Err(refuse(
            "routing",
            "rules",
            "the rules have no setting that carries them unchanged".into(),
        ));
    }
    if let Some(i) = (0..want.rules.len()).find(|i| want.rules[*i] != got.rules[*i]) {
        return Err(refuse(
            "routing",
            &format!("rules[{i}]"),
            "the rule has no setting that carries it unchanged".into(),
        ));
    }

    let want = today.mission_routing.cloned().unwrap_or_default();
    let got = class_orders(&resolved).map_err(|e| refuse("mission_routing", "orders", e))?;
    for (field, differs) in [
        ("taste", want.taste != got.taste),
        ("complex", want.complex != got.complex),
        ("routine", want.routine != got.routine),
        ("version", want.version != got.version),
    ] {
        if differs {
            return Err(refuse(
                "mission_routing",
                field,
                "the value has no setting that carries it unchanged".into(),
            ));
        }
    }

    let document = global_document(seeded.settings);
    let bytes = canonical_bytes(&document).map_err(|e| refuse("definition", "number", e))?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(refuse(
            "definition",
            "size",
            format!(
                "{} bytes is over the {MAX_DEFINITION_BYTES}-byte limit",
                bytes.len()
            ),
        ));
    }
    Ok(SeededGlobal {
        document,
        bytes,
        notes: seeded.notes,
    })
}

/// A global definition document holding `settings`.
#[must_use]
pub fn global_document(settings: Value) -> Value {
    let mut doc = Map::new();
    doc.insert("vapor".into(), json!(DEFINITION_FORMAT));
    doc.insert("vocabulary".into(), json!(1));
    doc.insert("about".into(), json!(SEEDED_ABOUT));
    doc.insert("evolve".into(), json!("ask"));
    doc.insert("settings".into(), settings);
    Value::Object(doc)
}

/// The placement configuration the resolved settings give, in today's form. A key no
/// layer set is unset, as it is when today's file leaves it out.
pub fn placement(resolved: &Resolved) -> Result<RoutingConfig, String> {
    // Read back through today's JSON reader, so the definition is held to the same
    // checks as `routing.json`.
    let mut file = Map::new();
    for (name, only_if_set) in [
        ("max_panes_per_window", true),
        ("default_provider", true),
        ("buckets", false),
        ("rules", false),
    ] {
        let pointer = format!("/placement/{name}");
        let set = resolved
            .nearest(&pointer)
            .is_some_and(|l| l != Layer::Default);
        if let Some(v) = resolved.value(&pointer).filter(|_| set || !only_if_set) {
            file.insert(name.into(), v.clone());
        }
    }
    RoutingConfig::parse_json(&Value::Object(file).to_string())
}

/// The family order of each work class the resolved settings give, in today's form.
pub fn class_orders(resolved: &Resolved) -> Result<MissionRoutingPreferences, String> {
    let Some(Value::Object(orders)) = resolved.value(CLASS_ORDERS_KEY) else {
        return Err("no class orders".into());
    };
    // Read back through today's reader of the preferences file.
    let mut file = orders.clone();
    file.insert("version".into(), json!(1));
    MissionRoutingPreferences::parse(Value::Object(file).to_string().as_bytes())
}

/// The scope that supplied each named key: the nearest layer that set any of it.
#[must_use]
pub fn set_by_keys(resolved: &Resolved, pointers: &[&str]) -> BTreeMap<String, Layer> {
    let mut set_by = BTreeMap::new();
    for p in pointers {
        set_by.insert(
            (*p).to_owned(),
            resolved.nearest(p).unwrap_or(Layer::Default),
        );
    }
    set_by
}

/// Settings of the built-in ephemeral definition: one session at a time, no
/// manager, and no fuel budget.
#[must_use]
// spec[impl mission.ephemeral.no-fuel-stop+2]
// spec[impl mission.ephemeral.no-manager]
// spec[impl manager.mission.every+4]
pub fn built_in_ephemeral_settings() -> Value {
    json!({
        "limits": {"max_parallel": 1},
        "manager": {"mode": "none"},
    })
}

/// The global definition's settings, resolved alone: the chain placement and the model
/// route read while the project sections are empty and no mission scope applies.
#[must_use]
pub fn resolve_global(document: &Value) -> Resolved {
    resolve(&Layers {
        global: document.get("settings"),
        ..Layers::default()
    })
}
