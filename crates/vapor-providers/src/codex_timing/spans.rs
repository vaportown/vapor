// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Count time between a tool request and its matching result. Calls can
//! overlap one another and message output. The rest of the turn may include
//! arbitrary waits. Neither the turn nor a gap is a model clock.

use super::{Messages, first_output, identifier};

/// Milliseconds within one completed turn with measured message output.
#[derive(Debug, Clone, Copy)]
pub struct CallTiming {
    pub tool_ms: u64,
    pub overlap_ms: u64,
    pub turn_ms: u64,
}

#[derive(serde::Deserialize)]
struct Edge<'a> {
    timestamp: &'a str,
    #[serde(borrow)]
    payload: Identity<'a>,
}

#[derive(serde::Deserialize)]
struct Identity<'a> {
    call_id: &'a str,
    thread_id: Option<&'a str>,
}

struct Call {
    id: String,
    custom: bool,
    start: u64,
    end: Option<u64>,
}

#[derive(Default)]
pub(super) struct Calls {
    calls: Vec<Call>,
    latest: u64,
}

impl Calls {
    pub(super) fn observe(&mut self, buf: &[u8], source: &str, kind: &str) -> Option<()> {
        // Read just the identity and millisecond timestamp. A result can
        // contain arbitrary text, including more calls quoted as data.
        let edge = serde_json::from_slice::<Edge<'_>>(buf).ok()?;
        let id = edge.payload.call_id;
        let stamp = edge.timestamp;
        if !identifier(id)
            || edge.payload.thread_id.is_some_and(|s| s != source)
            || stamp.len() != 24
            || !stamp.ends_with('Z')
            // The shared date parser also accepts a space and signed
            // integers. A native Codex timestamp uses only these bytes.
            || !stamp.bytes().all(|b| b.is_ascii_digit() || b"-:TZ.".contains(&b))
            || stamp.as_bytes()[19] != b'.'
        {
            return None;
        }
        let at = crate::antigravity::parse_rfc3339_to_unix_secs(stamp)?
            .checked_mul(1000)?
            .checked_add(stamp.get(20..23)?.parse().ok()?)?;
        if at < self.latest {
            return None;
        }
        self.latest = at;
        let custom = kind.starts_with("custom_");
        if kind.ends_with("_output") {
            let call = self.calls.iter_mut().find(|c| c.id == id)?;
            if custom != call.custom || call.end.is_some() || call.start >= at {
                return None;
            }
            call.end = Some(at);
        } else {
            if self.calls.len() >= 64 || self.calls.iter().any(|c| c.id == id) {
                return None;
            }
            self.calls.push(Call {
                id: id.to_owned(),
                custom,
                start: at,
                end: None,
            });
        }
        Some(())
    }

    // spec[ref health.intervals.active-union] spec[impl health.session.work]
    pub(super) fn finish(
        self,
        messages: &Messages,
        start: u64,
        end: u64,
        duration: u64,
    ) -> Option<CallTiming> {
        let first = self.calls.first()?.start.min(messages.first);
        let last = self.latest.max(messages.last);
        let (earliest, latest) = first_output(start, end, duration, 0)?;
        if earliest.max(last.saturating_sub(duration)) > latest.min(first) {
            return None;
        }
        // Starts are ordered. Only the part past the previous union can
        // add time. Message intervals are already checked for disjointness.
        let (mut through, mut tool_ms, mut overlap_ms) = (0, 0, 0);
        for call in self.calls {
            let from = call.start.max(through);
            let to = call.end?;
            if to > from {
                tool_ms += to - from;
                for &(_, a, b) in &messages.spans {
                    overlap_ms += to.min(b).saturating_sub(from.max(a));
                }
                through = to;
            }
        }
        Some(CallTiming {
            tool_ms,
            overlap_ms,
            turn_ms: duration,
        })
    }
}
