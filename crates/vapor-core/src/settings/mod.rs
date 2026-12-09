//! Scoped settings: which value applies to a session, and which scope set it.
//!
//! A setting may be written at four scopes: global, project, mission, and session. The
//! resolver reads seven layers, farthest first: the table's defaults, the global
//! settings, the project's section of them, the mission's pinned definition, that
//! definition's child template, the start arguments, and the session's own row. The last
//! three are the session scope. The nearest layer that sets a key wins; objects merge key
//! by key, so a mission can change one field of a table and keep the rest.
//!
//! Everything here is pure: callers pass the layers' settings documents as values, and
//! [`resolve`] returns the merged settings, the layer that supplied each leaf, and every
//! problem it found, as data. [`wider`] and [`is_wider`] say whether a change widens what
//! a mission may spend; the self-change check that acts on that is elsewhere.
//!
//! Nothing calls this module yet. The router, placement, a store, and commands read it
//! in later changes.

mod table;
mod today;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use table::{
    EFFORTS, FAMILIES, Field, KEYS, Key, Merge, SIZES, Scopes, Shape, Wider, default_class_orders,
    key,
};
pub use today::{
    SeedNote, Seeded, TodayApprovals, TodayConfig, TodayJudge, from_today, to_hundredths,
};

/// Where a setting may be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Global,
    Project,
    Mission,
    Session,
}

/// One layer of the chain, farthest first. Ordering follows nearness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The table's defaults.
    Default,
    /// The global definition's settings.
    Global,
    /// The project's section of the global definition.
    Project,
    /// The mission's pinned definition.
    Mission,
    /// The mission definition's template for this child.
    Child,
    /// The settings in the start arguments.
    Start,
    /// The session's own row.
    Session,
}

impl Layer {
    /// The layers a caller can supply, farthest first.
    pub const SUPPLIED: [Layer; 6] = [
        Layer::Global,
        Layer::Project,
        Layer::Mission,
        Layer::Child,
        Layer::Start,
        Layer::Session,
    ];

    /// The scope a layer belongs to; `None` for the defaults.
    #[must_use]
    pub const fn scope(self) -> Option<Scope> {
        match self {
            Layer::Default => None,
            Layer::Global => Some(Scope::Global),
            Layer::Project => Some(Scope::Project),
            Layer::Mission => Some(Scope::Mission),
            Layer::Child | Layer::Start | Layer::Session => Some(Scope::Session),
        }
    }

    /// Whether the layer is part of a mission's own definition, which a self-change
    /// edits.
    #[must_use]
    pub const fn is_definition(self) -> bool {
        matches!(self, Layer::Mission | Layer::Child)
    }
}

/// The settings documents of each layer. Absent layers are skipped. The project
/// document is the one already selected by the session's project.
#[derive(Debug, Clone, Copy, Default)]
pub struct Layers<'a> {
    pub global: Option<&'a Value>,
    pub project: Option<&'a Value>,
    pub mission: Option<&'a Value>,
    pub child: Option<&'a Value>,
    pub start: Option<&'a Value>,
    pub session: Option<&'a Value>,
}

impl<'a> Layers<'a> {
    /// The document of one supplied layer.
    #[must_use]
    pub fn get(&self, layer: Layer) -> Option<&'a Value> {
        match layer {
            Layer::Default => None,
            Layer::Global => self.global,
            Layer::Project => self.project,
            Layer::Mission => self.mission,
            Layer::Child => self.child,
            Layer::Start => self.start,
            Layer::Session => self.session,
        }
    }

    /// Sets one supplied layer's document.
    pub fn set(&mut self, layer: Layer, doc: Option<&'a Value>) {
        match layer {
            Layer::Default => {}
            Layer::Global => self.global = doc,
            Layer::Project => self.project = doc,
            Layer::Mission => self.mission = doc,
            Layer::Child => self.child = doc,
            Layer::Start => self.start = doc,
            Layer::Session => self.session = doc,
        }
    }
}

/// What is wrong with part of a layer's document.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ProblemKind {
    /// No setting has this path.
    UnknownKey,
    /// The value does not have the key's shape; the layer's value is ignored.
    WrongType { expected: String },
    /// The key may not be set at this layer's scope; the layer's value is ignored.
    NotAllowedAtScope { allowed: Vec<Scope> },
    /// The resolved manager set holds a family outside the resolved mid set, or names
    /// no set. The value is kept; this is reported against the layer that set it.
    ManagerSetOutsideMid { set: String },
}

