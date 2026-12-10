// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The query string of `GET /v2/events` and `GET /v2/events/stream`.
//!
//! The parser is strict: an unknown or repeated key, a malformed number, a bad
//! percent escape, or a value out of range is refused, never ignored.

use crate::MAX_PAGE;
use crate::envelope::{EventType, Subject};

/// The default number of events in one page.
pub const DEFAULT_LIMIT: usize = 100;

/// The longest a page request may wait for a new event, in seconds.
pub const MAX_WAIT_SECS: u64 = 25;

/// What a reader asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageQuery {
    /// Events after this position.
    pub after: u64,
    pub limit: usize,
    /// An exact type, or a prefix ending in `.`.
    pub event_type: Option<String>,
    pub subject: Option<String>,
    /// Seconds to wait for a new event when none is ready. Zero answers at once.
    pub wait_secs: u64,
}

impl Default for PageQuery {
    fn default() -> Self {
        Self {
            after: 0,
            limit: DEFAULT_LIMIT,
            event_type: None,
            subject: None,
            wait_secs: 0,
        }
    }
}

/// Whether `value` is an event type, or a prefix of whole segments ending in `.`.
pub fn valid_type_filter(value: &str) -> bool {
    match value.strip_suffix('.') {
        // A prefix names one or more whole segments: `session.` or `harness.lease.`.
        Some(stem) => {
            !stem.is_empty()
                && stem.split('.').all(|segment| {
                    !segment.is_empty()
                        && segment.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                        })
                })
        }
        None => EventType::parse(value).is_ok(),
    }
}

fn percent_decode(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|pair| std::str::from_utf8(pair).ok())
                    .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                    .ok_or("invalid percent escape")?;
                out.push(hex);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "query value is not UTF-8".to_owned())
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b':' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

impl PageQuery {
    /// Parses a raw query string, without the leading `?`.
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let mut query = Self::default();
        let mut seen = std::collections::BTreeSet::new();
        for pair in raw.unwrap_or_default().split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| format!("query parameter {pair:?} has no value"))?;
            if !seen.insert(key) {
                return Err(format!("query parameter {key:?} is repeated"));
            }
            let value = percent_decode(value)?;
            let number = |name: &str| {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(format!("{name} must be a whole number"));
                }
                value
                    .parse::<u64>()
                    .map_err(|_| format!("{name} is out of range"))
            };
            match key {
                "after" => query.after = number("after")?,
                "limit" => {
                    let limit = number("limit")?;
                    if !(1..=MAX_PAGE as u64).contains(&limit) {
                        return Err(format!("limit must be 1 to {MAX_PAGE}"));
                    }
                    query.limit = limit as usize;
                }
                "wait" => {
                    let wait = number("wait")?;
                    if wait > MAX_WAIT_SECS {
                        return Err(format!("wait must be 0 to {MAX_WAIT_SECS} seconds"));
                    }
                    query.wait_secs = wait;
                }
                "type" => {
                    if !valid_type_filter(&value) {
                        return Err(format!(
                            "type {value:?} is not an event type or a prefix ending in ."
                        ));
                    }
                    query.event_type = Some(value);
                }
                "subject" => {
                    Subject::parse(&value)?;
                    query.subject = Some(value);
                }
                other => return Err(format!("unknown query parameter {other:?}")),
            }
        }
        Ok(query)
    }

    /// Writes the query string that [`PageQuery::parse`] reads back unchanged.
    pub fn to_query(&self) -> String {
        let mut parts = vec![format!("after={}", self.after)];
        if self.limit != DEFAULT_LIMIT {
            parts.push(format!("limit={}", self.limit));
        }
        if let Some(event_type) = &self.event_type {
            parts.push(format!("type={}", percent_encode(event_type)));
        }
        if let Some(subject) = &self.subject {
            parts.push(format!("subject={}", percent_encode(subject)));
        }
        if self.wait_secs > 0 {
            parts.push(format!("wait={}", self.wait_secs));
        }
        parts.join("&")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn reads_every_parameter_and_refuses_what_it_does_not_know() {
        let query = PageQuery::parse(Some(
            "after=41&limit=2&type=harness.&subject=harness%2Fclaude%3Awork&wait=5",
        ))
        .unwrap();
        assert_eq!(
            query,
            PageQuery {
                after: 41,
                limit: 2,
                event_type: Some("harness.".into()),
                subject: Some("harness/claude:work".into()),
                wait_secs: 5,
            }
        );
        assert_eq!(PageQuery::parse(None).unwrap(), PageQuery::default());
        for bad in [
            "after=-1",
            "after=1&after=2",
            "limit=0",
            "limit=501",
            "wait=26",
            "type=Session",
            "type=.",
            "type=session..",
            "subject=session",
            "after",
            "cursor=3",
            "subject=%zz",
            "after=99999999999999999999",
        ] {
            assert!(
                PageQuery::parse(Some(bad)).is_err(),
                "{bad} must be refused"
            );
        }
    }

    fn arb_query() -> impl Strategy<Value = PageQuery> {
        (
            any::<u64>(),
            1..=MAX_PAGE,
            prop::option::of(prop_oneof![
                "[a-z]{1,6}\\.[a-z_]{1,6}",
                "[a-z]{1,6}\\.",
                "[a-z]{1,6}\\.[a-z]{1,4}\\.",
            ]),
            prop::option::of("[a-z]{1,8}/[!-~]{1,24}"),
            0..=MAX_WAIT_SECS,
        )
            .prop_map(|(after, limit, event_type, subject, wait_secs)| PageQuery {
                after,
                limit,
                event_type,
                subject,
                wait_secs,
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn queries_round_trip(query in arb_query()) {
            prop_assert_eq!(PageQuery::parse(Some(&query.to_query())).unwrap(), query);
        }

        #[test]
        fn the_parser_is_total(raw in "\\PC{0,80}") {
            let _ = PageQuery::parse(Some(&raw));
        }
    }
}
