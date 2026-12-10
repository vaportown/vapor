// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The one merge function for a synced row, pinned by the shared table in
//! `crates/vapor-proto/fixtures/sync-merge-v1.json`.
//!
//! The fixture is generated in `vaportown/vaportown` by running the relay's `mergeEntityEnvelope`
//! over a systematic table of stored rows and incoming changes. This module follows that
//! function pass for pass (the same two field loops, the same skip of an unstamped field that
//! already has a clock, the same row-stamp and `deleted` computation), so it returns the same
//! result for every case, defects included. Inputs: the stored row (fence, row stamp, per-field
//! stamps, values, and a delete clock) and an incoming change (fence, stamp, operation, changed
//! fields, and the full envelope with optional per-field stamps under `_col_hlcs`).
//!
//! Rules, in order:
//! - An incoming fence below the stored fence refuses the change whole (`stale_fence`).
//! - On an append-only table (`posts`, `decisions`, `events`, in any namespace) a delete is
//!   refused, and an upsert to a live row is refused unless it repeats the stored values.
//! - A higher fence lets every field the change lists win, and a delete at a higher fence
//!   clears every field.
//! - At the same fence, a field takes the incoming value when its stamp is later, or equal
//!   with the larger canonical JSON (keys sorted, JavaScript number text) compared in UTF-16
//!   code units. A field stamped at or below the row's delete clock is ignored.
//! - A field the writer did not stamp keeps an untracked clock (`~u:<field>`) at the row
//!   stamp, and a stamped write to the field replaces it.
//!
//! Two defects of the cloud function are copied on purpose, so that both sides agree until a
//! reviewed change fixes the cloud function under a new fixture version:
//! - `untracked-clock-ignored` (case
//!   `untracked/older-tracked-write-overwrites-later-untracked-value`): a stamped write compares
//!   only against a tracked clock, so it replaces a value whose `~u:` clock is later.
//! - `delete-clock-clears-later-field` (case
//!   `delete-clock/older-delete-clears-field-written-below-the-clock`): after a higher fence
//!   writes a field at or below the delete clock, a delete at that fence clears it whatever
//!   its own stamp.
//!
//! The third marked defect, `prototype-field-name`, is not copied: field names such as
//! `toString` merge here like any other name, where the cloud function throws or skips them.
//!
//! Values are read and written by this module's own [`Json`] type, not `serde_json`, so a
//! number is read as JavaScript reads it (`serde_json` without `float_roundtrip` reads some
//! numbers one step off) and text keeps lone surrogates. The entry real code calls is
//! [`merge_json_text`].
//!
//! The released client merges `core_tasks` and Forum rows with its own rules, and they keep
//! them in this slice; the fixture's `releasedClient` cases name the differences.
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Text as UTF-16 code units, which is how JavaScript holds, orders, and compares it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Utf16(pub Vec<u16>);

impl Utf16 {
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(text.encode_utf16().collect())
    }

    fn starts_with(&self, prefix: &str) -> bool {
        let prefix: Vec<u16> = prefix.encode_utf16().collect();
        self.0.starts_with(&prefix)
    }

    fn strip(&self, prefix: &str) -> Option<Self> {
        self.starts_with(prefix)
            .then(|| Self(self.0[prefix.encode_utf16().count()..].to_vec()))
    }

    fn prefixed(prefix: &str, rest: &Self) -> Self {
        let mut units: Vec<u16> = prefix.encode_utf16().collect();
        units.extend_from_slice(&rest.0);
        Self(units)
    }

    /// The text as a Rust string, when it holds no lone surrogate.
    #[must_use]
    pub fn to_string_lossless(&self) -> Option<String> {
        String::from_utf16(&self.0).ok()
    }
}

/// A JSON object; `BTreeMap` order over UTF-16 units is JavaScript's sorted-key order.
pub type Object = BTreeMap<Utf16, Json>;

/// A JSON value as JavaScript holds one: every number is an `f64`.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Object(Object),
    String(Utf16),
    Null,
    Bool(bool),
    Number(f64),
    Array(Vec<Json>),
}