/// One problem, with the layer and the JSON pointer of the offending part.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Problem {
    pub layer: Layer,
    pub path: String,
    #[serde(flatten)]
    pub kind: ProblemKind,
}

/// One key's resolved value and the nearest layer that supplied any of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    /// `None` when no layer sets the key and it has no default.
    pub value: Option<Value>,
    pub set_by: Option<Layer>,
}

/// The result of [`resolve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resolved {
    /// The merged settings document.
    pub values: Value,
    /// Every key in the table, by dotted name.
    pub keys: BTreeMap<String, Setting>,
    /// The layer that supplied each leaf, by JSON pointer. `route.pin` and every array
    /// are one leaf; each collected fuel budget is one leaf.
    pub set_by: BTreeMap<String, Layer>,
    /// Problems in the layers, sorted.
    pub problems: Vec<Problem>,
}

impl Resolved {
    /// The resolved value of a key by dotted name.
    #[must_use]
    pub fn value(&self, name: &str) -> Option<&Value> {
        self.keys.get(name).and_then(|s| s.value.as_ref())
    }

    /// The nearest layer that supplied a key, by dotted name.
    #[must_use]
    pub fn set_by(&self, name: &str) -> Option<Layer> {
        self.keys.get(name).and_then(|s| s.set_by)
    }
}

/// The JSON pointer of a key.
#[must_use]
pub fn pointer(key: &Key) -> String {
    key.path.iter().fold(String::new(), |mut p, seg| {
        push_segment(&mut p, seg);
        p
    })
}

fn push_segment(pointer: &mut String, segment: &str) {
    pointer.push('/');
    pointer.push_str(&segment.replace('~', "~0").replace('/', "~1"));
}

fn child_pointer(pointer: &str, segment: &str) -> String {
    let mut p = pointer.to_owned();
    push_segment(&mut p, segment);
    p
}

/// Resolves every key through the layers. Never panics; problems are returned as data.
#[must_use]
pub fn resolve(layers: &Layers<'_>) -> Resolved {
    let mut problems = Vec::new();
    // Per key, the valid value of each supplied layer, farthest first.
    let mut found: Vec<Vec<(Layer, Value)>> = vec![Vec::new(); KEYS.len()];
    for layer in Layer::SUPPLIED {
        if let Some(doc) = layers.get(layer) {
            walk(doc, layer, &[], &mut found, &mut problems);
        }
    }

    let mut values = Value::Object(Map::new());
    let mut keys = BTreeMap::new();
    let mut set_by = BTreeMap::new();
    for (key, supplied) in KEYS.iter().zip(found) {
        let base = pointer(key);
        let mut leaves = BTreeMap::new();
        let mut value: Option<Value> = None;
        let mut nearest = None;
        let defaults = key.default.map(|d| (Layer::Default, d()));
        for (layer, v) in defaults.into_iter().chain(supplied) {
            nearest = Some(layer);
            match key.merge {
                Merge::Replace => {
                    leaves.clear();
                    leaves.insert(base.clone(), layer);
                    value = Some(v);
                }
                Merge::ByKey => match &mut value {
                    Some(current) => merge_by_key(current, v, &base, layer, &mut leaves),
                    None => {
                        record_leaves(&v, &base, layer, &mut leaves);
                        value = Some(v);
                    }
                },
                Merge::Collect => {
                    let list = value.get_or_insert_with(|| Value::Array(Vec::new()));
                    if let (Value::Array(all), Value::Array(items)) = (list, v) {
                        for item in items {
                            leaves.insert(child_pointer(&base, &all.len().to_string()), layer);
                            all.push(item);
                        }
                    }
                }
            }
        }
        if let Some(v) = &value {
            insert_at(&mut values, key.path, v.clone());
        }
        set_by.extend(leaves);
        keys.insert(
            key.name.to_owned(),
            Setting {
                value,
                set_by: nearest,
            },
        );
    }

    check_manager_set(&keys, &mut problems);
    problems.sort();
    problems.dedup();
    Resolved {
        values,
        keys,
        set_by,
        problems,
    }
}

