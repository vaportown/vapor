// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The event envelope: one JSON object per event, the same for every type.
//!
//! Decoding ignores fields it does not know, so a later daemon can add fields
//! without breaking an older reader. Every field it does know is checked: a type
//! name, a subject, a time, or a trust mark in the wrong form is refused.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// The largest `data` object the log accepts, in bytes of compact JSON.
pub const MAX_DATA_BYTES: usize = 16 * 1024;

/// The latest time the envelope can carry: 9999-12-31T23:59:59.999Z.
pub const MAX_TIME_MS: u64 = 253_402_300_799_999;

/// How an event reached the log. The daemon sets it from the ingress path; a
/// sender never chooses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// The daemon observed it, or Vapor's own wrapper reported it with its wrapper token.
    Internal,
    /// An agent or a plugin said so.
    Declared,
    /// A classifier inferred it.
    Detected,
    /// It came from outside the machine.
    External,
    /// It came through `POST /v1/events/emit`, which any local program can call.
    Legacy,
}

impl Trust {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Internal => "internal",
            Self::Declared => "declared",
            Self::Detected => "detected",
            Self::External => "external",
            Self::Legacy => "legacy",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "internal" => Self::Internal,
            "declared" => Self::Declared,
            "detected" => Self::Detected,
            "external" => Self::External,
            "legacy" => Self::Legacy,
            _ => return None,
        })
    }
}

/// Whether an event is a fact kept for the retention period, or a state report
/// whose latest value per subject is what matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Fact,
    State,
}

impl Class {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::State => "state",
        }
    }
}

/// A dotted event type name such as `session.ended`.
///
/// Two to eight segments. Each segment holds lowercase ASCII letters, digits,
/// `_`, and `-`, and is not empty. At most 128 bytes in all.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventType(String);

impl EventType {
    pub fn parse(value: &str) -> Result<Self, String> {
        let segments: Vec<&str> = value.split('.').collect();
        let valid = value.len() <= 128
            && (2..=8).contains(&segments.len())
            && segments.iter().all(|segment| {
                !segment.is_empty()
                    && segment.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                    })
            });
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(format!("invalid event type {value:?}"))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EventType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&self.0)
    }
}

impl Serialize for EventType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EventType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(D::Error::custom)
    }
}

/// What an event is about, written `<kind>/<id>`.
///
/// `kind` is lowercase ASCII letters, digits, and `-`, at most 32 bytes. `id` is
/// one to 256 bytes with no whitespace or control characters; it may itself hold
/// `/`, so the first `/` separates the two.
// spec[impl event.envelope.subject]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subject {
    kind: String,
    id: String,
}

impl Subject {
    pub fn new(kind: &str, id: &str) -> Result<Self, String> {
        let kind_ok = !kind.is_empty()
            && kind.len() <= 32
            && kind
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let id_ok = !id.is_empty()
            && id.len() <= 256
            && !id.chars().any(|c| c.is_whitespace() || c.is_control());
        if kind_ok && id_ok {
            Ok(Self {
                kind: kind.to_owned(),
                id: id.to_owned(),
            })
        } else {
            Err(format!("invalid subject {kind:?}/{id:?}"))
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        let (kind, id) = value
            .split_once('/')
            .ok_or_else(|| format!("subject {value:?} is not written <kind>/<id>"))?;
        Self::new(kind, id)
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(&format!("{}/{}", self.kind, self.id))
    }
}

impl Serialize for Subject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Subject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(D::Error::custom)
    }
}

/// A UTC time in milliseconds, written `YYYY-MM-DDTHH:MM:SS.mmmZ` on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(u64);

impl Timestamp {
    /// Clamps to [`MAX_TIME_MS`] so any clock reading can be written.
    pub const fn from_millis(ms: u64) -> Self {
        Self(if ms > MAX_TIME_MS { MAX_TIME_MS } else { ms })
    }

    pub const fn from_secs(secs: u64) -> Self {
        Self::from_millis(secs.saturating_mul(1000))
    }

    pub const fn millis(self) -> u64 {
        self.0
    }

