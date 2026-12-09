//! The one merge function for a synced row, written from the shared table in
//! `crates/vapor-proto/fixtures/sync-merge-v1.json`.
//!
//! The fixture is generated in `vaportown/vaportown` by running the relay's merge over a
//! systematic table of stored rows and incoming changes, and this module must return the same
//! result for every case. Inputs: the stored row (fence, row stamp, per-field stamps, values,
//! and a delete clock) and an incoming change (fence, stamp, operation, changed fields, and
//! the full envelope with optional per-field stamps under `_col_hlcs`).
//!
//! Rules, in order:
//! - An incoming fence below the stored fence refuses the change whole (`stale_fence`).
//! - On an append-only table (`posts`, `decisions`, `events`) a delete is refused, and an
//!   upsert to a live row is refused unless it repeats the stored values exactly.
//! - A higher fence lets every field the change carries win, and a delete at a higher fence
//!   clears every field.
//! - At the same fence, a field takes the incoming value when its stamp is later, or equal
//!   with the larger canonical JSON (keys sorted, JavaScript number text) compared in UTF-16
//!   code units. A field stamped at or below the row's delete clock is ignored.
//! - A field the writer did not stamp keeps an untracked clock (`~u:<field>`) at the row
//!   stamp, and a stamped write to the field replaces it.
//!
//! The released client merges `core_tasks` and Forum rows with its own rules; the fixture's
//! `releasedClient` cases name every difference. This function is not wired into those paths.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Field-clock key that holds the row's delete clock.
pub const DELETED_KEY: &str = "__deleted";
/// Prefix of the field-clock key for a field written without its own stamp.
pub const UNTRACKED_PREFIX: &str = "~u:";
const COL_HLCS: &str = "_col_hlcs";
const APPEND_ONLY_TABLES: [&str; 3] = ["posts", "decisions", "events"];

/// A stored synced row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityState {
    pub hlc: String,
    pub fence: i64,
    pub deleted: bool,
    pub col_hlcs: BTreeMap<String, String>,
    pub envelope: Map<String, Value>,
}

/// An incoming change to one row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntityChange {
    pub table: String,
    pub op: String,
    pub hlc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fence: Option<i64>,
    #[serde(default)]
    pub changed_cols: Map<String, Value>,
    #[serde(default)]
    pub envelope: Map<String, Value>,
}

/// Why a change was not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeRefusal {
    StaleFence,
    AppendOnly,
}

/// The row after a merge, whether anything changed, and the refusal if there was one.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    pub state: EntityState,
    pub applied: bool,
    pub reason: Option<MergeRefusal>,
}

/// Whether `value` is a canonical stamp: `<ms:13><counter:4>-<device:16 lowercase hex>`.
#[must_use]
pub fn is_hlc_stamp(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 34
        && b[..17].iter().all(u8::is_ascii_digit)
        && b[17] == b'-'
        && b[18..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

fn stamp_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|s| is_hlc_stamp(s))
}

/// Canonical JSON text of a value: object keys sorted in UTF-16 code-unit order, strings
/// escaped and numbers written as JavaScript's `JSON.stringify` writes them. A missing value
/// is `null`.
#[must_use]
pub fn canonical_json(value: Option<&Value>) -> String {
    let mut out = String::new();
    write_canonical(value.unwrap_or(&Value::Null), &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number(n.as_f64().unwrap_or(f64::NAN))),
        Value::String(s) => write_js_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| utf16_cmp(a, b));
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js_string(key, out);
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
    }
}

fn write_js_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// A finite number as ECMAScript's `Number.prototype.toString` writes it.
#[must_use]
pub fn js_number(x: f64) -> String {
    if !x.is_finite() {
        return "null".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    // Rust writes the shortest digits that round-trip, as ECMAScript requires.
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i64;
    let n = exp.parse::<i64>().unwrap_or(0) + 1;
    let body = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let e = n - 1;
        let e = if e >= 0 {
            format!("+{e}")
        } else {
            e.to_string()
        };
        if k == 1 {
            format!("{digits}e{e}")
        } else {
            format!("{}.{}e{e}", &digits[..1], &digits[1..])
        }
    };
    format!("{sign}{body}")
}

/// Orders two strings by their UTF-16 code units, as JavaScript compares strings.
#[must_use]
pub fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn wins_lww(
    incoming_hlc: &str,
    incoming_val: Option<&Value>,
    existing_hlc: Option<&str>,
    existing_val: Option<&Value>,
) -> bool {
    let Some(existing_hlc) = existing_hlc else {
        return true;
    };
    match incoming_hlc.cmp(existing_hlc) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => {
            utf16_cmp(&canonical_json(incoming_val), &canonical_json(existing_val))
                != Ordering::Less
        }
    }
}

fn object_text(map: &Map<String, Value>) -> String {
    let mut out = String::new();
    write_canonical(&Value::Object(map.clone()), &mut out);
    out
}

fn reserved(key: &str) -> bool {
    key == COL_HLCS || key == DELETED_KEY || key.starts_with(UNTRACKED_PREFIX)
}