impl Json {
    /// Reads JSON text as `JSON.parse` does: numbers through a correctly rounding reader, a
    /// repeated key keeps its last value, and `\u` escapes may leave lone surrogates.
    pub fn parse(text: &str) -> Result<Json, String> {
        let mut reader = Reader {
            b: text.as_bytes(),
            text,
            i: 0,
            depth: 0,
        };
        let value = reader.value()?;
        reader.space();
        if reader.i != reader.b.len() {
            return Err("trailing text after JSON".into());
        }
        Ok(value)
    }

    fn str(text: &str) -> Json {
        Json::String(Utf16::new(text))
    }

    fn as_object(&self) -> Option<&Object> {
        match self {
            Json::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Canonical text: keys sorted, strings escaped and numbers written as `JSON.stringify`
    /// writes them, as UTF-16 code units.
    #[must_use]
    pub fn canonical(&self) -> Vec<u16> {
        let mut out = Vec::new();
        write_canonical(self, &mut out);
        out
    }

    /// Canonical text as a string. Lone surrogates are escaped, so it is always valid.
    #[must_use]
    pub fn to_text(&self) -> String {
        String::from_utf16(&self.canonical()).unwrap_or_default()
    }
}

/// The text of a JSON string value when it is a canonical stamp.
fn stamp_text(value: Option<&Json>) -> Option<String> {
    match value {
        Some(Json::String(text)) => text.to_string_lossless().filter(|s| is_hlc_stamp(s)),
        _ => None,
    }
}

struct Reader<'a> {
    b: &'a [u8],
    text: &'a str,
    depth: usize,
    i: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("expected '{}' at {}", byte as char, self.i))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.space();
        match self.peek().ok_or("unexpected end of JSON")? {
            b'{' => {
                self.nest()?;
                self.i += 1;
                let mut map = Object::new();
                self.space();
                if self.peek() == Some(b'}') {
                    self.i += 1;
                } else {
                    loop {
                        self.space();
                        let key = self.string()?;
                        self.space();
                        self.expect(b':')?;
                        let value = self.value()?;
                        map.insert(key, value);
                        self.space();
                        if self.peek() == Some(b',') {
                            self.i += 1;
                        } else {
                            self.expect(b'}')?;
                            break;
                        }
                    }
                }
                self.depth -= 1;
                Ok(Json::Object(map))
            }
            b'[' => {
                self.nest()?;
                self.i += 1;
                let mut list = Vec::new();
                self.space();
                if self.peek() == Some(b']') {
                    self.i += 1;
                } else {
                    loop {
                        list.push(self.value()?);
                        self.space();
                        if self.peek() == Some(b',') {
                            self.i += 1;
                        } else {
                            self.expect(b']')?;
                            break;
                        }
                    }
                }
                self.depth -= 1;
                Ok(Json::Array(list))
            }
            b'"' => Ok(Json::String(self.string()?)),
            b't' => self.word("true", Json::Bool(true)),
            b'f' => self.word("false", Json::Bool(false)),
            b'n' => self.word("null", Json::Null),
            _ => self.number(),
        }
    }

    fn nest(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > 512 {
            return Err("JSON nested too deeply".into());
        }
        Ok(())
    }

    fn word(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(value)
        } else {
            Err(format!("invalid JSON at {}", self.i))
        }
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let first = self.peek();
        let int = self.digits();
        if int == 0 || (first == Some(b'0') && int > 1) {
            return Err(format!("invalid number at {start}"));
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return Err(format!("invalid number at {start}"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(format!("invalid number at {start}"));
            }
        }
        // Rust's float reader rounds correctly, as JavaScript's does.
        self.text[start..self.i]
            .parse::<f64>()
            .map(Json::Number)
            .map_err(|e| e.to_string())
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let hex = self
            .text
            .get(self.i..self.i + 4)
            .ok_or("short \\u escape")?;
        // Exactly four hex digits: `from_str_radix` alone would take a sign such as `+041`.
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid \\u escape".into());
        }
        self.i += 4;
        u16::from_str_radix(hex, 16).map_err(|_| "invalid \\u escape".into())
    }

    fn string(&mut self) -> Result<Utf16, String> {
        self.expect(b'"')?;
        let mut units = Vec::new();
        loop {
            let start = self.i;
            while self
                .peek()
                .is_some_and(|b| b != b'"' && b != b'\\' && b >= 0x20)
            {
                self.i += 1;
            }
            units.extend(self.text[start..self.i].encode_utf16());
            match self.peek().ok_or("unterminated string")? {
                b'"' => {
                    self.i += 1;
                    return Ok(Utf16(units));
                }
                b'\\' => {
                    self.i += 1;
                    let escape = self.peek().ok_or("unterminated escape")?;
                    self.i += 1;
                    units.push(match escape {
                        b'"' => 0x22,
                        b'\\' => 0x5c,
                        b'/' => 0x2f,
                        b'b' => 0x08,
                        b'f' => 0x0c,
                        b'n' => 0x0a,
                        b'r' => 0x0d,
                        b't' => 0x09,
                        b'u' => self.hex4()?,
                        _ => return Err("invalid escape".into()),
                    });
                }
                _ => return Err("control character in string".into()),
            }
        }
    }
}