/// Walks one layer's document, collecting each key's value or a problem.
fn walk(
    node: &Value,
    layer: Layer,
    path: &[&str],
    found: &mut [Vec<(Layer, Value)>],
    problems: &mut Vec<Problem>,
) {
    let here = path.iter().fold(String::new(), |mut p, s| {
        push_segment(&mut p, s);
        p
    });
    let Some(object) = node.as_object() else {
        problems.push(Problem {
            layer,
            path: here,
            kind: ProblemKind::WrongType {
                expected: "an object".into(),
            },
        });
        return;
    };
    for (name, value) in object {
        let mut sub: Vec<&str> = path.to_vec();
        sub.push(name);
        let at = child_pointer(&here, name);
        if let Some(index) = KEYS.iter().position(|k| k.path == sub.as_slice()) {
            let key = &KEYS[index];
            let scope = layer.scope();
            if !scope.is_some_and(|s| key.scopes.contains(&s)) {
                problems.push(Problem {
                    layer,
                    path: at,
                    kind: ProblemKind::NotAllowedAtScope {
                        allowed: key.scopes.to_vec(),
                    },
                });
            } else if let Err(expected) = check(&key.shape, value, &at) {
                problems.push(Problem {
                    layer,
                    path: expected.0,
                    kind: ProblemKind::WrongType {
                        expected: expected.1,
                    },
                });
            } else {
                found[index].push((layer, value.clone()));
            }
        } else if KEYS
            .iter()
            .any(|k| k.path.len() > sub.len() && k.path.starts_with(&sub))
        {
            walk(value, layer, &sub, found, problems);
        } else {
            problems.push(Problem {
                layer,
                path: at,
                kind: ProblemKind::UnknownKey,
            });
        }
    }
}

/// Checks a value against a shape. The error names the pointer of the first part that
/// fails and what was expected there.
fn check(shape: &Shape, value: &Value, at: &str) -> Result<(), (String, String)> {
    let fail = |what: &str| Err((at.to_owned(), what.to_owned()));
    match shape {
        Shape::Bool => {
            if value.is_boolean() {
                Ok(())
            } else {
                fail("true or false")
            }
        }
        Shape::Int { min, max } => match value.as_i64() {
            Some(n) if (*min..=*max).contains(&n) => Ok(()),
            _ => fail(&format!("an integer from {min} to {max}")),
        },
        Shape::Str => {
            if value.is_string() {
                Ok(())
            } else {
                fail("a string")
            }
        }
        Shape::Word(words) => match value.as_str() {
            Some(s) if words.contains(&s) => Ok(()),
            _ => fail(&format!("one of {}", words.join(", "))),
        },
        Shape::List(item) => {
            let Some(items) = value.as_array() else {
                return fail("a list");
            };
            for (i, v) in items.iter().enumerate() {
                check(item, v, &child_pointer(at, &i.to_string()))?;
            }
            Ok(())
        }
        Shape::Record {
            fields,
            open,
            nonempty,
        } => {
            let Some(object) = value.as_object() else {
                return fail("an object");
            };
            if *nonempty && object.is_empty() {
                return fail("an object with at least one field");
            }
            for f in fields.iter() {
                match object.get(f.name) {
                    Some(v) => check(&f.shape, v, &child_pointer(at, f.name))?,
                    None if f.required => {
                        return Err((child_pointer(at, f.name), "a required field".into()));
                    }
                    None => {}
                }
            }
            if !open
                && let Some(extra) = object.keys().find(|k| fields.iter().all(|f| f.name != *k))
            {
                return Err((child_pointer(at, extra), "no such field".into()));
            }
            Ok(())
        }
        Shape::Map(item) => {
            let Some(object) = value.as_object() else {
                return fail("an object");
            };
            for (k, v) in object {
                check(item, v, &child_pointer(at, k))?;
            }
            Ok(())
        }
        Shape::Checked(f, what) => {
            if value.is_null() {
                return fail(what);
            }
            f(value).map_err(|why| (at.to_owned(), format!("{what} ({why})")))
        }
    }
}