/// Merges `change` into `current` (`None` when the row is absent).
#[must_use]
pub fn merge_entity(current: Option<&EntityState>, change: &EntityChange) -> MergeOutcome {
    let incoming_fence = change.fence.unwrap_or(0);
    let current_fence = current.map_or(0, |c| c.fence);

    if let Some(current) = current
        && incoming_fence < current_fence
    {
        return MergeOutcome {
            state: current.clone(),
            applied: false,
            reason: Some(MergeRefusal::StaleFence),
        };
    }

    if APPEND_ONLY_TABLES.contains(&change.table.as_str()) {
        if change.op == "delete" {
            let state = current.cloned().unwrap_or_else(|| EntityState {
                hlc: change.hlc.clone(),
                fence: incoming_fence,
                deleted: true,
                col_hlcs: BTreeMap::from([(DELETED_KEY.to_owned(), change.hlc.clone())]),
                envelope: Map::new(),
            });
            return MergeOutcome {
                state,
                applied: false,
                reason: Some(MergeRefusal::AppendOnly),
            };
        }
        if let Some(current) = current
            && !current.deleted
        {
            let mut candidate = change.envelope.clone();
            for (k, v) in &change.changed_cols {
                candidate.insert(k.clone(), v.clone());
            }
            candidate.remove(COL_HLCS);
            let same = object_text(&candidate) == object_text(&current.envelope);
            return MergeOutcome {
                state: current.clone(),
                applied: false,
                reason: (!same).then_some(MergeRefusal::AppendOnly),
            };
        }
    }

    let fence_advanced = current.is_some() && incoming_fence > current_fence;
    let mut col_hlcs = current.map(|c| c.col_hlcs.clone()).unwrap_or_default();
    let mut envelope = current.map(|c| c.envelope.clone()).unwrap_or_default();
    let mut delete_hlc = col_hlcs.get(DELETED_KEY).cloned();

    if change.op == "delete" {
        if fence_advanced || delete_hlc.as_ref().is_none_or(|d| change.hlc >= *d) {
            delete_hlc = Some(change.hlc.clone());
            col_hlcs.insert(DELETED_KEY.to_owned(), change.hlc.clone());
        }
        let delete_hlc = delete_hlc.unwrap_or_default();
        let keys: Vec<String> = col_hlcs
            .keys()
            .filter(|k| *k != DELETED_KEY)
            .cloned()
            .collect();
        for key in keys {
            if fence_advanced || col_hlcs[&key] <= delete_hlc {
                col_hlcs.remove(&key);
                envelope.remove(key.strip_prefix(UNTRACKED_PREFIX).unwrap_or(&key));
            }
        }
    } else {
        if fence_advanced
            && let Some(d) = &delete_hlc
            && change.hlc <= *d
        {
            col_hlcs.remove(DELETED_KEY);
            delete_hlc = None;
        }
        let at_or_below_delete =
            |stamp: &str| !fence_advanced && delete_hlc.as_deref().is_some_and(|d| stamp <= d);
        let embedded = change.envelope.get(COL_HLCS).and_then(Value::as_object);
        let changed: BTreeSet<&String> = change
            .changed_cols
            .keys()
            .filter(|k| !reserved(k))
            .collect();

        for (col, val) in change.changed_cols.iter().filter(|(k, _)| !reserved(k)) {
            let stamp = stamp_of(embedded.and_then(|e| e.get(col))).unwrap_or(&change.hlc);
            if at_or_below_delete(stamp) {
                continue;
            }
            if fence_advanced
                || wins_lww(
                    stamp,
                    Some(val),
                    col_hlcs.get(col).map(String::as_str),
                    envelope.get(col),
                )
            {
                col_hlcs.insert(col.clone(), stamp.to_owned());
                col_hlcs.remove(&format!("{UNTRACKED_PREFIX}{col}"));
                envelope.insert(col.clone(), val.clone());
            }
        }

        for (col, val) in change.envelope.iter().filter(|(k, _)| !reserved(k)) {
            if changed.contains(col) {
                continue;
            }
            if let Some(stamp) = stamp_of(embedded.and_then(|e| e.get(col))) {
                if at_or_below_delete(stamp) {
                    continue;
                }
                if wins_lww(
                    stamp,
                    Some(val),
                    col_hlcs.get(col).map(String::as_str),
                    envelope.get(col),
                ) {
                    col_hlcs.insert(col.clone(), stamp.to_owned());
                    col_hlcs.remove(&format!("{UNTRACKED_PREFIX}{col}"));
                    envelope.insert(col.clone(), val.clone());
                }
                continue;
            }
            if col_hlcs.contains_key(col) || at_or_below_delete(&change.hlc) {
                continue;
            }
            let untracked = format!("{UNTRACKED_PREFIX}{col}");
            if wins_lww(
                &change.hlc,
                Some(val),
                col_hlcs.get(&untracked).map(String::as_str),
                envelope.get(col),
            ) {
                col_hlcs.insert(untracked, change.hlc.clone());
                envelope.insert(col.clone(), val.clone());
            }
        }
    }

    let mut max_hlc = match current {
        Some(c) if c.hlc > change.hlc => c.hlc.clone(),
        _ => change.hlc.clone(),
    };
    let mut max_live: Option<&String> = None;
    for (key, stamp) in &col_hlcs {
        if *stamp > max_hlc {
            max_hlc = stamp.clone();
        }
        if key != DELETED_KEY && max_live.is_none_or(|m| stamp > m) {
            max_live = Some(stamp);
        }
    }
    let deleted = col_hlcs
        .get(DELETED_KEY)
        .is_some_and(|d| max_live.is_none_or(|m| d >= m));
    if deleted {
        envelope.clear();
    }

    let state = EntityState {
        hlc: max_hlc,
        fence: current_fence.max(incoming_fence),
        deleted,
        col_hlcs,
        envelope,
    };
    let applied = current.is_none_or(|c| {
        c.hlc != state.hlc
            || c.fence != state.fence
            || c.deleted != state.deleted
            || c.col_hlcs != state.col_hlcs
            || object_text(&c.envelope) != object_text(&state.envelope)
    });
    MergeOutcome {
        state,
        applied,
        reason: None,
    }
}

#[cfg(test)]
mod released;
#[cfg(test)]
mod tests;
