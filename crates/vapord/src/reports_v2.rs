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

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use serde_json::{Value, json};
use vapor_proto::PoolEvent;

use crate::state::DaemonState;
use crate::tokens::Writer;

/// The largest report body the route reads. A report holds one event with a few
/// paths in it.
const MAX_BODY: usize = 64 * 1024;
/// The longest report id and wrapper session id a report may name.
const MAX_REPORT_ID: usize = 64;
const MAX_SESSION_ID: usize = 128;

/// The event types a wrapper reports, in the order a session produces them.
pub(crate) const REPORTED: [&str; 6] = [
    "session.started",
    "session.activity.changed",
    "session.titled",
    "harness.limit.reached",
    "session.switch.committed",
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
    body: Bytes,
) -> Response {
    // Applying a report appends to the log and may wait on the store, so it runs on
    // the blocking pool, never on an async worker.
    let done = crate::blocking::run(move || accept(&state, &writer, &body))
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
    id: String,
    session: String,
    event: PoolEvent,
}

fn visible(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_whitespace() || c.is_control())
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
        .filter(|id| {
            id.len() <= MAX_REPORT_ID
                && !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        })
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
            | PoolEvent::HandoffCommitted(_)
    );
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
    Ok(Report { id, session, event })
}

/// Applies a report once and answers. A report sent with the person's token is
/// answered with the session's wrapper and session tokens.
// spec[impl event.envelope.identity]
fn accept(state: &DaemonState, writer: &Writer, body: &[u8]) -> Result<Value, Refusal> {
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
    // repeat of a report the daemon applied is answered with the same pair.
    let pair = match writer {
        Writer::Person => Some(tokens.issue(&report.session).map_err(|e| {
            Refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("could not make a token: {e}"),
            )
        })?),
        _ => None,
    };
    // One report at a time, so two copies of one report cannot both be applied.
    {
        let _one = state.report_lock();
        let id = format!("report/{}/{}", report.session, report.id);
        let known = tokens.applied(&report.session, &report.id)
            || state.vapor_store().ok().is_some_and(|db| {
                db.event_id_known(vapor_events::DAEMON_SOURCE, &id)
                    .unwrap_or(false)
            });
        if !known {
            state.emit_report(report.event, &id);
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

    async fn adopted() -> DaemonState {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        state
            .adopt_session(AdoptSessionRequest {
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
            .unwrap();
        state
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

    // The log failed to record a report, so it holds no copy of its id; a repeat is
    // still not applied, because the daemon remembers what each session applied.
    #[tokio::test]
    async fn a_repeat_is_not_applied_when_the_log_lost_the_first() {
        let dir = std::env::temp_dir().join(format!("vapord-report-lost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state =
            DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
                .unwrap();
        let mut rx = state.subscribe();
        let report = body("r1", "session.started", &started());
        accept(&state, &Writer::Person, &report).ok().unwrap();
        rusqlite::Connection::open(dir.join("vapor.db"))
            .unwrap()
            .execute_batch("DELETE FROM event_ids; DELETE FROM events;")
            .unwrap();
        let first = broadcasts(&mut rx);
        accept(&state, &Writer::Person, &report).ok().unwrap();
        assert_eq!((first, broadcasts(&mut rx)), (1, 0));
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }
}