/// Merges `nearer` into `current` key by key, recording the layer of each new leaf.
fn merge_by_key(
    current: &mut Value,
    nearer: Value,
    at: &str,
    layer: Layer,
    leaves: &mut BTreeMap<String, Layer>,
) {
    match (current, nearer) {
        (Value::Object(cur), Value::Object(near)) => {
            for (k, v) in near {
                let p = child_pointer(at, &k);
                match cur.get_mut(&k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_by_key(existing, v, &p, layer, leaves);
                    }
                    _ => {
                        remove_leaves(leaves, &p);
                        record_leaves(&v, &p, layer, leaves);
                        cur.insert(k, v);
                    }
                }
            }
        }
        (current, nearer) => {
            remove_leaves(leaves, at);
            record_leaves(&nearer, at, layer, leaves);
            *current = nearer;
        }
    }
}

fn remove_leaves(leaves: &mut BTreeMap<String, Layer>, at: &str) {
    let below = format!("{at}/");
    leaves.retain(|p, _| p != at && !p.starts_with(&below));
}

fn record_leaves(value: &Value, at: &str, layer: Layer, leaves: &mut BTreeMap<String, Layer>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (k, v) in map {
                record_leaves(v, &child_pointer(at, k), layer, leaves);
            }
        }
        Value::Object(_) => {}
        _ => {
            leaves.insert(at.to_owned(), layer);
        }
    }
}

