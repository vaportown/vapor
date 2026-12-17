// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Native client timing facts only. A turn covers model work, input tools,
//! and waits, so its duration is never a token-generation interval.

mod spans;
pub use spans::CallTiming;
use std::io::{self, Read, Seek};

const MAX_BYTES: u64 = 1024 * 1024;
const MAX_TURNS: usize = 64;

/// Duration and matching token counts for assistant messages in one completed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageOutput {
    pub tokens: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug)]
pub struct TurnTiming {
    /// At least one attributed response. Codex can run several reviews in one
    /// turn and does not include the decision in response metadata.
    pub codex_review: bool,
    pub output: Option<MessageOutput>,
    pub clock: Option<CallTiming>,
    pub turn: String,
    pub model: Option<String>,
    pub version: Option<String>,
    pub first_token_ms: Option<u64>,
    /// Unix milliseconds. Only the first uninterrupted turn can belong
    /// to the prompt that launched a fresh client.
    pub first_output_window: Option<(u64, u64)>,
}

#[derive(Default)]
pub struct CodexTiming {
    offset: u64,
    turn: Option<OpenTurn>,
    seen_turn: bool,
}

struct OpenTurn {
    id: String,
    codex_review: bool,
    started: u64,
    first: bool,
    model: Option<String>,
    ambiguous_model: bool,
    messages: Option<Messages>,
    calls: Option<spans::Calls>,
}

// spec[impl health.sample.evidence] spec[impl health.measurement.content]
// The Codex rollout policy keeps RawResponseCompleted with Guardian
// attribution. GuardianAssessment is transient. Neither tool text nor a
// successful command establishes a native decision.
#[derive(serde::Deserialize)]
struct ReviewerResponse<'a> {
    #[serde(borrow)]
    payload: ReviewerPayload<'a>,
}

#[derive(serde::Deserialize)]
struct ReviewerPayload<'a> {
    response_id: &'a str,
    #[serde(borrow)]
    guardian: Attribution<'a>,
}

#[derive(serde::Deserialize)]
struct Attribution<'a> {
    parent_turn_id: &'a str,
    model: &'a str,
}

/// Only the completion event pairs a message's native content-token count
/// with its own endpoints. A cumulative token_count can include other work.
#[derive(serde::Deserialize)]
struct Completion<'a> {
    #[serde(borrow)]
    payload: CompletedItem<'a>,
}

#[derive(serde::Deserialize)]
struct CompletedItem<'a> {
    thread_id: Option<&'a str>,
    content_token_count: Option<u64>,
    started_at_ms: Option<u64>,
    completed_at_ms: Option<u64>,
    #[serde(borrow)]
    item: Item<'a>,
}

#[derive(serde::Deserialize)]
struct Item<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    id: Option<&'a str>,
}

#[derive(Default)]
struct Messages {
    spans: Vec<(String, u64, u64)>,
    first: u64,
    last: u64,
    tokens: u64,
    elapsed: u64,
}

impl Messages {
    fn observe(&mut self, buf: &[u8], source: &str) -> Option<()> {
        let event = serde_json::from_slice::<Completion<'_>>(buf).ok()?.payload;
        if event.item.kind != "AgentMessage" {
            return Some(());
        }
        let id = event.item.id.filter(|id| identifier(id))?;
        let tokens = event
            .content_token_count
            .filter(|&n| n > 0 && u32::try_from(n).is_ok())?;
        let start = event.started_at_ms?;
        let end = event.completed_at_ms?;
        if event.thread_id != Some(source)
            || end <= start
            || start < self.last
            || self.spans.len() >= 64
            || self.spans.iter().any(|(seen, _, _)| seen == id)
        {
            return None;
        }
        if self.spans.is_empty() {
            self.first = start;
        }
        self.spans.push((id.to_owned(), start, end));
        self.last = end;
        self.tokens = self.tokens.checked_add(tokens)?;
        self.elapsed = self.elapsed.checked_add(end - start)?;
        Some(())
    }

