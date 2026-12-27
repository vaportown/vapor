// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `POST /v2/events/reports`: the lifecycle reports of Vapor's own wrapper.
//!
//! A report carries the same `PoolEvent` the wrapper sends to `POST /v1/events/emit`,
//! so it changes the session table and goes out on the v1 broadcast exactly as that
//! route does. What differs is who may send it and how the log marks it: a report
//! comes with the person's local token or the session's wrapper token, and its log
//! event is `internal`, which triggers match by default. The v1 route stays open to
//! any local program, and its events stay `legacy`.
//!
//! Each report has an id. The daemon applies a report once: a repeat, as a wrapper
//! sends after a lost answer or after the daemon restarted, is answered as the
//! first was and changes nothing.
//!
//! A report is answered 200 only once the log holds its event. When the store did not
//! take the append (it waits [`crate::events_v2::APPEND_BUSY`] at most), the report
//! is answered 503 and the wrapper sends it again; the session table change and the
//! broadcast happened once already, so the repeat records the log event and does
//! nothing else, for every kind of report alike. When the store cannot say whether
//! it holds a report, the report is answered 503 and nothing is applied.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use vapor_proto::{PoolEvent, SwitchMissedWhy};

use crate::state::DaemonState;
use crate::tokens::Writer;

/// The largest report body the route reads. A report holds one event with a few
/// paths in it.
const MAX_BODY: usize = 64 * 1024;
/// The longest report id and wrapper session id a report may name.
const MAX_REPORT_ID: usize = 64;
pub(crate) const MAX_SESSION_ID: usize = 128;
/// The longest native session id a report may name.
const MAX_NATIVE_ID: usize = 128;

/// The event types a wrapper reports, in the order a session produces them.
pub(crate) const REPORTED: [&str; 13] = [
    "session.started",
    "session.activity.changed",
    "session.titled",
    "session.native.copied",
    "approval.requested",
    "approval.decided",
    "harness.limit.reached",
    "session.switch.attempt.rejected",
    "session.switch.committed",
    "session.switch.failed",
    "session.switch.cancelled",
    "session.screen.redrawn",
    "session.ended",
];

pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/events/reports", post(report))
        .layer(axum::extract::DefaultBodyLimit::max(MAX_BODY))
}

struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

fn bad(message: impl Into<String>) -> Refusal {
    Refusal(StatusCode::BAD_REQUEST, message.into())
}

