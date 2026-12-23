// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Select the history of a local Vapor record using the identity its caller observed.

mod media;
pub use media::{
    AttachmentQuery, AttachmentRef, AttachmentReport, MAX_ATTACHMENT_BYTES, MAX_ORIGINAL_BYTES,
    ORIGINAL_FEATURE, TurnQuery, TurnReport,
};
use serde::{Deserialize, Serialize};

/// A summary route must also advertise the selected level for its release.
pub const SUMMARY_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// A session may check its own eligibility without reading settings or text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaryCheck {
    pub gate: SummaryGate,
    pub last_check: SummaryObservation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryGate {
    Off,
    OutsideScope,
    WaitingForFuel,
    Enabled,
}

/// The last observed outcome belongs to one session, conversation, and policy.
/// It says nothing about a newer turn or whether a past result remains available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryObservation {
    #[default]
    Unknown,
    EarlierConversation,
    WaitingForCapacity,
    WaitingForFuel,
    WaitingForModel,
    Summarized,
    TurnOnly,
    LocalStatus,
    ReplyFallback,
    Cached,
    Unavailable,
}

/// Local input to a scope digest. A rename or progress update may change the
/// displayed text while the person is reading. A different instruction, workflow,
/// wrapper or project must end that read. Never publish these inputs in a reply.
pub fn visit_scope(task: &crate::TaskRecord) -> impl Serialize + '_ {
    // note_conversation replaces the resume target on a verified copy.
    // Its native ID and account are independently checked on both sides.
    let mut resume = task.facets.get(crate::RESUME_FACET).cloned();
    if let Some(fields) = resume.as_mut().and_then(serde_json::Value::as_object_mut) {
        fields.remove("id");
        fields.remove("account_id");
    }
    (
        &task.host_id,
        &task.id,
        &task.session_id,
        task.created_at_secs,
        task.origin,
        &task.cwd,
        &task.project,
        &task.prompt,
        task.facets.get("vapor.mission"),
        task.facets.get("vapor.workflow"),
        resume,
    )
}

/// This local daemon serves verified session chapters through its person transport.
pub const FEATURE: &str = "history-chapters-v1";
pub const TIMELINE_FEATURE: &str = "history-session-timeline-v1";
pub const MAX_EARLIER_SOURCES: usize = 4;
pub const MAX_EARLIER_CHAPTERS: usize = 128;
pub const MAX_EARLIER_BYTES: usize = 256 * 1024;
pub const COMPLETION_FEATURE: &str = "history-turn-completion-v1";
pub const SUMMARIES_FEATURE: &str = "history-session-summaries-v1";
/// Optional Trail identity on each requested row. Legacy replies keep their original shape.
pub const BOUND_SUMMARIES_FEATURE: &str = "history-session-summaries-v2";
/// Optional final reply excerpt for a local, exactly bound conversation.
pub const REPLY_EXCERPT_FEATURE: &str = "history-reply-excerpt-v1";
pub const MAX_SESSION_SUMMARIES: usize = 32;
/// These local status entries preserve the timeline without exposing partial replies.
pub const OVERSIZED_TURN: &str = "Summary unavailable. Turn exceeds the size limit.";
pub const FAILED_TURN: &str = "Summary unavailable. Turn failed.";
pub const INTERRUPTED_TURN: &str = "Summary unavailable. Turn interrupted.";