    fn finish(&self, start: u64, end: u64, duration: u64) -> Option<MessageOutput> {
        if self.spans.is_empty() {
            return None;
        }
        // The two wall-clock seconds and native duration must permit one
        // start point containing every measured item, including gaps.
        let (earliest, latest) = first_output(start, end, duration, 0)?;
        if earliest.max(self.last.saturating_sub(duration)) > latest.min(self.first) {
            return None;
        }
        Some(MessageOutput {
            tokens: self.tokens,
            elapsed_ms: self.elapsed,
        })
    }
}

pub(crate) fn identifier(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_+:".contains(&c))
}

#[derive(serde::Deserialize)]
struct Row<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    #[serde(borrow)]
    payload: Payload<'a>,
}

#[derive(serde::Deserialize)]
struct Payload<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    turn_id: Option<&'a str>,
    started_at: Option<u64>,
    completed_at: Option<u64>,
    duration_ms: Option<u64>,
    time_to_first_token_ms: Option<u64>,
    model: Option<&'a str>,
    error: Option<serde::de::IgnoredAny>,
}

impl CodexTiming {
    /// Read only a bounded tail from the unique active rollout. Hold no line
    /// buffers between polls. Drop continuity across a truncation or large
    /// backlog, and leave a half-written final record for the next sample.
    // spec[impl health.sample.evidence]
    // spec[impl health.measurement.content]
    pub fn sample(
        &mut self,
        input: &mut (impl Read + Seek),
        source: &str,
        cwd: &str,
        since: u64,
        now: u64,
    ) -> io::Result<Vec<TurnTiming>> {
        use std::io::{BufRead, BufReader, SeekFrom};
        let end = input.seek(SeekFrom::End(0))?;
        if end == self.offset {
            return Ok(Vec::new());
        }
        input.rewind()?;
        let mut header = Vec::new();
        // Rewinding can race the first write. Bound the header to the same
        // snapshot as the records so start can never move beyond end.
        BufReader::new(input.take(end.min(512 * 1024))).read_until(b'\n', &mut header)?;
        let meta = serde_json::from_slice::<serde_json::Value>(&header)
            .ok()
            .filter(|v| {
                header.last() == Some(&b'\n')
                    && crate::conversation::primary_codex_source(v, cwd)
                    && v["payload"]["id"] == source
                    && v["payload"]["model_provider"] == "openai"
            });
        let Some(meta) = meta else {
            // A half-written first header is not a gap. A replaced or
            // malformed one can no longer prove that this is a new chat.
            self.seen_turn |= self.offset != 0 || header.last() == Some(&b'\n');
            self.offset = 0;
            self.turn = None;
            return Ok(Vec::new());
        };
        let version = meta["payload"]["cli_version"]
            .as_str()
            .filter(|s| identifier(s) && s.as_bytes().first().is_some_and(u8::is_ascii_digit));
        let mut start = self.offset;
        if start < header.len() as u64 || end < start {
            self.seen_turn |= start != 0;
            start = header.len() as u64;
            self.turn = None;
        }
        if end - start > MAX_BYTES {
            self.turn = None;
            self.seen_turn = true;
            start = end - MAX_BYTES;
            // Include the previous byte to recognize a record boundary.
            input.seek(SeekFrom::Start(start - 1))?;
            let skipped = BufReader::new(input.take(MAX_BYTES + 1)).skip_until(b'\n')?;
            start = (start - 1 + skipped as u64).min(end);
            if start == end {
                // No full line. Keep looking for a newline before trusting
                // any suffix the writer appends to this oversized record.
                self.offset = 0;
                return Ok(Vec::new());
            }
        }
        input.seek(SeekFrom::Start(start))?;
        let mut lines = BufReader::new(input.take(end - start));
        let mut out = Vec::new();
        let mut buf = Vec::new();
        while out.len() < MAX_TURNS {
            buf.clear();
            let n = lines.read_until(b'\n', &mut buf)?;
            if n == 0 || buf.last() != Some(&b'\n') {
                break;
            }
            start += n as u64;
            if let Some(mut timing) = self.line(&buf, source, since, now) {
                timing.version = version.map(str::to_owned);
                out.push(timing);
            }
        }
        self.offset = start;
        Ok(out)
    }