    /// Reads exactly the form [`Timestamp`] writes, and nothing else.
    pub fn parse(value: &str) -> Result<Self, String> {
        let bad = || format!("invalid time {value:?}: use YYYY-MM-DDTHH:MM:SS.mmmZ");
        let b = value.as_bytes();
        if b.len() != 24
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b'T'
            || b[13] != b':'
            || b[16] != b':'
            || b[19] != b'.'
            || b[23] != b'Z'
        {
            return Err(bad());
        }
        let num = |range: std::ops::Range<usize>| -> Result<u64, String> {
            let part = &b[range];
            if part.iter().all(u8::is_ascii_digit) {
                Ok(part
                    .iter()
                    .fold(0u64, |acc, d| acc * 10 + u64::from(d - b'0')))
            } else {
                Err(bad())
            }
        };
        let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
        let (hour, minute, second, milli) =
            (num(11..13)?, num(14..16)?, num(17..19)?, num(20..23)?);
        if year < 1970
            || !(1..=12).contains(&month)
            || day == 0
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
        {
            return Err(bad());
        }
        let days = days_from_civil(year, month, day);
        Ok(Self(
            ((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000 + milli,
        ))
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = self.0;
        let days = ms / 86_400_000;
        let rem = ms % 86_400_000;
        let (year, month, day) = civil_from_days(days);
        write!(
            f,
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
            rem / 3_600_000,
            rem / 60_000 % 60,
            rem / 1000 % 60,
            rem % 1000
        )
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(D::Error::custom)
    }
}

fn is_leap(year: u64) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u64, month: u64) -> u64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 31,
    }
}

// Days since 1970-01-01 for a proleptic Gregorian date in 1970..=9999.
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

/// Indexed references from an event to the records it concerns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// One recorded event, as the log stores and serves it.
// spec[impl event.log.single]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Position in this host's log, assigned at append and strictly increasing.
    pub seq: u64,
    /// Identity inside `source`. `(source, id)` is unique.
    pub id: String,
    pub source: String,
    #[serde(rename = "type")]
    pub event_type: EventType,
    /// When it happened.
    pub time: Timestamp,
    /// When this host recorded it.
    pub received: Timestamp,
    pub host: String,
    pub subject: Subject,
    #[serde(default)]
    pub refs: Refs,
    #[serde(default)]
    pub cause: Option<u64>,
    #[serde(default)]
    pub depth: u32,
    pub trust: Trust,
    #[serde(default)]
    pub verified: Option<String>,
    #[serde(default = "empty_object", deserialize_with = "object")]
    pub data: serde_json::Value,
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

fn object<'de, D: Deserializer<'de>>(deserializer: D) -> Result<serde_json::Value, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(D::Error::custom("event data must be a JSON object"))
    }
}