fn push_str(out: &mut Vec<u16>, text: &str) {
    out.extend(text.encode_utf16());
}

fn write_string(units: &[u16], out: &mut Vec<u16>) {
    out.push(0x22);
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        match u {
            0x22 => push_str(out, "\\\""),
            0x5c => push_str(out, "\\\\"),
            0x08 => push_str(out, "\\b"),
            0x0c => push_str(out, "\\f"),
            0x0a => push_str(out, "\\n"),
            0x0d => push_str(out, "\\r"),
            0x09 => push_str(out, "\\t"),
            u if u < 0x20 => push_str(out, &format!("\\u{u:04x}")),
            0xd800..=0xdbff
                if units
                    .get(i + 1)
                    .is_some_and(|n| (0xdc00..=0xdfff).contains(n)) =>
            {
                out.push(u);
                out.push(units[i + 1]);
                i += 1;
            }
            0xd800..=0xdfff => push_str(out, &format!("\\u{u:04x}")),
            u => out.push(u),
        }
        i += 1;
    }
    out.push(0x22);
}

fn write_canonical(value: &Json, out: &mut Vec<u16>) {
    match value {
        Json::Null => push_str(out, "null"),
        Json::Bool(b) => push_str(out, if *b { "true" } else { "false" }),
        Json::Number(n) => push_str(out, &js_number(*n)),
        Json::String(s) => write_string(&s.0, out),
        Json::Array(items) => {
            out.push(u16::from(b'['));
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(u16::from(b','));
                }
                write_canonical(item, out);
            }
            out.push(u16::from(b']'));
        }
        Json::Object(map) => {
            out.push(u16::from(b'{'));
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(u16::from(b','));
                }
                write_string(&key.0, out);
                out.push(u16::from(b':'));
                write_canonical(item, out);
            }
            out.push(u16::from(b'}'));
        }
    }
}

/// A number as ECMAScript's `Number.prototype.toString` writes it (`null` when not finite).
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

/// Field-clock key that holds the row's delete clock.
pub const DELETED_KEY: &str = "__deleted";
/// Prefix of the field-clock key for a field written without its own stamp.
pub const UNTRACKED_PREFIX: &str = "~u:";
const COL_HLCS: &str = "_col_hlcs";
const APPEND_ONLY_TABLES: [&str; 3] = ["posts", "decisions", "events"];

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

/// A stored synced row.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityState {
    pub envelope: Object,
    pub col_hlcs: BTreeMap<Utf16, String>,
    pub deleted: bool,
    pub hlc: String,
    pub fence: i64,
}

/// An incoming change to one row.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityChange {
    pub table: String,
    pub op: String,
    pub namespace: String,
    pub hlc: String,
    pub changed_cols: Object,
    pub envelope: Object,
    pub fence: Option<i64>,
}

/// Why a change was not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeRefusal {
    StaleFence,
    AppendOnly,
}

impl MergeRefusal {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::StaleFence => "stale_fence",
            Self::AppendOnly => "append_only",
        }
    }
}

/// The row after a merge, whether anything changed, and the refusal if there was one.
#[derive(Debug, Clone, PartialEq)]
pub struct MergeOutcome {
    pub state: EntityState,
    pub applied: bool,
    pub reason: Option<MergeRefusal>,
}

fn field<'a>(object: &'a Object, key: &str) -> Option<&'a Json> {
    object.get(&Utf16::new(key))
}

fn text_field(object: &Object, key: &str) -> Result<String, String> {
    match field(object, key) {
        Some(Json::String(text)) => text
            .to_string_lossless()
            .ok_or_else(|| format!("{key} is not text")),
        _ => Err(format!("{key} must be a string")),
    }
}