fn insert_at(root: &mut Value, path: &[&str], value: Value) {
    let mut node = root;
    for (i, seg) in path.iter().enumerate() {
        let Value::Object(map) = node else { return };
        if i + 1 == path.len() {
            map.insert((*seg).to_owned(), value);
            return;
        }
        node = map
            .entry((*seg).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

/// Every family of the resolved manager set must be in the resolved mid set.
fn check_manager_set(keys: &BTreeMap<String, Setting>, problems: &mut Vec<Problem>) {
    let Some(manager) = keys.get("route.manager") else {
        return;
    };
    let Some(set) = manager
        .value
        .as_ref()
        .and_then(|m| m.get("set"))
        .and_then(Value::as_str)
    else {
        return;
    };
    let sets = keys.get("route.sets").and_then(|s| s.value.as_ref());
    let families = |name: &str| -> Option<Vec<Value>> {
        sets?.get(name)?.get("families")?.as_array().cloned()
    };
    let inside = match (families(set), families("mid")) {
        (Some(chosen), Some(mid)) => chosen.iter().all(|f| mid.contains(f)),
        _ => false,
    };
    if !inside {
        problems.push(Problem {
            layer: manager.set_by.unwrap_or(Layer::Default),
            path: "/route/manager/set".into(),
            kind: ProblemKind::ManagerSetOutsideMid {
                set: set.to_owned(),
            },
        });
    }
}

/// Whether changing a key's resolved value from `before` to `after` widens what may be
/// spent, by the key's rule in the table. `None` is an unset value.
#[must_use]
pub fn wider(key: &Key, before: Option<&Value>, after: Option<&Value>) -> bool {
    if !key.spend_bearing || before == after {
        return false;
    }
    let default = key.default.map(|d| d());
    wider_by(&key.wider, default.as_ref(), before, after)
}

fn wider_by(
    rule: &Wider,
    default: Option<&Value>,
    before: Option<&Value>,
    after: Option<&Value>,
) -> bool {
    if before == after {
        return false;
    }
    match rule {
        Wider::Never => false,
        Wider::AnyChange => true,
        Wider::AnyChangeExceptTo(word) => after.and_then(Value::as_str) != Some(word),
        Wider::AnyChangeExceptToDefault => after != default,
        Wider::Higher | Wider::Lower | Wider::Order(_) | Wider::FalseToTrue => {
            match (
                before.and_then(|v| rank(rule, v)),
                after.and_then(|v| rank(rule, v)),
            ) {
                (Some(b), Some(a)) => a > b,
                // Setting, clearing, or an unrankable value is wider.
                _ => true,
            }
        }
        Wider::AddsItem => {
            let had = before.and_then(Value::as_array);
            match after.and_then(Value::as_array) {
                Some(items) => items
                    .iter()
                    .any(|item| !had.is_some_and(|had| had.contains(item))),
                None => before.is_some(),
            }
        }
        Wider::Fields(fields) => fields.iter().any(|(name, rule)| {
            let d = default.and_then(|d| d.get(*name));
            let b = before.and_then(|v| v.get(*name));
            let a = after.and_then(|v| v.get(*name));
            wider_by(rule, d, b, a)
        }),
        Wider::Entries(rule) => {
            let empty = Map::new();
            let b = before.and_then(Value::as_object).unwrap_or(&empty);
            let a = after.and_then(Value::as_object).unwrap_or(&empty);
            a.iter().any(|(k, v)| match b.get(k) {
                None => true,
                Some(old) => wider_by(rule, None, Some(old), Some(v)),
            })
        }
        Wider::FuelBudgets => fuel_wider(before, after),
    }
}

/// A position on the key's scale, larger being wider.
fn rank(rule: &Wider, value: &Value) -> Option<i64> {
    match rule {
        Wider::Higher => value.as_i64(),
        Wider::Lower => value.as_i64().map(|n| -n),
        Wider::Order(words) => {
            let word = value.as_str()?;
            words.iter().position(|w| *w == word).map(|i| i as i64)
        }
        Wider::FalseToTrue => value.as_bool().map(i64::from),
        _ => None,
    }
}

fn fuel_wider(before: Option<&Value>, after: Option<&Value>) -> bool {
    let empty = Vec::new();
    let b = before.and_then(Value::as_array).unwrap_or(&empty);
    let a = after.and_then(Value::as_array).unwrap_or(&empty);
    fn limit(v: &Value) -> Option<i64> {
        v.get("limit_fuel").and_then(Value::as_i64)
    }
    fn cross(v: &Value) -> Option<&str> {
        v.get("on_cross").and_then(Value::as_str)
    }
    let no_wider = |old: &Value, new: &Value| {
        new.get("id") == old.get("id")
            && new.get("kind") == old.get("kind")
            && limit(new) <= limit(old)
            && !(cross(old) == Some("stop") && cross(new) == Some("debt"))
    };
    // Each earlier budget must survive in the new list, no wider than it was.
    b.iter().any(|old| !a.iter().any(|new| no_wider(old, new)))
}

/// The narrowest value a key can take, where its rule names one.
fn narrowest(key: &Key) -> Option<Value> {
    match (&key.wider, &key.shape) {
        (Wider::Higher, Shape::Int { min, .. }) => Some(Value::from(*min)),
        (Wider::Order(words), _) => words.first().map(|w| Value::from(*w)),
        (Wider::FalseToTrue, _) => Some(Value::Bool(false)),
        (Wider::AnyChangeExceptTo(word), _) => Some(Value::from(*word)),
        (Wider::AnyChangeExceptToDefault, _) => key.default.map(|d| d()),
        (Wider::AddsItem | Wider::FuelBudgets, _) => Some(Value::Array(Vec::new())),
        _ => None,
    }
}

/// One key whose resolved value changed, or that the mission's definition newly set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
    pub spend_bearing: bool,
    /// The mission's definition sets the key now and did not before.
    pub newly_set: bool,
    pub wider: bool,
}

/// Compares resolved settings before and after a proposed change to a mission's own
/// definition, key by key. A key the definition newly sets counts as wider, even at an
/// unchanged value, unless the value is the narrowest the key can take.
#[must_use]
pub fn is_wider(before: &Resolved, after: &Resolved) -> Vec<Change> {
    let mut changes = Vec::new();
    for key in KEYS {
        let b = before.value(key.name);
        let a = after.value(key.name);
        let base = pointer(key);
        let own = |r: &Resolved| -> Vec<String> {
            let below = format!("{base}/");
            r.set_by
                .iter()
                .filter(|(p, l)| (**p == base || p.starts_with(&below)) && l.is_definition())
                .map(|(p, _)| p.clone())
                .collect()
        };
        let newly_set = if key.merge == Merge::Collect {
            own(after).len() > own(before).len()
        } else {
            let had = own(before);
            own(after).iter().any(|p| !had.contains(p))
        };
        if b == a && !newly_set {
            continue;
        }
        let mut is_wider = wider(key, b, a);
        if newly_set && key.spend_bearing && !is_wider && key.merge != Merge::Collect {
            is_wider = narrowest(key).is_none_or(|n| a != Some(&n));
        }
        changes.push(Change {
            key: key.name.to_owned(),
            before: b.cloned(),
            after: a.cloned(),
            spend_bearing: key.spend_bearing,
            newly_set,
            wider: is_wider,
        });
    }
    changes
}