impl Event {
    /// Decodes one envelope, refusing known fields in the wrong form.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes).map_err(|e| format!("invalid event: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn times_round_trip_at_the_edges() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (1_765_000_120_120, "2025-12-06T05:48:40.120Z"),
            (MAX_TIME_MS, "9999-12-31T23:59:59.999Z"),
        ] {
            let ts = Timestamp::from_millis(ms);
            assert_eq!(ts.to_string(), text);
            assert_eq!(Timestamp::parse(text), Ok(ts));
        }
        assert_eq!(Timestamp::from_millis(u64::MAX).millis(), MAX_TIME_MS);
        for bad in [
            "2025-02-29T00:00:00.000Z",
            "2025-12-06T05:48:40Z",
            "2025-12-06T24:00:00.000Z",
            "2025-12-06 05:48:40.120Z",
            "1969-12-31T23:59:59.999Z",
            "+025-12-06T05:48:40.120Z",
        ] {
            assert!(Timestamp::parse(bad).is_err(), "{bad} must be refused");
        }
    }

    // spec[verify event.envelope.subject]
    #[test]
    fn subjects_are_written_kind_slash_id() {
        let subject = Subject::parse("harness/claude:work").unwrap();
        assert_eq!((subject.kind(), subject.id()), ("harness", "claude:work"));
        assert_eq!(subject.to_string(), "harness/claude:work");
        assert_eq!(
            Subject::parse("post/a/b").unwrap().id(),
            "a/b",
            "the first slash separates kind from id"
        );
        for bad in [
            "session",
            "/x",
            "Session/x",
            "session/",
            "session/a b",
            "a_b/x",
        ] {
            assert!(Subject::parse(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn decoding_ignores_new_fields_and_refuses_bad_known_ones() {
        let good = r#"{"seq":3,"id":"3","source":"daemon","type":"session.ended",
            "time":"2026-12-07T21:04:11.120Z","received":"2026-12-07T21:04:11.131Z",
            "host":"h","subject":"session/7c1e","trust":"internal","data":{},"later":1}"#;
        let event = Event::decode(good.as_bytes()).unwrap();
        assert_eq!(event.seq, 3);
        assert_eq!(event.refs, Refs::default());
        for (from, to) in [
            (r#""type":"session.ended""#, r#""type":"Session.Ended""#),
            (r#""subject":"session/7c1e""#, r#""subject":"7c1e""#),
            (r#""trust":"internal""#, r#""trust":"root""#),
            (r#""data":{}"#, r#""data":[]"#),
            (
                r#""time":"2026-12-07T21:04:11.120Z""#,
                r#""time":"2026-12-07T21:04:11Z""#,
            ),
        ] {
            let bad = good.replace(from, to);
            assert!(
                Event::decode(bad.as_bytes()).is_err(),
                "{to} must be refused"
            );
        }
    }

    fn arb_event() -> impl Strategy<Value = Event> {
        (
            any::<u64>(),
            "[a-z0-9]{1,12}",
            prop::sample::select(vec!["daemon", "clock", "session/a1"]),
            "[a-z][a-z0-9_-]{0,8}(\\.[a-z0-9_-]{1,8}){1,3}",
            0..=MAX_TIME_MS,
            0..=MAX_TIME_MS,
            "[a-z][a-z0-9-]{0,10}",
            "[!-~]{1,40}",
            prop::option::of(any::<u64>()),
            any::<u32>(),
            prop::sample::select(vec![
                Trust::Internal,
                Trust::Declared,
                Trust::Detected,
                Trust::External,
                Trust::Legacy,
            ]),
            prop::collection::btree_map("[a-z_]{1,8}", any::<i64>(), 0..4),
        )
            .prop_map(
                |(seq, id, source, ty, time, received, kind, sid, cause, depth, trust, data)| {
                    Event {
                        seq,
                        id,
                        source: source.to_owned(),
                        event_type: EventType::parse(&ty).unwrap(),
                        time: Timestamp::from_millis(time),
                        received: Timestamp::from_millis(received),
                        host: "h_41aa".into(),
                        subject: Subject::new(&kind, &sid).unwrap(),
                        refs: Refs {
                            session: Some(sid.clone()),
                            ..Refs::default()
                        },
                        cause,
                        depth,
                        trust,
                        verified: None,
                        data: serde_json::to_value(data).unwrap(),
                    }
                },
            )
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn envelopes_round_trip(event in arb_event()) {
            let bytes = serde_json::to_vec(&event).unwrap();
            prop_assert_eq!(Event::decode(&bytes).unwrap(), event);
        }

        #[test]
        fn times_round_trip(ms in 0..=MAX_TIME_MS) {
            let ts = Timestamp::from_millis(ms);
            prop_assert_eq!(Timestamp::parse(&ts.to_string()).unwrap(), ts);
        }

        // The decoder never panics on arbitrary input, and anything it accepts
        // encodes back to an envelope it accepts again unchanged.
        #[test]
        fn decoder_is_total_and_stable(bytes in prop::collection::vec(any::<u8>(), 0..256)) {
            if let Ok(event) = Event::decode(&bytes) {
                let again = serde_json::to_vec(&event).unwrap();
                prop_assert_eq!(Event::decode(&again).unwrap(), event);
            }
        }

        #[test]
        fn type_and_subject_parsers_are_total(text in "\\PC{0,64}") {
            if let Ok(ty) = EventType::parse(&text) {
                prop_assert_eq!(ty.as_str(), text.as_str());
            }
            if let Ok(subject) = Subject::parse(&text) {
                prop_assert_eq!(subject.to_string(), text.as_str());
            }
            let _ = Timestamp::parse(&text);
        }
    }
}