    fn line(&mut self, buf: &[u8], source: &str, since: u64, now: u64) -> Option<TurnTiming> {
        // Deserialize just the known metadata. Text, command bodies and
        // response payloads never become fields in the retained state.
        let Ok(row) = serde_json::from_slice::<Row<'_>>(buf) else {
            self.seen_turn = true;
            self.turn = None;
            return None;
        };
        let p = row.payload;
        // Codex call edges normally omit the turn ID. A conflicting turn
        // anywhere in the stream breaks that implicit association.
        if let Some(turn) = &mut self.turn
            && p.turn_id.is_some_and(|id| id != turn.id)
        {
            turn.calls = None;
        }
        match (row.kind, p.kind) {
            ("event_msg", Some("task_started" | "turn_started")) => {
                self.turn = None;
                let first = !std::mem::replace(&mut self.seen_turn, true);
                let id = p.turn_id.filter(|id| identifier(id))?;
                let started = p.started_at.filter(|at| (since..=now).contains(at))?;
                self.turn = Some(OpenTurn {
                    id: id.into(),
                    codex_review: false,
                    started,
                    first,
                    model: None,
                    ambiguous_model: false,
                    messages: Some(Messages::default()),
                    calls: Some(spans::Calls::default()),
                });
            }
            (
                "response_item",
                Some(
                    kind @ ("function_call"
                    | "function_call_output"
                    | "custom_tool_call"
                    | "custom_tool_call_output"
                    | "web_search_call"),
                ),
            ) => {
                if let Some(turn) = &mut self.turn
                    && let Some(calls) = &mut turn.calls
                    && (turn.model.is_none()
                        || p.model.is_some() && p.model != turn.model.as_deref()
                        || kind == "web_search_call"
                        || calls.observe(buf, source, kind).is_none())
                {
                    turn.calls = None;
                }
            }
            ("event_msg", Some("raw_response_completed")) => {
                if let Some(turn) = self.turn.as_mut()
                    && !turn.codex_review
                    && p.turn_id.is_none_or(|id| id == turn.id)
                    && let Ok(ReviewerResponse { payload }) = serde_json::from_slice(buf)
                    && payload.guardian.parent_turn_id == turn.id
                    && identifier(payload.response_id)
                    && identifier(payload.guardian.model)
                {
                    turn.codex_review = true;
                }
            }
            ("event_msg", Some("item_completed")) => {
                self.seen_turn = true;
                if let Some(turn) = self.turn.as_mut()
                    && p.turn_id == Some(&turn.id)
                    && let Some(messages) = turn.messages.as_mut()
                    && messages.observe(buf, source).is_none()
                {
                    // Drop coverage for this rate, preserving the independent
                    // turn time reported by the client.
                    turn.messages = None;
                }
            }
            ("turn_context", _) => {
                self.seen_turn = true;
                if let Some(active) = self.turn.as_mut()
                    && p.turn_id == Some(&active.id)
                    && !active.ambiguous_model
                {
                    // A later context cannot relabel the output that came
                    // before it. Keep only the independent turn clock if
                    // the model changes, even if it changes back.
                    let reported = p.model.filter(|s| identifier(s));
                    if reported.is_none()
                        || active.model.is_some() && active.model.as_deref() != reported
                    {
                        active.ambiguous_model = true;
                        active.model = None;
                        active.messages = None;
                    } else if active.model.is_none() {
                        active.model = reported.map(str::to_owned);
                    }
                }
            }
            ("event_msg", Some("turn_aborted" | "task_aborted" | "error"))
            | ("session_meta", _) => {
                self.seen_turn = true;
                self.turn = None;
            }
            ("event_msg", Some("turn_complete" | "task_complete")) => {
                self.seen_turn = true;
                let active = self.turn.take()?;
                if p.error.is_some()
                    || p.turn_id != Some(active.id.as_str())
                    || p.started_at != Some(active.started)
                {
                    return None;
                }
                let end = p.completed_at.filter(|at| *at <= now)?;
                let span = end.checked_sub(active.started)?.checked_mul(1000)?;
                let duration = p.duration_ms?;
                // Codex reports wall endpoints in whole seconds, and native
                // monotonic durations in milliseconds.
                if span.abs_diff(duration) >= 1000 {
                    return None;
                }
                let output = active
                    .messages
                    .as_ref()
                    .and_then(|m| m.finish(active.started, end, duration));
                let clock = output.and_then(|_| {
                    active
                        .calls?
                        .finish(active.messages.as_ref()?, active.started, end, duration)
                });
                let first_token_ms = p.time_to_first_token_ms.filter(|n| *n <= duration);
                if first_token_ms.is_none() && output.is_none() && !active.codex_review {
                    return None;
                }
                return Some(TurnTiming {
                    codex_review: active.codex_review,
                    output,
                    clock,
                    turn: active.id,
                    model: active.model,
                    version: None,
                    first_token_ms,
                    first_output_window: if active.first {
                        first_token_ms
                            .and_then(|token| first_output(active.started, end, duration, token))
                    } else {
                        None
                    },
                });
            }
            _ => {}
        }
        None
    }
}