fn fence_field(object: &Object, key: &str) -> Result<Option<i64>, String> {
    match field(object, key) {
        None => Ok(None),
        Some(Json::Number(n)) if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 => {
            Ok(Some(*n as i64))
        }
        Some(_) => Err(format!("{key} must be a safe integer")),
    }
}

fn object_field(object: &Object, key: &str) -> Result<Object, String> {
    match field(object, key) {
        None => Ok(Object::new()),
        Some(Json::Object(map)) => Ok(map.clone()),
        Some(_) => Err(format!("{key} must be an object")),
    }
}

impl EntityState {
    /// Reads a stored row: `{hlc, fence, deleted, colHlcs, envelope}`.
    pub fn from_json(value: &Json) -> Result<Self, String> {
        let object = value.as_object().ok_or("stored row must be an object")?;
        let mut col_hlcs = BTreeMap::new();
        for (key, stamp) in object_field(object, "colHlcs")? {
            let stamp = stamp_text(Some(&stamp)).ok_or("field clocks must be stamps")?;
            col_hlcs.insert(key, stamp);
        }
        let hlc = text_field(object, "hlc")?;
        if !is_hlc_stamp(&hlc) {
            return Err("row stamp must be a stamp".into());
        }
        Ok(Self {
            hlc,
            fence: fence_field(object, "fence")?.unwrap_or(0),
            deleted: matches!(field(object, "deleted"), Some(Json::Bool(true))),
            col_hlcs,
            envelope: object_field(object, "envelope")?,
        })
    }

    /// Writes the row in the same shape `from_json` reads.
    #[must_use]
    pub fn to_json(&self) -> Json {
        let mut object = Object::new();
        object.insert(Utf16::new("hlc"), Json::str(&self.hlc));
        object.insert(Utf16::new("fence"), Json::Number(self.fence as f64));
        object.insert(Utf16::new("deleted"), Json::Bool(self.deleted));
        object.insert(
            Utf16::new("colHlcs"),
            Json::Object(
                self.col_hlcs
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::str(v)))
                    .collect(),
            ),
        );
        object.insert(Utf16::new("envelope"), Json::Object(self.envelope.clone()));
        Json::Object(object)
    }
}

impl EntityChange {
    /// Reads a change: `{namespace, table, op, hlc, fence?, changedCols, envelope}`.
    pub fn from_json(value: &Json) -> Result<Self, String> {
        let object = value.as_object().ok_or("change must be an object")?;
        let hlc = text_field(object, "hlc")?;
        if !is_hlc_stamp(&hlc) {
            return Err("change stamp must be a stamp".into());
        }
        Ok(Self {
            namespace: text_field(object, "namespace").unwrap_or_default(),
            table: text_field(object, "table")?,
            op: text_field(object, "op")?,
            hlc,
            fence: fence_field(object, "fence")?,
            changed_cols: object_field(object, "changedCols")?,
            envelope: object_field(object, "envelope")?,
        })
    }
}

impl MergeOutcome {
    /// `{applied, reason?, state}`, the shape of a fixture case's `expect`.
    #[must_use]
    pub fn to_json(&self) -> Json {
        let mut object = Object::new();
        object.insert(Utf16::new("applied"), Json::Bool(self.applied));
        if let Some(reason) = self.reason {
            object.insert(Utf16::new("reason"), Json::str(reason.code()));
        }
        object.insert(Utf16::new("state"), self.state.to_json());
        Json::Object(object)
    }
}

/// Merges a change given as JSON text into a stored row given as JSON text (`None` when the
/// row is absent). This is the entry real code calls: it reads both through [`Json::parse`].
pub fn merge_json_text(stored: Option<&str>, change: &str) -> Result<MergeOutcome, String> {
    let stored = stored
        .map(|text| Json::parse(text).and_then(|json| EntityState::from_json(&json)))
        .transpose()?;
    let change = EntityChange::from_json(&Json::parse(change)?)?;
    Ok(merge_entity(stored.as_ref(), &change))
}

/// Orders two strings by their UTF-16 code units, as JavaScript compares strings.
#[must_use]
pub fn utf16_cmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn canonical_of(value: Option<&Json>) -> Vec<u16> {
    value.unwrap_or(&Json::Null).canonical()
}