async fn report(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    peer: crate::prompt_history::Origin,
    body: Bytes,
) -> Response {
    let peer = peer.map(|peer| peer.0.0);
    // Applying a report belongs to the daemon. If the HTTP client leaves before
    // the response, the accepted event and its routing effect must still finish.
    let done = crate::spawn_background(async move {
        let _applying_report = state.lock_applying_reports().await;
        let applying = state.clone();
        let (answer, limit) = crate::blocking::run(move || {
            let mut limit = None;
            let response = accept_once(&applying, (&writer, peer), &body, &mut limit);
            (response, limit)
        })
        .await
        .map_err(|e| Refusal(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        if let Some(PoolEvent::LimitHit {
            session_id,
            account_id,
            provider,
            reason,
            ..
        }) = limit
        {
            state
                .note_limit_seen(&session_id, &account_id, provider, &reason)
                .await
                .map_err(|e| Refusal(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
        }
        state.persist_reported_limits().await.map_err(|e| {
            eprintln!("vapord: could not persist a reported limit: {e}");
            Refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not save the routing state; send the report again".into(),
            )
        })?;
        answer
    })
    .await
    .map_err(|e| Refusal(StatusCode::SERVICE_UNAVAILABLE, e.to_string()))
    .and_then(|answer| answer);
    match done {
        Ok(value) => Json(value).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

/// A report as the route reads it.
struct Report {
    progress: Option<vapor_proto::LimitProgress>,
    id: String,
    session: String,
    event: PoolEvent,
}

fn visible(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn valid_report_id(id: &str) -> bool {
    id.len() <= MAX_REPORT_ID
        && !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Reads and checks a report body: an object with `id`, `type`, and `event`, where
/// the event is one a wrapper reports and `type` names the log event it maps to.
fn parse(body: &[u8]) -> Result<Report, Refusal> {
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) else {
        return Err(bad("send a JSON object with id, type, and event"));
    };
    if let Some(extra) = map
        .keys()
        .find(|k| !["id", "type", "event"].contains(&k.as_str()))
    {
        return Err(bad(format!("a report does not take {extra:?}")));
    }
    let id = map
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| valid_report_id(id))
        .ok_or_else(|| {
            bad(format!(
                "id is 1 to {MAX_REPORT_ID} letters, digits, or - _ . :"
            ))
        })?
        .to_owned();
    let event: PoolEvent = map
        .get("event")
        .cloned()
        .ok_or_else(|| bad("send the event"))
        .and_then(|event| serde_json::from_value(event).map_err(|e| bad(format!("event: {e}"))))?;
    let reported = matches!(
        event,
        PoolEvent::SessionStarted { .. }
            | PoolEvent::SessionEnded { .. }
            | PoolEvent::LimitHit { .. }
            | PoolEvent::SessionStatus { .. }
            | PoolEvent::SessionTitle { .. }
            | PoolEvent::ApprovalUpdated(_)
            | PoolEvent::HandoffCommitted(_)
            | PoolEvent::NativeSessionCopied(_)
            | PoolEvent::SwitchMissed(_)
            | PoolEvent::SwitchAttemptRejected(_)
            | PoolEvent::ScreenRedrawn(_)
    );
    // Native session ids go into the log as they are: hold them to what an id can be.
    if let PoolEvent::NativeSessionCopied(copy) = &event
        && !std::iter::once(&copy.from_id)
            .chain(copy.to_id.as_ref())
            .all(|id| visible(id, MAX_NATIVE_ID))
    {
        return Err(bad(format!(
            "a native session id is 1 to {MAX_NATIVE_ID} visible characters"
        )));
    }
    let mapped = vapor_events::map::from_pool_event(&event, None)
        .first()
        .map(|draft| draft.event_type);
    let (true, Some(event_type)) = (reported, mapped) else {
        return Err(bad(format!("a report is one of {}", REPORTED.join(", "))));
    };
    if map.get("type").and_then(Value::as_str) != Some(event_type) {
        return Err(bad(format!("type is {event_type} for this event")));
    }
    let session = vapor_events::map::wrapper_session(&event)
        .filter(|session| visible(session, MAX_SESSION_ID))
        .ok_or_else(|| {
            bad(format!(
                "the event's session id is 1 to {MAX_SESSION_ID} visible characters"
            ))
        })?
        .to_owned();
    if let PoolEvent::ApprovalUpdated(receipt) = &event
        && !receipt
            .approval_id
            .strip_prefix(&session)
            .and_then(|tail| tail.strip_prefix('/'))
            .is_some_and(|n| {
                !n.is_empty() && n.len() <= 20 && n.bytes().all(|b| b.is_ascii_digit())
            })
    {
        return Err(bad(
            "an approval id names this wrapper and its sequence number",
        ));
    }
    let progress = map["event"]
        .get("limit_progress")
        .and_then(|p| serde_json::from_value(p.clone()).ok());
    Ok(Report {
        id,
        session,
        event,
        progress,
    })
}

// Called once for a new authenticated report, before acknowledging it.
// Missing history must never prevent the wrapper from carrying on.
fn record_limit(state: &DaemonState, report: &Report) {
    match &report.event {
        // A failed launch alone does not mean the session waited. Only the
        // report that no login had room establishes that.
        PoolEvent::SwitchMissed(miss) if miss.why == SwitchMissedWhy::NoRoom => {
            if let Ok(db) = state.vapor_store() {
                let _ = db.session_waiting_for_room(&report.session, &miss.account_id);
                crate::home::touch(state);
            }
            return;
        }
        PoolEvent::LimitHit {
            provider, reason, ..
        } if !crate::state::is_usage_limit(*provider, reason) => return,
        PoolEvent::LimitHit { .. }
        | PoolEvent::HandoffCommitted(_)
        | PoolEvent::SessionEnded { .. } => {}
        PoolEvent::SessionStatus { .. } if report.progress.is_some() => {}
        _ => return,
    }
    if let Ok(db) = state.vapor_store() {
        if let Err(error) = db.observe_session_limit(
            &report.event,
            report.progress.as_ref(),
            DaemonState::now_secs(),
        ) {
            eprintln!("vapord: could not record a session limit: {error}");
        }
        crate::home::touch(state);
    }
}

pub(crate) async fn expire_limits(state: &DaemonState) {
    let check = state.clone();
    let expired = crate::blocking::run(move || {
        check
            .vapor_store()
            .ok()?
            .expire_session_limits(DaemonState::now_secs())
            .ok()
    })
    .await;
    if matches!(expired, Ok(Some(1..))) {
        crate::home::touch(state);
    }
}

/// For sessions whose program is gone. They can't report their end any more.
pub(crate) async fn end_limits(state: &DaemonState, sessions: Vec<String>, now: u64) {
    let check = state.clone();
    let ended = crate::blocking::run(move || {
        let db = check.vapor_store().ok()?;
        let ended = (sessions.iter()).map(|session| db.end_session_limits(session, now));
        ended.sum::<Result<usize, String>>().ok()
    })
    .await;
    if matches!(ended, Ok(Some(1..))) {
        crate::home::touch(state);
    }
}

fn retained_answer(state: &DaemonState, report: &Report) -> Result<bool, String> {
    let PoolEvent::ApprovalUpdated(receipt) = &report.event else {
        return Ok(false);
    };
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    db.has_approval_answer(&state.host_id().0, &report.session, &receipt.approval_id)
}

/// Applies a report once and answers. A report that the session's wrapper sends with the
/// person's token is answered with the session's wrapper and session tokens.
fn accept_once(
    state: &DaemonState,
    (writer, peer): (&Writer, Option<crate::http::Peer>),
    body: &[u8],
    new_limit: &mut Option<PoolEvent>,
) -> Result<Value, Refusal> {
    let report = parse(body)?;
    match writer {
        Writer::Person => {}
        Writer::Wrapper { session } if *session == report.session => {}
        Writer::Wrapper { .. } => {
            return Err(Refusal(
                StatusCode::FORBIDDEN,
                "a wrapper token reports only its own session".into(),
            ));
        }
        Writer::Session { .. } => {
            return Err(Refusal(
                StatusCode::FORBIDDEN,
                "a session token cannot send lifecycle reports; Vapor's wrapper sends them".into(),
            ));
        }
    }
    let tokens = state.tokens();
    // The person's report receives the pair before anything is applied, so the
    // repeat of a report the daemon applied is answered with the same pair. Only the
    // first report of a session, or its repeat, receives one.
    let pair = match writer {
        Writer::Person if crate::connections::from_wrapper(state, peer, &report.session) => {
            tokens.issue(&report.session, &report.id).map_err(|e| {
                Refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!("could not make a token: {e}"),
                )
            })?
        }
        _ => None,
    };
    // One report at a time, so two copies of one report cannot both be applied.
    {
        let _one = state.report_lock();
        let id = format!(
            "{}{}/{}",
            crate::events_v2::REPORT_ID_PREFIX,
            report.session,
            report.id
        );
        let unreadable = |e: String| {
            eprintln!("vapord: could not look up report {id}: {e}");
            Refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "the event log could not be read; send the report again".into(),
            )
        };
        let known = tokens.applied(&report.session, &report.id)
            || state
                .vapor_store()
                .map_err(|e| e.to_string())
                .and_then(|db| db.event_id_known(vapor_events::DAEMON_SOURCE, &id))
                .map_err(unreadable)?;
        if !known {
            // A report whose event the log did not take counts in `log.lost` once,
            // from its first failed write until a repeat records it.
            let lost = |event: &vapor_proto::PoolEvent| {
                vapor_events::map::from_pool_event(event, None).len() as u64
            };
            let recorded = match tokens.take_unlogged(&report.session, &report.id) {
                // Applied and broadcast before: record the log event, nothing else.
                Some(held) => match state.record_report(&held.event, held.record.as_deref(), &id) {
                    Some(seq) => {
                        state.event_log().note_found(lost(&held.event));
                        Ok(seq)
                    }
                    None => Err(held),
                },
                // An earlier applied report must finish its own append above, even if the
                // wrapper has since answered. This check covers only newly received reports.
                None if retained_answer(state, &report).map_err(unreadable)? => Ok(0),
                None => {
                    let event = report.event.clone();
                    record_limit(state, &report);
                    // Only the original authenticated wrapper report can request a
                    // cooldown. Accepted repeats and retries of lost log writes do
                    // not have this side effect.
                    if matches!(writer, Writer::Wrapper { .. })
                        && matches!(
                            event,
                            PoolEvent::LimitHit {
                                resolved_by_reset: false,
                                ..
                            }
                        )
                    {
                        new_limit.replace(event.clone());
                    }
                    match state.emit_report(report.event, &id) {
                        Err(crate::state::ApprovalReplay) | Ok((Some(_), _)) => Ok(0),
                        Ok((None, record)) => {
                            state
                                .event_log()
                                .note_lost(lost(&event), crate::events_v2::now());
                            Err(crate::tokens::Unlogged { event, record })
                        }
                    }
                }
            };
            if let Err(held) = recorded {
                tokens.hold_unlogged(&report.session, &report.id, held);
                return Err(Refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "the event log did not record the report; send it again".into(),
                ));
            }
            tokens.note_applied(&report.session, &report.id);
        }
    }
    let mut answer = json!({ "report": report.id, "session": report.session });
    if let Some((wrapper, session)) = pair {
        answer["wrapper_token"] = json!(wrapper);
        answer["session_token"] = json!(session);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use vapor_core::RoutingPolicy;
    use vapor_proto::{AccountId, AdoptSessionRequest, ProviderKind, SessionId};

    const EVENT_GUIDE: &str = include_str!("../../../docs/events.md");

    #[test]
    fn documented_report_produces_the_documented_log_entry() {
        let guide = EVENT_GUIDE.replace("\r\n", "\n");
        let examples: Vec<Value> = guide
            .split("```json\n")
            .skip(1)
            .map(|block| {
                let (body, _) = block.split_once("```").expect("close the JSON fence");
                serde_json::from_str(body).expect("valid JSON in docs/events.md")
            })
            .collect();
        let example = |field: &str| {
            examples
                .iter()
                .find(|v| v["type"] == "session.started" && v.get(field).is_some())
                .expect("show both the session start report and its event in docs/events.md")
        };
        let body = serde_json::to_vec(example("event")).unwrap();
        let report = parse(&body).unwrap_or_else(|e| panic!("report in docs/events.md: {}", e.1));
        let event: vapor_events::Event = serde_json::from_value(example("seq").clone()).unwrap();

        // The log uses the session list's ID. The wrapper has its own session ID.
        let record = event.refs.session.as_deref().expect("session list ID");
        let drafts = vapor_events::map::from_pool_event(&report.event, Some(record));
        assert_eq!(drafts.len(), 1);
        let draft = &drafts[0];
        assert_eq!(event.source, vapor_events::DAEMON_SOURCE);
        assert_eq!(
            event.id,
            format!(
                "{}{}/{}",
                crate::events_v2::REPORT_ID_PREFIX,
                report.session,
                report.id
            )
        );
        assert_eq!(event.event_type.as_str(), draft.event_type);
        assert_eq!(event.subject, draft.subject);
        assert_eq!(event.refs, draft.refs);
        assert_eq!(Some(event.time), draft.time);
        assert_eq!(event.data, draft.data);
    }

    #[test]
    fn event_guide_covers_the_types_the_host_emits() {
        let meta = vapor_events::Meta::for_host("test", Default::default());
        let missing: Vec<_> = meta
            .event_types
            .iter()
            .filter(|ty| ty.emitted && !EVENT_GUIDE.contains(&format!("`{}`", ty.name)))
            .map(|ty| ty.name.as_str())
            .collect();
        assert!(missing.is_empty(), "add to docs/events.md: {missing:?}");
    }

    fn body(id: &str, event_type: &str, event: &PoolEvent) -> Vec<u8> {
        json!({"id": id, "type": event_type, "event": event})
            .to_string()
            .into_bytes()
    }

    fn started() -> PoolEvent {
        PoolEvent::SessionStarted {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            started_at_secs: 1,
        }
    }

    async fn adopt(state: &DaemonState) -> String {
        state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: None,
                session_id: SessionId("s1".into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id
    }

    async fn adopted() -> DaemonState {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        adopt(&state).await;
        state
    }

    #[tokio::test]
    async fn an_unrecognized_error_opens_one_session_item_until_work_resumes() {
        use vapor_proto::{AttentionKind, SessionActivity, TaskAttention};
        use vapor_store::notifications::ListQuery;

        let state = adopted().await;
        let db = state.vapor_store().unwrap();
        let report = |id, activity, attention| {
            let event = PoolEvent::SessionStatus {
                session_id: SessionId("s1".into()),
                activity,
                attention,
                detail: None,
            };
            accepted(
                &state,
                &Writer::Person,
                &body(id, "session.activity.changed", &event),
            );
        };
        let message = "Request rejected by workspace";
        for id in ["error-1", "error-2"] {
            report(
                id,
                SessionActivity::NeedsYou,
                Some(TaskAttention {
                    kind: AttentionKind::Error,
                    message: message.into(),
                    since_secs: 1,
                }),
            );
        }
        let items = db
            .notifications(&ListQuery {
                limit: 10,
                ..ListQuery::default()
            })
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].content.need, vapor_notify::Need::Error);
        assert_eq!(items[0].content.body.as_deref(), Some(message));
        assert_eq!(items[0].life.count, 1);
        let actions = &items[0].content.request.as_ref().unwrap().actions;
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "open");
        report("recovered", SessionActivity::Working, None);
        assert_eq!(db.needs_you_count().unwrap(), 0);
    }

    fn broadcasts(rx: &mut tokio::sync::broadcast::Receiver<PoolEvent>) -> usize {
        std::iter::from_fn(|| rx.try_recv().ok()).count()
    }

    // A copy of a report that arrives while the first is being applied waits for it,
    // and then finds it applied: one broadcast, not two.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_copy_arriving_mid_apply_waits_and_is_not_applied_again() {
        let state = adopted().await;
        let mut rx = state.subscribe();
        let report = Arc::new(body("r1", "session.started", &started()));
        let once = Arc::new(AtomicBool::new(false));
        let (copy, copied) = std::sync::mpsc::channel();
        let hook = {
            let (report, once) = (Arc::clone(&report), Arc::clone(&once));
            move |state: &DaemonState, _: &str| {
                if once.swap(true, Ordering::SeqCst) {
                    return;
                }
                let (state, report, copy) = (state.clone(), Arc::clone(&report), copy.clone());
                let (done_tx, done) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    let answer = accept(&state, &Writer::Person, &report).is_ok();
                    let _ = done_tx.send(());
                    copy.send(answer).unwrap();
                });
                assert!(
                    done.recv_timeout(Duration::from_millis(50)).is_err(),
                    "the copy did not wait for the report being applied"
                );
            }
        };
        *state.event_log().before_publish.lock().unwrap() =
            Some(crate::events_v2::PublishHook(Arc::new(hook)));
        assert!(accept(&state, &Writer::Person, &report).is_ok());
        assert!(copied.recv().unwrap());
        assert_eq!(
            broadcasts(&mut rx),
            2,
            "the event and the record, once each"
        );
    }

    fn file_state(label: &str) -> (crate::TempDir, DaemonState) {
        let dir = crate::TempDir::new(&format!("vapord-report-{label}"));
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap();
        (dir, state)
    }

    /// The log rows a report id names: type, trust, and subject.
    fn logged(dir: &std::path::Path, id: &str) -> Vec<(String, String, String)> {
        let db = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
        let mut query = db
            .prepare("SELECT type, trust, subject FROM events WHERE source = 'daemon' AND id = ?1")
            .unwrap();
        query
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn approval(session: &str, id: &str, status: &str) -> PoolEvent {
        let fixtures: Value =
            serde_json::from_str(include_str!("../../vapor-proto/fixtures/v1.json")).unwrap();
        let mut record = fixtures["pool_events"]["approval_updated"].clone();
        record["session_id"] = json!(session);
        record["approval_id"] = json!(id);
        record["state"] = json!(status);
        serde_json::from_value(record).unwrap()
    }

    #[test]
    fn an_exit_before_the_first_report_cannot_leave_an_approval_waiting() {
        use vapor_proto::ApprovalState;
        let (_dir, state) = file_state("late-approval");
        state.emit_event(PoolEvent::SessionEnded {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 1,
            transcript_path: None,
            duration_secs: 3,
        });
        let mut rx = state.subscribe();
        for (status, kind) in [
            ("reviewing", "approval.requested"),
            ("escalated", "approval.decided"),
        ] {
            let late = body(status, kind, &approval("s1", "s1/1", status));
            for _ in 0..2 {
                accepted(&state, &Writer::Person, &late);
            }
        }
        assert_eq!(broadcasts(&mut rx), 0);
        assert!(state.session_approvals("s1").unwrap_or_default().is_empty());
        let answer = body(
            "answer",
            "approval.decided",
            &approval("s1", "s1/1", "approved"),
        );
        accepted(&state, &Writer::Person, &answer);
        assert_eq!(broadcasts(&mut rx), 1);
        assert_eq!(
            state.session_approvals("s1").unwrap()[0].state,
            ApprovalState::Approved
        );

        // Once the wrapper reports a fresh start it may open another request.
        state.emit_event(started());
        state.emit_event(approval("s1", "s1/2", "reviewing"));
        assert_eq!(
            state.session_approvals("s1").unwrap()[1].state,
            ApprovalState::Reviewing
        );
    }

    #[test]
    fn only_an_internal_request_and_exit_produce_an_internal_withdrawal() {
        use vapor_events::Origin;
        let (dir, state) = file_state("inferred-withdrawal");
        let legacy = Origin {
            trust: vapor_events::Trust::Legacy,
            ..Origin::INTERNAL
        };
        let mut rx = state.subscribe();
        for (session, request, exit, expected) in [
            ("both", Origin::INTERNAL, Origin::INTERNAL, "internal"),
            ("request", legacy, Origin::INTERNAL, "legacy"),
            ("exit", Origin::INTERNAL, legacy, "legacy"),
            ("neither", legacy, legacy, "legacy"),
        ] {
            let id = format!("{session}/1");
            let end = PoolEvent::SessionEnded {
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                exit_code: 1,
                transcript_path: None,
                duration_secs: 3,
            };
            state.emit_event_as(approval(session, &id, "escalated"), request);
            state.emit_event_as(end.clone(), exit);
            state.emit_event_as(end, exit);
            let mut closed = Vec::new();
            while let Ok(event) = rx.try_recv() {
                if let PoolEvent::ApprovalUpdated(record) = event
                    && record.state == vapor_proto::ApprovalState::Withdrawn
                {
                    closed.push(record);
                }
            }
            assert_eq!(closed.len(), 1);
            assert_eq!(closed[0].approval_id, id);
            assert_eq!(closed, state.session_approvals(session).unwrap());
            let db = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
            let mut query = db
                .prepare(
                    "SELECT w.trust, e.type FROM events w JOIN events e ON e.seq=w.cause
                     WHERE w.type='approval.decided' AND w.subject=?1
                     AND json_extract(w.data,'$.state')='withdrawn'",
                )
                .unwrap();
            let rows = query
                .query_map([format!("approval/{id}")], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(rows, [(expected.to_string(), "session.ended".to_string())]);
        }
    }

    #[test]
    fn stale_approval_reports_are_acknowledged_without_a_retry_or_log_entry() {
        let (dir, state) = file_state("first-approval");
        let event = |status| approval("s1", "s1/1", status);
        let mut rx = state.subscribe();
        accepted(
            &state,
            &Writer::Person,
            &body("answer", "approval.decided", &event("answered")),
        );
        assert_eq!(broadcasts(&mut rx), 1);
        let lost = state.event_log().lost().0;
        for status in ["escalated", "approved", "withdrawn"] {
            let replay = body(status, "approval.decided", &event(status));
            for _ in 0..2 {
                accepted(&state, &Writer::Person, &replay);
            }
            assert!(logged(&dir, &format!("report/s1/{status}")).is_empty());
        }
        assert_eq!(state.event_log().lost().0, lost);
        assert_eq!(broadcasts(&mut rx), 0);
    }

    #[test]
    fn a_reconnected_wrapper_cannot_reopen_its_retained_answer() {
        let (dir, state) = file_state("retained-approval");
        let report = |id, session, key, status| {
            body(id, "approval.decided", &approval(session, key, status))
        };
        accepted(
            &state,
            &Writer::Person,
            &report("first", "wrap-a", "wrap-a/1", "answered"),
        );
        state.emit_event_as(
            approval("wrap-b", "wrap-b/1", "approved"),
            vapor_events::Origin {
                trust: vapor_events::Trust::Legacy,
                ..vapor_events::Origin::INTERNAL
            },
        );
        drop(state);
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap();
        let mut rx = state.subscribe();
        let reply = accepted(
            &state,
            &Writer::Person,
            &report("reconnected", "wrap-a", "wrap-a/1", "escalated"),
        );
        assert!(tokens_of(&reply).is_some());
        assert_eq!(broadcasts(&mut rx), 0);
        assert!(logged(&dir, "report/wrap-a/reconnected").is_empty());
        accepted(
            &state,
            &Writer::Person,
            &report("another", "wrap-a", "wrap-a/2", "escalated"),
        );
        accepted(
            &state,
            &Writer::Person,
            &report("other", "wrap-b", "wrap-b/1", "escalated"),
        );
        assert_eq!(broadcasts(&mut rx), 2);
    }

    #[test]
    fn an_unauthenticated_legacy_report_cannot_block_the_wrappers_own_decision() {
        let (dir, state) = file_state("approval-ingress");
        let event = |status| approval("s1", "s1/1", status);
        let legacy = vapor_events::Origin {
            trust: vapor_events::Trust::Legacy,
            ..vapor_events::Origin::INTERNAL
        };
        state.emit_event_as(event("approved"), legacy);
        let mut rx = state.subscribe();
        accepted(
            &state,
            &Writer::Person,
            &body("confirmed", "approval.decided", &event("answered")),
        );
        assert_eq!(broadcasts(&mut rx), 1);
        state.emit_event_as(event("escalated"), legacy);
        assert_eq!(broadcasts(&mut rx), 0);
        drop(state);
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap();
        let mut rx = state.subscribe();
        state.emit_event_as(event("escalated"), legacy);
        assert_eq!(broadcasts(&mut rx), 0);
    }

    #[test]
    fn a_lost_append_of_an_applied_escalation_recovers_after_the_answer() {
        let (dir, state) = file_state("late-approval-append");
        state.vapor_store().unwrap();
        let database = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
        database.execute_batch("CREATE TRIGGER block_one BEFORE INSERT ON events
            WHEN NEW.id='report/s1/escalate' BEGIN SELECT RAISE(ABORT, 'fixture append failure'); END").unwrap();
        let earlier = body(
            "escalate",
            "approval.decided",
            &approval("s1", "s1/1", "escalated"),
        );
        let mut rx = state.subscribe();
        assert!(matches!(
            accept(&state, &Writer::Person, &earlier),
            Err(Refusal(StatusCode::SERVICE_UNAVAILABLE, _))
        ));
        assert_eq!(broadcasts(&mut rx), 1);
        assert_eq!(state.event_log().lost().0, 1);
        database.execute_batch("DROP TRIGGER block_one").unwrap();
        accepted(
            &state,
            &Writer::Person,
            &body(
                "answer",
                "approval.decided",
                &approval("s1", "s1/1", "answered"),
            ),
        );
        assert_eq!(broadcasts(&mut rx), 1);
        accepted(&state, &Writer::Person, &earlier);
        assert_eq!(broadcasts(&mut rx), 0);
        assert_eq!(logged(&dir, "report/s1/escalate").len(), 1);
        assert_eq!(state.event_log().lost().0, 0);
        let rows = state.session_approvals("s1").unwrap();
        assert_eq!(rows[0].state, vapor_proto::ApprovalState::Answered);
        drop(database);
    }

    #[test]
    fn a_wrappers_report_must_name_its_own_approval_sequence() {
        for id in ["other/1", "s1/", "s1/id", "s1/1/1"] {
            let report = body(
                "reported",
                "approval.decided",
                &approval("s1", id, "approved"),
            );
            assert!(
                matches!(parse(&report), Err(Refusal(StatusCode::BAD_REQUEST, _))),
                "{id}"
            );
        }
    }

    fn tokens_of(answer: &Value) -> Option<(String, String)> {
        Some((
            answer.get("wrapper_token")?.as_str()?.to_owned(),
            answer.get("session_token")?.as_str()?.to_owned(),
        ))
    }

    fn accept_once(
        state: &DaemonState,
        writer: &Writer,
        report: &[u8],
        new_limit: &mut Option<PoolEvent>,
    ) -> Result<Value, Refusal> {
        super::accept_once(state, (writer, None), report, new_limit)
    }

    fn accept(state: &DaemonState, writer: &Writer, report: &[u8]) -> Result<Value, Refusal> {
        accept_once(state, writer, report, &mut None)
    }

    #[tokio::test]
    async fn only_a_new_report_by_the_wrapper_on_its_harness_marks_the_limit() {
        let (dir, state) = file_state("new-limit");
        let owner = SessionId("s1".into());
        let provider = ProviderKind::Claude;
        let leased = AccountId("claude:a".into());
        let unrelated = AccountId("claude:b".into());
        for id in [&leased, &unrelated] {
            state
                .upsert_account(vapor_proto::AccountRecord {
                    facets: Default::default(),
                    id: id.clone(),
                    label: id.0.clone(),
                    provider,
                    host_id: None,
                    pinned_host: None,
                    config_dir: None,
                    readiness: vapor_proto::AccountReadiness::Ready,
                    usage: None,
                    active_sessions: 0,
                    active_frontier_sessions: 0,
                    supports_images: true,
                })
                .await
                .unwrap();
        }
        let lease = state
            .acquire_lease(vapor_proto::AcquireLeaseRequest {
                session_id: owner.clone(),
                host_id: vapor_proto::HostId("local".into()),
                provider,
                tier: vapor_proto::ModelTier::Standard,
                exclude_accounts: vec![unrelated.clone()],
                allow_model_fallback: false,
                allow_cross_provider: false,
                has_queued_images: false,
                ttl_secs: 60,
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(lease.account_id, leased);
        let writer = Writer::Wrapper {
            session: owner.0.clone(),
        };
        let limit = |account: &AccountId, id| {
            body(
                id,
                "harness.limit.reached",
                &PoolEvent::LimitHit {
                    session_id: owner.clone(),
                    account_id: account.clone(),
                    provider,
                    reason: "weekly quota".into(),
                    resolved_by_reset: false,
                },
            )
        };
        let mut effect = None;
        assert!(
            accept_once(
                &state,
                &Writer::Person,
                &limit(&leased, "person"),
                &mut effect
            )
            .is_ok()
        );
        assert!(effect.is_none());
        assert!(accept_once(&state, &writer, &limit(&unrelated, "other"), &mut effect).is_ok());
        if let Some(PoolEvent::LimitHit {
            session_id,
            account_id,
            provider,
            reason,
            ..
        }) = effect.take()
        {
            state
                .note_limit_seen(&session_id, &account_id, provider, &reason)
                .await
                .unwrap();
        }
        assert_eq!(
            state.account(&unrelated).await.unwrap().readiness,
            vapor_proto::AccountReadiness::Ready
        );

        let first = limit(&leased, "authentic");
        assert!(accept_once(&state, &writer, &first, &mut effect).is_ok());
        if let Some(PoolEvent::LimitHit {
            session_id,
            account_id,
            provider,
            reason,
            ..
        }) = effect.take()
        {
            state
                .note_limit_seen(&session_id, &account_id, provider, &reason)
                .await
                .unwrap();
        } else {
            panic!("the fresh wrapper report had no effect");
        }
        assert!(matches!(
            state.account(&leased).await.unwrap().readiness,
            vapor_proto::AccountReadiness::Limited { .. }
        ));
        let path = dir.join("pool.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(state.persist_reported_limits().await.is_err());
        std::fs::remove_dir(&path).unwrap();
        assert!(accept_once(&state, &writer, &first, &mut effect).is_ok());
        assert!(effect.is_none());
        state.persist_reported_limits().await.unwrap();
        let restored_snapshot = crate::state::load_snapshot(&path).unwrap();
        assert!(restored_snapshot.accounts.iter().any(|account| {
            account.id == leased
                && matches!(
                    account.readiness,
                    vapor_proto::AccountReadiness::Limited { .. }
                )
        }));
        let mut restored = state.account(&leased).await.unwrap();
        restored.readiness = vapor_proto::AccountReadiness::Ready;
        state.upsert_account(restored).await.unwrap();
        assert!(accept_once(&state, &writer, &first, &mut effect).is_ok());
        assert!(effect.is_none());
        assert_eq!(
            state.account(&leased).await.unwrap().readiness,
            vapor_proto::AccountReadiness::Ready
        );

        // The same ID cannot create an effect from a different request body.
        assert!(accept_once(&state, &writer, &limit(&leased, "other"), &mut effect).is_ok());
        assert!(effect.is_none());

        // Losing the sign-in is a refusal by this login, with no quota cooldown.
        let reason = vapor_providers::interrupted::CLAUDE_SIGN_IN_EXPIRED;
        state
            .note_limit_seen(&owner, &unrelated, provider, reason)
            .await
            .unwrap();
        assert_eq!(
            state.account(&unrelated).await.unwrap().readiness,
            vapor_proto::AccountReadiness::Ready
        );
        state
            .note_limit_seen(&owner, &leased, provider, reason)
            .await
            .unwrap();
        assert_eq!(
            state.account(&leased).await.unwrap().readiness,
            vapor_proto::AccountReadiness::SignedOut
        );
        let key = format!("{}{}", crate::claude_login::KEY_PREFIX, leased.0);
        let db = state.vapor_store().unwrap();
        let item = db.unresolved_notification(&key).unwrap().unwrap();
        assert_eq!(item.content.need, vapor_notify::Need::Auth);
        state.note_claude_logins(vec![(leased.clone(), None)]).await;
        assert!(db.unresolved_notification(&key).unwrap().is_some());
        let mut back = state.account(&leased).await.unwrap();
        back.readiness = vapor_proto::AccountReadiness::Ready;
        state.upsert_account(back).await.unwrap();
        state.note_claude_logins(vec![(leased.clone(), None)]).await;
        assert!(db.unresolved_notification(&key).unwrap().is_none());

        // A provider hold outlasts a stale renewal or sign-out report.
        let hold = vapor_providers::interrupted::CLAUDE_ACCOUNT_HELD;
        let appeal = format!("usage-provider-hold:{}", leased.0);
        let prior = state.account(&leased).await.unwrap();
        let history = state.quota_history(Some(&leased), 0).unwrap().marks;
        for message in [hold, hold, reason] {
            state
                .note_limit_seen(&owner, &leased, provider, message)
                .await
                .unwrap();
            state
                .note_claude_logins(vec![(leased.clone(), Some(DaemonState::now_secs().into()))])
                .await;
            let row = state.account(&leased).await.unwrap();
            assert!(vapor_providers::interrupted::account_held(&row));
            assert!(!crate::auto_claim::unattended_allowed(&row));
            assert_eq!(row.usage, prior.usage);
            assert_eq!(
                state.quota_history(Some(&leased), 0).unwrap().marks,
                history
            );
            assert!(db.unresolved_notification(&key).unwrap().is_none());
            let item = db.unresolved_notification(&appeal).unwrap().unwrap();
            assert_eq!(item.content.need, vapor_notify::Need::Error);
            assert_eq!(item.content.body.as_deref(), Some(hold));
            let actions = item.content.request.unwrap().actions;
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0].label, "Dismiss");
        }
        state.upsert_account(prior).await.unwrap();
        let row = state.unhold_account(&leased).await.unwrap().unwrap();
        assert!(vapor_providers::interrupted::account_held(&row));
    }

    fn accepted(state: &DaemonState, writer: &Writer, report: &[u8]) -> Value {
        match accept(state, writer, report) {
            Ok(answer) => answer,
            Err(Refusal(status, message)) => panic!("{status}: {message}"),
        }
    }

    #[test]
    fn blocked_logins_do_not_count_as_session_limits() {
        use vapor_providers::interrupted::{
            ANTIGRAVITY_SIGN_IN_EXPIRED, CLAUDE_ACCOUNT_HELD, CLAUDE_NO_ACCESS,
            CLAUDE_SIGN_IN_EXPIRED, CODEX_SIGN_IN_EXPIRED,
        };
        let (_dir, state) = file_state("blocked-login-history");
        for (i, (provider, reason)) in [
            (ProviderKind::Claude, CLAUDE_SIGN_IN_EXPIRED),
            (ProviderKind::Codex, CODEX_SIGN_IN_EXPIRED),
            (ProviderKind::Antigravity, ANTIGRAVITY_SIGN_IN_EXPIRED),
            (ProviderKind::Claude, CLAUDE_ACCOUNT_HELD),
            (ProviderKind::Claude, CLAUDE_NO_ACCESS),
        ]
        .into_iter()
        .enumerate()
        {
            let event = PoolEvent::LimitHit {
                session_id: SessionId(format!("s{i}")),
                account_id: AccountId(format!("{}:a", provider.as_str())),
                provider,
                reason: reason.into(),
                resolved_by_reset: false,
            };
            let wire = body(&format!("blocked-{i}"), "harness.limit.reached", &event);
            accepted(&state, &Writer::Person, &wire);
        }
        let history = state.quota_history(None, 0).unwrap();
        assert_eq!(history.session_limits.unwrap().total, 0);
    }

    #[tokio::test]
    async fn repeated_limit_reports_and_a_later_answer_reach_one_history_row() {
        let (dir, state) = file_state("limit-history");
        let task = adopt(&state).await;
        let session = SessionId("s1".into());
        let now = DaemonState::now_secs();
        let mut progress = vapor_proto::LimitProgress {
            seen_at_secs: now - 30,
            ..Default::default()
        };
        let send = |id: &str, event: PoolEvent, progress: &vapor_proto::LimitProgress| {
            let kind = vapor_events::map::from_pool_event(&event, None)[0].event_type;
            let mut wire = json!({"id":id, "type":kind, "event":event});
            wire["event"]["limit_progress"] = json!(progress);
            accepted(&state, &Writer::Person, wire.to_string().as_bytes());
        };
        for id in ["first", "first", "repeat"] {
            send(
                id,
                PoolEvent::LimitHit {
                    session_id: session.clone(),
                    account_id: AccountId("claude:a".into()),
                    provider: ProviderKind::Claude,
                    reason: "limit".into(),
                    resolved_by_reset: false,
                },
                &progress,
            );
        }
        let db = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
        let count = |condition: &str| {
            db.query_row(
                &format!("SELECT count(*) FROM session_limit_history WHERE {condition}"),
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
        };
        // A rejected candidate attempt does not mean the session waited for room.
        send(
            "attempt-rejected",
            PoolEvent::SwitchAttemptRejected(vapor_proto::SwitchAttemptRejected {
                session_id: session.clone(),
                swap_epoch: vapor_proto::SwapEpoch(0),
                attempt: 1,
                from_account: AccountId("claude:a".into()),
                from_provider: ProviderKind::Claude,
                account_id: AccountId("claude:b".into()),
                provider: ProviderKind::Claude,
                stage: vapor_proto::SwitchAttemptStage::Admission,
                reason: vapor_proto::SwitchAttemptReason::Limited,
                question: None,
                elapsed_ms: 1_500,
                at_secs: now - 26,
                same_conversation: Some(true),
                opening_history: Some(false),
                screen: Some(vapor_proto::SwitchScreenState::LimitDialog),
                blocker: Some(vapor_proto::SwitchAttemptBlocker::Dialog),
                has_text: Some(true),
                frame_complete: Some(true),
                drawn_since_resize: Some(true),
                exit_code: None,
            }),
            &progress,
        );
        assert_eq!(count("action = 'waited'"), 0);
        // A client that did not start is no wait. Nobody with room is one.
        for (why, waited) in [
            (SwitchMissedWhy::NotStarted, 0),
            (SwitchMissedWhy::NoRoom, 1),
        ] {
            send(
                &format!("missed-{waited}"),
                PoolEvent::SwitchMissed(vapor_proto::SwitchMissed {
                    session_id: session.clone(),
                    account_id: AccountId("claude:a".into()),
                    provider: ProviderKind::Claude,
                    to_account: None,
                    why,
                    at_secs: now - 25,
                }),
                &progress,
            );
            assert_eq!(count("action = 'waited'"), waited);
        }
        send(
            "move",
            PoolEvent::HandoffCommitted(vapor_proto::HandoffReceipt {
                session_id: session.clone(),
                swap_epoch: vapor_proto::SwapEpoch(1),
                from_account: AccountId("claude:a".into()),
                to_account: AccountId("claude:b".into()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: now - 20,
                reason: None,
            }),
            &progress,
        );
        assert_eq!(count("action = 'moved' AND outcome IS NULL"), 1);
        let limits = || {
            state
                .quota_history(None, now - 30)
                .unwrap()
                .session_limits
                .unwrap()
        };
        let pending = limits();
        assert_eq!(pending.went_on_without_you, 0);
        assert_eq!(pending.exceptions[0].task_id, Some(task));
        progress.first_answer_at_secs = Some(now - 10);
        send(
            "answer",
            PoolEvent::SessionStatus {
                session_id: session,
                activity: vapor_proto::SessionActivity::Working,
                attention: None,
                detail: None,
            },
            &progress,
        );
        assert_eq!(count("outcome = 'went_on'"), 1);
        assert_eq!(count("1"), 1);
        let settled = limits();
        assert_eq!((settled.total, settled.went_on_without_you), (1, 1));
        assert!(settled.exceptions.is_empty());
    }

    /// A closed pane takes the wrapper away before it can report its end.
    #[tokio::test]
    async fn a_limit_ends_with_a_session_whose_program_is_gone() {
        use vapor_proto::pool_governor::LimitOutcome;
        let (_dir, state) = file_state("limit-of-a-closed-pane");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        for (session, pid) in [("s1", gone.id()), ("s2", std::process::id())] {
            let request = AdoptSessionRequest {
                native_session_id: None,
                pid,
                // The daemon only watches the programs of its own Mac.
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                rex_session: None,
                rex_block: None,
            };
            state.adopt_session(request).await.unwrap();
            let event = PoolEvent::LimitHit {
                session_id: SessionId(session.into()),
                account_id: AccountId("claude:a".into()),
                provider: ProviderKind::Claude,
                reason: "limit".into(),
                resolved_by_reset: false,
            };
            let id = format!("limit-{session}");
            let wire = body(&id, "harness.limit.reached", &event);
            accepted(&state, &Writer::Person, &wire);
        }
        assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
        let limits = state
            .quota_history(None, 0)
            .unwrap()
            .session_limits
            .unwrap();
        let mut ends: Vec<_> = (limits.exceptions.iter())
            .map(|limit| (limit.session_id.as_str(), limit.outcome))
            .collect();
        ends.sort_by_key(|(session, _)| *session);
        assert_eq!(
            ends,
            [("s1", LimitOutcome::Closed), ("s2", LimitOutcome::Pending)]
        );
    }

    // Each of the seven kinds: when the store does not take the log append, the report
    // is answered 503 and not marked applied; its repeat records the log event once,
    // under the session record it was applied to, and changes and broadcasts nothing
    // again. A third copy changes nothing at all.
    #[tokio::test]
    async fn a_report_the_log_did_not_take_is_refused_and_its_repeat_only_records_it() {
        let (dir, state) = file_state("unlogged");
        adopt(&state).await;
        let session = SessionId("s1".into());
        let account = AccountId("claude:a".into());
        let kinds = [
            started(),
            PoolEvent::SessionStatus {
                session_id: session.clone(),
                activity: vapor_proto::SessionActivity::Working,
                attention: None,
                detail: None,
            },
            PoolEvent::SessionTitle {
                session_id: session.clone(),
                title: "t".into(),
            },
            PoolEvent::LimitHit {
                session_id: session.clone(),
                account_id: account.clone(),
                provider: ProviderKind::Claude,
                reason: "limit".into(),
                resolved_by_reset: false,
            },
            PoolEvent::HandoffCommitted(vapor_proto::HandoffReceipt {
                session_id: session.clone(),
                swap_epoch: vapor_proto::SwapEpoch(1),
                from_account: account.clone(),
                to_account: AccountId("claude:b".into()),
                to_provider: ProviderKind::Claude,
                committed_at_secs: 2,
                reason: None,
            }),
            PoolEvent::ApprovalUpdated(vapor_proto::ApprovalRecord {
                approval_id: "s1/1".into(),
                session_id: session.clone(),
                provider: ProviderKind::Claude,
                account_id: account.clone(),
                kind: vapor_proto::ApprovalActionKind::Command,
                summary: "cargo test".into(),
                client_reason: None,
                cwd: "/w".into(),
                state: vapor_proto::ApprovalState::Approved,
                judge: None,
                rationale: Some("Runs the tests.".into()),
                withdrawn_on: None,
                requested_at_secs: 1,
                decided_at_secs: Some(2),
            }),
            PoolEvent::SessionEnded {
                session_id: session,
                account_id: account,
                provider: ProviderKind::Claude,
                cwd: "/w".into(),
                exit_code: 1,
                transcript_path: None,
                duration_secs: 3,
            },
        ];
        let mut rx = state.subscribe();
        for (n, event) in kinds.iter().enumerate() {
            let event_type = vapor_events::map::from_pool_event(event, None)[0].event_type;
            let id = format!("k{n}");
            let report = body(&id, event_type, event);
            let subject = format!("session/{}", state.list_tasks()[0].id);
            let other = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
            // The store refuses every append at once while the table is away, as it
            // refuses one it could not make within its wait.
            other
                .execute_batch("CREATE TRIGGER refuse_append BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'fixture append failure'); END")
                .unwrap();
            let refused = accept(&state, &Writer::Person, &report);
            assert!(
                matches!(refused, Err(Refusal(StatusCode::SERVICE_UNAVAILABLE, _))),
                "{event_type}"
            );
            let applied = broadcasts(&mut rx);
            // `log.lost` counts the report once, however often its repeats fail, and
            // takes it back when a repeat records it.
            let n = vapor_events::map::from_pool_event(event, None).len() as u64;
            let lost = state.event_log().lost().0;
            assert!(lost >= n, "{event_type}");
            assert!(accept(&state, &Writer::Person, &report).is_err());
            assert_eq!(
                state.event_log().lost().0,
                lost,
                "{event_type}: counted twice"
            );
            other.execute_batch("DROP TRIGGER refuse_append").unwrap();
            drop(other);
            accepted(&state, &Writer::Person, &report);
            assert_eq!(
                state.event_log().lost().0,
                lost - n,
                "{event_type}: counted after it was recorded"
            );
            assert_eq!(broadcasts(&mut rx), 0, "{event_type}: applied again");
            accepted(&state, &Writer::Person, &report);
            let rows = logged(&dir, &format!("report/s1/{id}"));
            assert_eq!(rows.len(), 1, "{event_type}: {rows:?}");
            assert_eq!(rows[0].0, event_type);
            assert_eq!(rows[0].1, "internal");
            // Filed under the record it was applied to, also once a session's ending
            // removed that record.
            if event_type.starts_with("session.") {
                assert_eq!(rows[0].2, subject, "{event_type}");
            }
            assert_eq!(broadcasts(&mut rx), 0, "{event_type}");
            let _ = applied;
        }
        // The session ended: its record went once, when the report was first applied.
        assert!(state.list_tasks().is_empty());
        // The approval stays readable by the wrapper's session id.
        let approvals = state.session_approvals("s1").unwrap();
        assert_eq!(approvals.len(), 1);
        assert_eq!(approvals[0].state, vapor_proto::ApprovalState::Approved);
    }

    // When the store cannot say whether it holds a report, the report is refused with
    // 503 and nothing is applied or broadcast.
    #[tokio::test]
    async fn a_report_is_refused_when_the_store_cannot_be_asked() {
        let (dir, state) = file_state("unasked");
        let mut rx = state.subscribe();
        accepted(
            &state,
            &Writer::Person,
            &body("r1", "session.started", &started()),
        );
        let first = broadcasts(&mut rx);
        vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db"))
            .unwrap()
            .execute_batch("DROP TABLE event_ids;")
            .unwrap();
        let ended = PoolEvent::SessionEnded {
            session_id: SessionId("s1".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 1,
            transcript_path: None,
            duration_secs: 3,
        };
        assert!(matches!(
            accept(
                &state,
                &Writer::Person,
                &body("r2", "session.ended", &ended)
            ),
            Err(Refusal(StatusCode::SERVICE_UNAVAILABLE, _))
        ));
        assert_eq!((first > 0, broadcasts(&mut rx)), (true, 0));
    }

    // A report sent with the local token is the person's, for any kind and any
    // session, and is recorded `internal`. It is answered with the session's tokens
    // only when the session has none, or when it repeats the report they were issued
    // to; any other report of the person's for that session is applied without them.
    #[tokio::test]
    async fn the_person_gets_a_sessions_tokens_only_once_and_reports_any_kind() {
        let (dir, state) = file_state("person");
        let first = accepted(
            &state,
            &Writer::Person,
            &body("r1", "session.started", &started()),
        );
        let pair = tokens_of(&first).expect("the first report gets the pair");
        let again = accepted(
            &state,
            &Writer::Person,
            &body("r1", "session.started", &started()),
        );
        assert_eq!(
            tokens_of(&again),
            Some(pair.clone()),
            "a repeat gets it again"
        );
        let ended = |session: &str| PoolEvent::SessionEnded {
            session_id: SessionId(session.into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 1,
            transcript_path: None,
            duration_secs: 3,
        };
        let other = accepted(
            &state,
            &Writer::Person,
            &body("r2", "session.ended", &ended("s1")),
        );
        assert_eq!(
            tokens_of(&other),
            None,
            "another report of the session gets none"
        );
        let rows = logged(&dir, "report/s1/r2");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].0.as_str(), rows[0].1.as_str()),
            ("session.ended", "internal")
        );
        // A session with no pair yet: the person's first report of it, whatever its
        // kind, gets one and is recorded `internal`.
        let fresh = accepted(
            &state,
            &Writer::Person,
            &body("r1", "session.ended", &ended("s2")),
        );
        assert!(tokens_of(&fresh).is_some());
        assert_eq!(logged(&dir, "report/s2/r1")[0].1, "internal");
    }
}