/// Intersect the two start windows implied by whole-second wall clocks
/// and the native duration. Do not manufacture a subsecond point estimate.
fn first_output(start: u64, end: u64, duration: u64, token: u64) -> Option<(u64, u64)> {
    let start = start.checked_mul(1000)?;
    let end = end.checked_mul(1000)?;
    let lower = start.max(end.saturating_sub(duration));
    let upper = start
        .checked_add(999)?
        .min(end.checked_add(999)?.checked_sub(duration)?);
    if lower > upper {
        return None;
    }
    Some((lower.checked_add(token)?, upper.checked_add(token)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::Cursor;

    const HEADER: &str = r#"{"type":"session_meta","payload":{"id":"one","model_provider":"openai","source":"cli","cli_version":"0.133.1","cwd":"/work"}}
"#;
    const BEGIN: &str = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":10}}
{"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-6.3-astra"}}
"#;
    const END: &str = r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","started_at":10,"completed_at":13,"duration_ms":3050,"time_to_first_token_ms":213,"last_agent_message":"excluded","error":null}}
"#;
    fn read(c: &mut CodexTiming, text: &str) -> Vec<TurnTiming> {
        c.sample(&mut Cursor::new(text.as_bytes()), "one", "/work", 10, 20)
            .unwrap()
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn a_rollout_that_grows_during_rewind_waits_for_the_next_sample() {
        use std::io::SeekFrom;
        struct Growing(Cursor<Vec<u8>>);
        impl Seek for Growing {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                if pos == SeekFrom::Start(0) && self.0.get_ref().len() == 1 {
                    self.0.get_mut().extend_from_slice(&HEADER.as_bytes()[1..]);
                    self.0.get_mut().extend_from_slice(BEGIN.as_bytes());
                    self.0.get_mut().extend_from_slice(END.as_bytes());
                }
                self.0.seek(pos)
            }
        }
        impl Read for Growing {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0.read(buf)
            }
        }
        let mut input = Growing(Cursor::new(vec![HEADER.as_bytes()[0]]));
        let mut reader = CodexTiming::default();
        let mut sample = || reader.sample(&mut input, "one", "/work", 10, 20).unwrap();
        assert!(sample().is_empty());
        let complete = sample();
        assert_eq!(complete.len(), 1);
        assert!(complete[0].first_output_window.is_some());
        assert!(sample().is_empty());
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn consume_complete_lines_once_and_preserve_the_native_endpoint() {
        let mut cursor = CodexTiming::default();
        let mut text = format!("{HEADER}{BEGIN}{}", END.trim_end());
        assert!(read(&mut cursor, &text).is_empty());
        text.push('\n');
        let got = read(&mut cursor, &text);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].first_token_ms, Some(213));
        assert_eq!(got[0].turn, "t1");
        assert_eq!(got[0].model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(got[0].version.as_deref(), Some("0.133.1"));
        assert!(read(&mut cursor, &text).is_empty());
        assert!(!format!("{got:?}").contains("excluded"));
    }

    #[test]
    fn reject_crossed_sources_other_turns_private_work_errors_and_bad_clocks() {
        let text = format!("{HEADER}{BEGIN}{END}");
        for bad in [
            text.replace("one", "two"),
            text.replace("openai", "other"),
            text.replace("/work", "/tmp"),
            text.replace("\"cli\"", "{\"subagent\":\"other\"}"),
            text.replace("\"error\":null", "\"error\":{\"message\":\"excluded\"}"),
            text.replace("213", "4050"),
            text.replace("3050", "2"),
            text.replace("213", "-1"),
            text.replace(":13,", ":21,"),
            text.replace("time_to_first_token_ms", "duration"),
            text.replace("\"started_at\":10", "\"started_at\":9"),
            format!("{HEADER}{BEGIN}{}", END.replace("t1", "t2")),
            format!(
                "{HEADER}{BEGIN}{}",
                END.replace("task_complete", "turn_aborted")
            ),
            format!(
                "{HEADER}{BEGIN}{}\n{END}",
                r#"{"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1"}}"#
            ),
            format!("{HEADER}{END}"),
            format!("{HEADER}{BEGIN}garbage\n{END}"),
        ] {
            assert!(read(&mut CodexTiming::default(), &bad).is_empty());
        }
    }

    // spec[verify health.measurement.content] spec[verify health.sample.evidence]
    #[test]
    fn only_an_attributed_reviewer_response_in_a_complete_turn_proves_activity() {
        let event = r#"{"type":"event_msg","payload":{"type":"raw_response_completed","response_id":"resp_1","guardian":{"model":"hidden-model","parent_turn_id":"t1","incomplete_error":true},"other":"private response"}}"#;
        let end = END.replace(r#""time_to_first_token_ms":213,"#, "");
        let stream = |event: &str| format!("{HEADER}{BEGIN}{event}\n{end}");
        let mut cursor = CodexTiming::default();
        let input = stream(&format!("{event}\n{event}"));
        let split = input.find("parent_turn_id").unwrap();
        assert!(read(&mut cursor, &input[..split]).is_empty());
        let turns = read(&mut cursor, &input);
        assert_eq!(turns.len(), 1);
        assert!(turns[0].first_token_ms.is_none());
        assert!(read(&mut cursor, &input).is_empty());
        assert!(!format!("{turns:?}").contains("hidden-model"));
        for other in [
            event.replace("t1", "t2"),
            event.replace("event_msg", "response_item"),
            event.replace("raw_response_completed", "guardian_assessment"),
            event.replace("resp_1", ""),
            event.replace("guardian", "unrelated"),
            event.replace("parent_turn_id", "id"),
            event.replace(r#""response_id""#, r#""turn_id":"wrong","response_id""#),
            event.replace(
                r#""parent_turn_id""#,
                r#""parent_turn_id":"t1","parent_turn_id""#,
            ),
        ] {
            assert!(read(&mut CodexTiming::default(), &stream(&other)).is_empty());
        }
    }

    #[test]
    fn never_reuse_a_different_turns_model_or_invent_a_client_version() {
        let text = format!("{HEADER}{BEGIN}{END}")
            .replace("0.133.1", "untrusted text")
            .replace(
                r#""turn_id":"t1","model""#,
                r#""turn_id":"previous","model""#,
            );
        let got = read(&mut CodexTiming::default(), &text);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].model.as_ref(), got[0].version.as_ref()),
            (None, None)
        );
    }

    #[test]
    fn bounded_tail_resumes_at_a_whole_record_and_skips_a_truncated_turn() {
        let huge = "x".repeat(MAX_BYTES as usize + 20);
        let text = format!("{HEADER}{BEGIN}{huge}\n{END}{BEGIN}{END}");
        assert_eq!(read(&mut CodexTiming::default(), &text).len(), 1);
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn bound_first_output_by_both_seconds_without_rounding_to_a_point() {
        let mut reader = CodexTiming::default();
        let first = format!("{HEADER}{BEGIN}{END}");
        let got = read(&mut reader, &first);
        assert_eq!(got[0].first_output_window, Some((10_213, 11_162)));
        let second = format!("{first}{BEGIN}{END}");
        assert_eq!(read(&mut reader, &second)[0].first_output_window, None);
        assert!(read(&mut reader, HEADER).is_empty());
        assert_eq!(read(&mut reader, &first)[0].first_output_window, None);
        let too_late = first.replace("3050", "4000");
        assert!(read(&mut CodexTiming::default(), &too_late).is_empty());
    }

    #[test]
    fn never_link_later_output_after_an_omitted_aborted_or_damaged_turn() {
        for prefix in [
            BEGIN.replace(":10", ":9"),
            END.to_string(),
            BEGIN.to_string(),
            END.replace("task_complete", "turn_aborted"),
            "malformed\n".to_string(),
            format!("{}\n", "x".repeat(MAX_BYTES as usize + 20)),
            "{\"type\":\"turn_context\",\"payload\":{\"turn_id\":\"t0\"}}\n".to_string(),
        ] {
            let got = read(
                &mut CodexTiming::default(),
                &format!("{HEADER}{prefix}{BEGIN}{END}"),
            );
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].first_output_window, None);
        }
    }

    fn message(id: &str, start: u64, end: u64, tokens: u64) -> String {
        let value = serde_json::json!({
            "type":"event_msg",
            "payload":{"type":"item_completed","turn_id":"t1","thread_id":"one",
                "item":{"type":"AgentMessage","id":id,"content":[{"text":"secret body"}]},
                "started_at_ms":start,"completed_at_ms":end,"content_token_count":tokens}
        });
        format!("{value}\n")
    }

    // spec[verify health.inference.throughput]
    #[test]
    fn a_conflicting_model_invalidates_the_rate_without_erasing_turn_latency() {
        let first = message("m1", 10400, 10700, 12);
        let last = message("m2", 12000, 12500, 28);
        let context = BEGIN.split_once('\n').unwrap().1;
        let changed = context.replace("gpt-6.3-astra", "replacement");
        for (extra, stable) in [
            (context.to_owned(), true),
            (changed.clone(), false),
            (format!("{changed}{context}"), false),
        ] {
            let rows = read(
                &mut CodexTiming::default(),
                &format!("{HEADER}{BEGIN}{first}{extra}{last}{END}"),
            );
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].first_token_ms, Some(213));
            assert_eq!(rows[0].model.as_deref(), stable.then_some("gpt-6.3-astra"));
            assert_eq!(rows[0].output.map(|m| m.tokens), stable.then_some(40));
        }
    }

    fn output_for(events: &str) -> Option<MessageOutput> {
        let turns = read(
            &mut CodexTiming::default(),
            &format!("{HEADER}{BEGIN}{events}{END}"),
        );
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].first_token_ms, Some(213));
        assert!(!format!("{turns:?}").contains("secret body"));
        turns[0].output
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn native_message_rate_excludes_tools_and_time_between_items() {
        let mut feed = message("m1", 10400, 10700, 12);
        feed.push_str(
            &message("tool", 10700, 12000, 500).replace("AgentMessage", "CommandExecution"),
        );
        feed.push_str(&message("m2", 12000, 12500, 28));
        assert_eq!(
            output_for(&feed),
            Some(MessageOutput {
                tokens: 40,
                elapsed_ms: 800
            })
        );
        assert_eq!(output_for(""), None);
        let old = END.replace("time_to_first_token_ms", "absent");
        let turns = read(
            &mut CodexTiming::default(),
            &format!("{HEADER}{BEGIN}{feed}{old}"),
        );
        assert_eq!(turns[0].first_token_ms, None);
        assert_eq!(turns[0].first_output_window, None);
        assert_eq!(
            turns[0].output,
            Some(MessageOutput {
                tokens: 40,
                elapsed_ms: 800
            })
        );
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn unpaired_or_incomplete_output_cannot_become_a_generation_rate() {
        let row = message("m1", 10400, 10700, 12);
        for bad in [
            row.replace("AgentMessage", "UserMessage"),
            row.replace("\"t1\"", "\"other\""),
            row.replace("\"one\"", "\"two\""),
            row.replace("content_token_count", "total_tokens"),
            row.replace("completed_at_ms", "missing"),
            message("x", 10400, 10400, 13),
            message("x", 10401, 10400, 13),
            message("x", 10400, 10450, 0),
            message("x", 9999, 10400, 10),
            message("x", 12000, 14000, 20),
            message("x", 10400, 10600, u64::MAX),
            row.clone() + &message("m1", 11000, 12000, 13),
            row.clone() + &message("m2", 10699, 12000, 13),
            row.clone()
                + &message("m2", 10699, 12000, 13).replace("content_token_count", "unknown"),
            row.clone() + &message("m2", 13800, 13900, 13),
            (0..65)
                .map(|n| message(&format!("m{n}"), 10500 + 2 * n, 10501 + 2 * n, 1))
                .collect::<String>(),
        ] {
            assert_eq!(output_for(&bad), None, "{bad}");
        }
    }

    fn tool(kind: &str, id: &str, at: u64) -> String {
        let stamp = format!("1970-01-01T00:00:{:02}.{:03}Z", at / 1000, at % 1000);
        let row = serde_json::json!({
            "timestamp":stamp,"type":"response_item",
            "payload":{"type":kind, "call_id":id,"arguments":"secret body", "output":"secret body"}
        });
        format!("{row}\n")
    }

    fn timing_for(events: &str) -> TurnTiming {
        let mut reader = CodexTiming::default();
        let mut input = format!("{HEADER}{BEGIN}{events}");
        assert!(read(&mut reader, &input).is_empty());
        input.push_str(END);
        let mut out = read(&mut reader, &input);
        assert!(read(&mut reader, &input).is_empty());
        assert_eq!(out.len(), 1);
        let timing = out.pop().unwrap();
        assert_eq!(timing.first_token_ms, Some(213));
        assert_eq!(timing.output.unwrap().elapsed_ms, 800);
        assert!(!format!("{timing:?}").contains("secret"));
        timing
    }

    // spec[ref health.intervals.active-union] spec[verify health.session.work]
    #[test]
    fn merged_calls_and_messages_preserve_overlaps_and_gaps() {
        let a = tool("function_call", "secret-a", 10500);
        let b = tool("custom_tool_call", "secret-b", 10800);
        let first = message("m1", 10400, 10700, 12);
        let c = tool("function_call_output", "secret-a", 11200);
        let d = tool("custom_tool_call_output", "secret-b", 12300);
        let last = message("m2", 12000, 12500, 28);
        let timing = timing_for(&format!("{a}{first}{b}{c}{d}{last}"));
        let window = timing.clock.unwrap();
        assert_eq!(
            (window.tool_ms, window.overlap_ms, window.turn_ms),
            (1800, 500, 3050)
        );
    }

    // spec[verify health.sample.evidence]
    #[test]
    fn unusable_tool_clocks_leave_independent_generation_and_latency_intact() {
        let call = tool("function_call", "a", 10900);
        let done = tool("function_call_output", "a", 11400);
        let pair = format!("{call}{done}");
        let output = message("m1", 10400, 11200, 12);
        for bad in [
            String::new(),
            call.clone(),
            done.clone(),
            format!("{done}{call}"),
            format!("{pair}{pair}"),
            format!("{call}{call}{done}"),
            format!("{pair}{done}"),
            pair.replace("function_call_output", "custom_tool_call_output"),
            pair.replace("10.900Z", "10Z"),
            pair.replace("10.900Z", "oops"),
            pair.replace("T00:00:10.900Z", "T00:+0:10.900Z"),
            pair.replace("\"call_id\":", "\"model\":\"foreign\",\"call_id\":"),
            pair.replace("T00:00:10.900Z", " 00:00:10.900Z"),
            format!(
                r#"{pair}{{"type":"turn_context","payload":{{"turn_id":"foreign","model":"gpt-6.3-astra"}}}}
"#
            ),
            format!(
                r#"{pair}{{"type":"response_item","payload":{{"type":"web_search_call"}}}}
"#
            ),
            pair.replace("11.400Z", "10.899Z"),
            pair.replace("11.400Z", "10.900Z"),
            pair.replace("11.400Z", "13.500Z"),
            pair.replace("10.900Z", "09.850Z"),
            pair.replace("\"call_id\":", "\"thread_id\":\"foreign\",\"call_id\":"),
            pair.replace("\"call_id\":", "\"turn_id\":\"foreign\",\"call_id\":"),
            pair.replace("\"call_id\":\"a\"", "\"call_id\":[]"),
            pair.replace("\"call_id\":\"a\"", "\"call_id\":\"invalid id\""),
            (0..65)
                .map(|n| {
                    let id = n.to_string();
                    tool("function_call", &id, 10900 + 2 * n)
                        + &tool("function_call_output", &id, 10901 + 2 * n)
                })
                .collect(),
        ] {
            assert!(
                timing_for(&format!("{output}{bad}")).clock.is_none(),
                "{bad}"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(36))]

        #[test]
        fn only_the_matching_parent_can_supply_native_review_activity(parent in "[a-z0-9_-]{0,12}", matching in any::<bool>()) {
            let id = if matching { "t1" } else { parent.as_str() };
            let event = serde_json::json!({"type":"event_msg","payload":{"type":"raw_response_completed","response_id":"resp_2","guardian":{"model":"reviewer","parent_turn_id":id}}});
            let text = format!("{HEADER}{BEGIN}{event}\n{END}");
            let got=read(&mut CodexTiming::default(), &text);
            prop_assert_eq!(got[0].codex_review, id=="t1");
        }
        #[test]
        fn call_overlap_counts_each_millisecond_once(
            calls in prop::collection::vec((0_u64..1200,1_u64..250), 1..12),
        ) {
            let mut rows = vec![];
            let mut active = [false; 1450];
            for (id, (start, duration)) in calls.into_iter().enumerate() {
                let end = start + duration;
                active[start as usize..end as usize].fill(true);
                rows.push((start, tool("function_call", &id.to_string(), start+10000)));
                rows.push((end, tool("function_call_output", &id.to_string(), end+10000)));
            }
            rows.sort_unstable();
            let mut text = rows.into_iter().map(|(_, line)| line).collect::<String>();
            text.push_str(&message("m1", 10200, 11000, 12));
            let clock = timing_for(&text).clock.unwrap();
            prop_assert_eq!(clock.tool_ms, active.iter().filter(|&&v| v).count() as u64);
            prop_assert_eq!(clock.overlap_ms, active[200..1000].iter().filter(|&&v| v).count() as u64);
        }

        #[test]
        fn the_windows_contain_the_original_instant(start in 0..10_000_000_u64, wait in 0..30_000_u64, tail in 0..300_000_u64) {
            let duration=wait+tail;
            let (lo,hi)=first_output(start/1000,(start+duration)/1000,duration,wait).unwrap();
            prop_assert!(lo<=start+wait && start+wait<=hi);
            prop_assert!(hi-lo<1000);
        }

        #[test]
        fn arbitrary_bytes_never_produce_an_unbounded_or_partial_timing(bytes in prop::collection::vec(any::<u8>(),0..2048)) {
            let mut row=HEADER.as_bytes().to_vec();
            row.extend_from_slice(&bytes);
            let input=&mut Cursor::new(&row);
            let got=CodexTiming::default().sample(input,"one","/work",10,20).unwrap();
            prop_assert!(got.len()<=MAX_TURNS);
            prop_assert!(got.iter().all(|t|t.first_token_ms.is_none_or(|n|n<=11_000)));
        }
    }
}