fn wins_lww(
    incoming_hlc: &str,
    incoming_val: Option<&Json>,
    existing_hlc: Option<&str>,
    existing_val: Option<&Json>,
) -> bool {
    let Some(existing_hlc) = existing_hlc else {
        return true;
    };
    match incoming_hlc.cmp(existing_hlc) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => canonical_of(incoming_val) >= canonical_of(existing_val),
    }
}

fn reserved(key: &Utf16) -> bool {
    *key == Utf16::new(COL_HLCS)
        || *key == Utf16::new(DELETED_KEY)
        || key.starts_with(UNTRACKED_PREFIX)
}

fn object_text(map: &Object) -> Vec<u16> {
    Json::Object(map.clone()).canonical()
}

/// Merges `change` into `current` (`None` when the row is absent).
#[must_use]
pub fn merge_entity(current: Option<&EntityState>, change: &EntityChange) -> MergeOutcome {
    let incoming_fence = change.fence.unwrap_or(0);
    let current_fence = current.map_or(0, |c| c.fence);
    let deleted_key = Utf16::new(DELETED_KEY);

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
                col_hlcs: BTreeMap::from([(deleted_key.clone(), change.hlc.clone())]),
                envelope: Object::new(),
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
            candidate.remove(&Utf16::new(COL_HLCS));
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
    let mut delete_hlc = col_hlcs.get(&deleted_key).cloned();

    if change.op == "delete" {
        if fence_advanced || delete_hlc.as_ref().is_none_or(|d| change.hlc >= *d) {
            delete_hlc = Some(change.hlc.clone());
            col_hlcs.insert(deleted_key.clone(), change.hlc.clone());
        }
        let delete_hlc = delete_hlc.unwrap_or_default();
        let keys: Vec<Utf16> = col_hlcs
            .keys()
            .filter(|k| **k != deleted_key)
            .cloned()
            .collect();
        for key in keys {
            if fence_advanced || col_hlcs[&key] <= delete_hlc {
                col_hlcs.remove(&key);
                envelope.remove(&key.strip(UNTRACKED_PREFIX).unwrap_or(key));
            }
        }
    } else {
        if fence_advanced
            && let Some(d) = &delete_hlc
            && change.hlc <= *d
        {
            col_hlcs.remove(&deleted_key);
            delete_hlc = None;
        }
        let at_or_below_delete =
            |stamp: &str| !fence_advanced && delete_hlc.as_deref().is_some_and(|d| stamp <= d);
        let embedded = field(&change.envelope, COL_HLCS).and_then(Json::as_object);

        for (col, val) in change.changed_cols.iter().filter(|(k, _)| !reserved(k)) {
            let stamp =
                stamp_text(embedded.and_then(|e| e.get(col))).unwrap_or_else(|| change.hlc.clone());
            if at_or_below_delete(&stamp) {
                continue;
            }
            if fence_advanced
                || wins_lww(
                    &stamp,
                    Some(val),
                    col_hlcs.get(col).map(String::as_str),
                    envelope.get(col),
                )
            {
                col_hlcs.insert(col.clone(), stamp);
                col_hlcs.remove(&Utf16::prefixed(UNTRACKED_PREFIX, col));
                envelope.insert(col.clone(), val.clone());
            }
        }

        for (col, val) in change.envelope.iter().filter(|(k, _)| !reserved(k)) {
            if change.changed_cols.contains_key(col) {
                continue;
            }
            if let Some(stamp) = stamp_text(embedded.and_then(|e| e.get(col))) {
                if at_or_below_delete(&stamp) {
                    continue;
                }
                if wins_lww(
                    &stamp,
                    Some(val),
                    col_hlcs.get(col).map(String::as_str),
                    envelope.get(col),
                ) {
                    col_hlcs.insert(col.clone(), stamp);
                    col_hlcs.remove(&Utf16::prefixed(UNTRACKED_PREFIX, col));
                    envelope.insert(col.clone(), val.clone());
                }
                continue;
            }
            if col_hlcs.contains_key(col) || at_or_below_delete(&change.hlc) {
                continue;
            }
            let untracked = Utf16::prefixed(UNTRACKED_PREFIX, col);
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
        if *key != deleted_key && max_live.is_none_or(|m| stamp > m) {
            max_live = Some(stamp);
        }
    }
    let deleted = col_hlcs
        .get(&deleted_key)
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