/// A local status preserves the turn's place but has no selectable content.
pub fn has_original(text: &str) -> bool {
    !matches!(text, FAILED_TURN | INTERRUPTED_TURN | OVERSIZED_TURN)
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionSelection {
    pub task_id: String,
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_excerpt: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaryQuery {
    pub host_id: String,
    pub tasks: Vec<SessionSelection>,
}

impl SessionSummaryQuery {
    pub fn valid(&self) -> bool {
        (1..=MAX_SESSION_SUMMARIES).contains(&self.tasks.len())
            && id(&self.host_id)
            && self.tasks.iter().enumerate().all(|(i, row)| {
                id(&row.task_id)
                    && row.session_id.as_deref().is_none_or(id)
                    && row.trail_session_id.as_deref().is_none_or(valid_trail_id)
                    && (!row.reply_excerpt
                        || (row.session_id.is_some() && row.trail_session_id.is_some()))
                    && !self.tasks[..i]
                        .iter()
                        .any(|other| other.task_id == row.task_id)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnSummary {
    pub turn: u32,
    pub exchange_id: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingTurn {
    pub turn: u32,
    pub exchange_id: String,
    pub request: String,
    pub response: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterSummary {
    pub first_turn: u32,
    pub last_turn: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub summary: String,
}

/// Private local view. Never attach this text to stored or synchronized tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummary {
    pub task_id: String,
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trail_session_id: Option<String>,
    pub source: String,
    pub chapter: ChapterSummary,
    pub latest_turn: TurnSummary,
    pub pending_from: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_turn: Option<PendingTurn>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_excerpt: Option<TurnSummary>,
}

impl SessionSummary {
    /// An excerpt belongs to the latest indexed turn, or a later completed
    /// turn after the verified digest prefix. It cannot replace a preview.
    pub fn valid_excerpt(&self) -> bool {
        self.reply_excerpt.as_ref().is_none_or(|reply| {
            let text = &reply.summary;
            let same = reply.turn == self.latest_turn.turn
                && reply.exchange_id == self.latest_turn.exchange_id;
            let follows = self.latest_turn.turn.checked_add(1);
            let aligned = match self.source.as_str() {
                "indexed_activity" => {
                    same && (self.pending_from.is_none() || self.pending_from == follows)
                }
                "supplied_digests" => {
                    self.pending_from == follows
                        && reply.turn > self.latest_turn.turn
                        && reply.exchange_id != self.latest_turn.exchange_id
                }
                _ => false,
            };
            aligned
                && self.session_id.is_some()
                && self.trail_session_id.is_some()
                && self.pending_turn.is_none()
                && !reply.exchange_id.is_empty()
                && reply.exchange_id.len() <= 256
                && !reply.exchange_id.chars().any(char::is_control)
                && !text.is_empty()
                && text.chars().count() <= 140
                && !text.chars().any(char::is_control)
                && text.split_whitespace().count() <= 40
                && text.split_whitespace().collect::<Vec<_>>().join(" ") == *text
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSummaries {
    pub host_id: String,
    pub sessions: Vec<SessionSummary>,
}

impl SessionSummaryQuery {
    /// A short batch means some rows were unavailable. Reject unrequested rows,
    /// duplicates, and summaries that no longer match the selected wrapper.
    pub fn accepts(&self, result: &SessionSummaries) -> bool {
        self.valid()
            && self.host_id == result.host_id
            && result.sessions.len() <= self.tasks.len()
            && result.sessions.iter().enumerate().all(|(n, row)| {
                self.tasks.iter().any(|asked| {
                    asked.task_id == row.task_id
                        && asked.session_id == row.session_id
                        && asked.trail_session_id == row.trail_session_id
                        && (asked.reply_excerpt || row.reply_excerpt.is_none())
                }) && !result.sessions[..n]
                    .iter()
                    .any(|other| other.task_id == row.task_id)
                    && matches!(row.source.as_str(), "supplied_digests" | "indexed_activity")
                    && row.valid_excerpt()
                    && row.chapter.first_turn > 0
                    && row.chapter.first_turn <= row.chapter.last_turn
                    && row.chapter.last_turn == row.latest_turn.turn
                    && row
                        .chapter
                        .title
                        .as_ref()
                        .is_none_or(|value| !value.trim().is_empty() && value.chars().count() <= 96)
                    && !row.chapter.summary.trim().is_empty()
                    && !row.latest_turn.summary.trim().is_empty()
                    && !row.latest_turn.exchange_id.is_empty()
                    && row.pending_turn.as_ref().is_none_or(|turn| {
                        row.pending_from == Some(turn.turn)
                            && turn.turn > 0
                            && !turn.exchange_id.is_empty()
                            && turn.request.chars().count() <= 2048
                            && turn.response.chars().count() <= 2048
                    })
            })
    }
}

#[must_use]
pub fn valid_trail_id(value: &str) -> bool {
    value.split_once(':').is_some_and(|(provider, hash)| {
        matches!(provider, "claude" | "codex" | "antigravity")
            && hash.len() == 24
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

pub(crate) fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._:@".contains(&c))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChapterQuery {
    pub host_id: String,
    pub task_id: String,
    pub session_id: Option<String>,
    pub expand: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub completion_only: bool,
    /// Opt in with the exact current native Trail key. Legacy readers omit both fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<String>,
    /// Select a chapter within a previously verified earlier source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earlier: Option<String>,
}

impl ChapterQuery {
    pub fn valid(&self) -> bool {
        id(&self.host_id)
            && id(&self.task_id)
            && self.session_id.as_deref().is_none_or(id)
            && (!self.completion_only || (self.session_id.is_some() && self.expand.is_none()))
            && self.expand.is_none_or(|n| (1..=8192).contains(&n))
            && match self.timeline.as_deref() {
                None => self.earlier.is_none(),
                Some(current) => {
                    self.session_id.is_some()
                        && !self.completion_only
                        && valid_trail_id(current)
                        && self.earlier.as_deref().is_none_or(|source| {
                            source != current && self.expand.is_some() && valid_trail_id(source)
                        })
                }
            }
    }
}

#[cfg(test)]
mod compact_tests {
    use super::*;

    #[test]
    fn a_timeline_names_the_current_source_before_an_earlier_chapter_can_be_requested() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/session-timeline-v1.json")).unwrap();
        assert_eq!(fixture["feature"], TIMELINE_FEATURE);
        let parse = |v: serde_json::Value| serde_json::from_value::<ChapterQuery>(v).unwrap();
        assert!(parse(fixture["query"].clone()).valid());
        let expanded = parse(fixture["expand_query"].clone());
        assert!(expanded.valid());
        for changed in [
            ChapterQuery {
                session_id: None,
                ..expanded.clone()
            },
            ChapterQuery {
                expand: None,
                ..expanded.clone()
            },
            ChapterQuery {
                timeline: None,
                ..expanded.clone()
            },
            ChapterQuery {
                earlier: expanded.timeline.clone(),
                ..expanded.clone()
            },
            ChapterQuery {
                earlier: Some("other/path".into()),
                ..expanded.clone()
            },
            ChapterQuery {
                timeline: Some("invalid".into()),
                ..expanded.clone()
            },
            ChapterQuery {
                completion_only: true,
                expand: None,
                earlier: None,
                ..expanded.clone()
            },
        ] {
            assert!(!changed.valid());
        }
        let legacy =
            parse(serde_json::json!({"host_id":"desk","task_id":"task","session_id":"wrapper"}));
        assert!(legacy.valid());
        let wire = serde_json::to_value(legacy).unwrap();
        assert!(wire.get("timeline").is_none() && wire.get("earlier").is_none());
    }

    #[test]
    fn reply_excerpts_need_an_exact_opted_in_binding_and_an_eligible_turn() {
        let selection = serde_json::json!({
            "task_id":"demo","session_id":"wrap","trail_session_id":"codex:22635b11502532f4bbc60355"
        });
        let mut asked = selection.clone();
        asked["reply_excerpt"] = true.into();
        let parse = |task| {
            serde_json::from_value::<SessionSummaryQuery>(
                serde_json::json!({"host_id":"desk","tasks":[task]}),
            )
            .unwrap()
        };
        let query = parse(asked.clone());
        assert!(query.valid());
        for required in ["session_id", "trail_session_id"] {
            let mut unbound = asked.clone();
            unbound[required] = serde_json::Value::Null;
            assert!(!parse(unbound).valid());
        }
        let mut row = selection.clone();
        let fields = serde_json::json!({
            "source":"indexed_activity","chapter":{"first_turn":1,"last_turn":2,"summary":"Two turns."},
            "latest_turn":{"turn":2,"exchange_id":"e_d35feae92c11e24f6860abed","summary":"Completed."},
            "pending_from":null,
            "reply_excerpt":{"turn":2,"exchange_id":"e_d35feae92c11e24f6860abed","summary":"The release passed."}
        });
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let result = |row| {
            serde_json::from_value::<SessionSummaries>(
                serde_json::json!({"host_id":"desk","sessions":[row]}),
            )
            .unwrap()
        };
        assert!(query.accepts(&result(row.clone())));
        assert!(!parse(selection).accepts(&result(row.clone())));
        let mut later = row.clone();
        later["source"] = "supplied_digests".into();
        later["pending_from"] = 3.into();
        later["reply_excerpt"]["turn"] = 4.into();
        assert!(!query.accepts(&result(later.clone())));
        later["reply_excerpt"]["exchange_id"] = "e_48c994f82d341effaf59bc87".into();
        assert!(query.accepts(&result(later.clone())));
        later["pending_from"] = 2.into();
        assert!(!query.accepts(&result(later)));
        for (key, value) in [
            ("source", serde_json::json!("supplied_digests")),
            ("pending_from", serde_json::json!(2)),
            ("pending_from", serde_json::json!(4)),
            (
                "pending_turn",
                serde_json::json!({"turn":2,"exchange_id":"next","request":"Review","response":""}),
            ),
            ("reply_excerpt", serde_json::json!(" ")),
            ("reply_excerpt", serde_json::json!("a".repeat(141))),
            ("reply_excerpt", serde_json::json!("a ".repeat(41))),
            ("reply_excerpt", serde_json::json!("arg\nline")),
        ] {
            let mut bad = row.clone();
            if key == "reply_excerpt" {
                bad[key]["summary"] = value;
            } else {
                bad[key] = value;
            }
            if key == "pending_turn" {
                bad["pending_from"] = 2.into();
            }
            assert!(!query.accepts(&result(bad)), "{key}");
        }
    }

    #[test]
    fn legacy_selection_omits_the_key_and_only_exact_bindings_can_match() {
        let legacy = r#"{"host_id":"desk","tasks":[{"task_id":"one","session_id":"wrap"}]}"#;
        let mut query: SessionSummaryQuery = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&query).unwrap(), legacy);
        let wire = r#"{"host_id":"desk","sessions":[{"task_id":"one","session_id":"wrap","source":"supplied_digests","chapter":{"first_turn":1,"last_turn":1,"summary":"Original."},"latest_turn":{"turn":1,"exchange_id":"a","summary":"Answer."},"pending_from":null}]}"#;
        let mut answer: SessionSummaries = serde_json::from_str(wire).unwrap();
        assert!(query.accepts(&answer));
        assert_eq!(serde_json::to_string(&answer).unwrap(), wire);
        for malformed in [
            "",
            "codex:bad",
            "codex:22635B11502532F4BBC60355",
            "vendor:22635b11502532f4bbc60355",
            "codex:22635b11502532f4bbc6035g",
            "codex:11111111-1111-1111-1111-111111111111",
        ] {
            query.tasks[0].trail_session_id = Some(malformed.into());
            assert!(!query.valid());
        }
        let expected = "codex:22635b11502532f4bbc60355";
        query.tasks[0].trail_session_id = Some(expected.into());
        assert!(query.valid());
        assert!(!query.accepts(&answer));
        answer.sessions[0].trail_session_id = Some(expected.into());
        assert!(query.accepts(&answer));
        query.tasks[0].trail_session_id = None;
        assert!(!query.accepts(&answer));
    }
}
/// How a helper classified this turn. This is a model observation; assessment
/// of actual task success is recorded separately when a judge is available.
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum DigestOutcome {
    Done,
    Partial,
    Asked,
    Stuck,
    Failed,
    Answered,
}

