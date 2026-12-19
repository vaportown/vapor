// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Inspect the calling session without reading its messages, probing a login,
//! waking the summary queue, or borrowing the person's client.
use super::{DaemonState, Guard};
use crate::tokens::Writer;
use axum::{
    Extension, Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use vapor_proto::{
    TaskRecord, TaskState,
    chapters::{SessionSummaryCheck, SummaryGate, SummaryObservation},
};
use vapor_store::mission_effects::automatic::Work;

#[derive(Default)]
pub(crate) struct Checks(Mutex<VecDeque<Observation>>);

struct Observation {
    record: String,
    wrapper: String,
    conversation: String,
    revision: u64,
    result: SummaryObservation,
}

impl Checks {
    // A host restart drops the reports. Bound the list even if every
    // conversation is different and a client never inspects the results.
    pub(super) fn note(
        &self,
        job: &Work,
        wrapper: &str,
        conversation: &str,
        result: SummaryObservation,
    ) {
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|r| r.record != job.record);
        if recent.len() == 64 {
            recent.pop_front();
        }
        recent.push_back(Observation {
            record: job.record.clone(),
            wrapper: wrapper.to_owned(),
            conversation: conversation.to_owned(),
            revision: job.policy.revision(),
            result,
        });
    }

    fn result(
        &self,
        task: &TaskRecord,
        wrapper: &str,
        revision: u64,
    ) -> Option<SummaryObservation> {
        let native = task.facets.get(vapor_proto::NATIVE_SESSION_FACET)?;
        if native["provider"] != task.provider.as_str() {
            return None;
        }
        let conversation = vapor_app_core::presenter::trail_session_id(
            task.provider.as_str(),
            native["id"].as_str()?,
        )?;
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find_map(|r| {
                (r.record == task.id
                    && r.wrapper == wrapper
                    && r.revision == revision
                    && r.conversation == conversation)
                    .then_some(r.result)
            })
    }
}

// spec[impl helper.vendor-setting] spec[impl summary.turn.automatic]
pub(super) async fn read(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, StatusCode> {
    if uri.query().is_some()
        || !body.is_empty()
        || headers.contains_key("vapor-acting-session")
        || headers.get_all(header::AUTHORIZATION).iter().count() != 1
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let writer = guard.authenticated_writer(&headers).map_err(|e| e.0)?;
    let Writer::Session { session } = &writer else {
        return Err(StatusCode::FORBIDDEN);
    };
    let live = |t: &TaskRecord| {
        t.host_id.as_ref() == Some(state.host_id())
            && t.session_id.as_ref().is_some_and(|s| s.0 == *session)
            && !matches!(t.state, TaskState::Exited | TaskState::Failed)
    };
    let record = state
        .task_id_for_session(session)
        .filter(|id| state.with_approval_task(id, live) == Some(true))
        .ok_or(StatusCode::FORBIDDEN)?;
    let db = state
        .vapor_store()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let host = state.host_id().0.clone();
    let policy =
        crate::blocking::run(move || db.auto_summary_status(&host, DaemonState::now_secs()))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    // Recheck after the database read. Borrow the binding in place so
    // even large prompts and unrelated facets stay out of the check.
    if guard.authenticated_writer(&headers).ok().as_ref() != Some(&writer)
        || state.task_id_for_session(session).as_ref() != Some(&record)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let report = state
        .with_approval_task(&record, |task| {
            if !live(task) {
                return None;
            }
            let gate = policy.gate(task.provider.as_str());
            let last_check = match gate {
                SummaryGate::Off | SummaryGate::OutsideScope => SummaryObservation::Unknown,
                _ => state
                    .summary_checks()
                    .result(task, session, policy.revision())
                    .unwrap_or_default(),
            };
            Some(SessionSummaryCheck { gate, last_check })
        })
        .flatten()
        .ok_or(StatusCode::FORBIDDEN)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report)).into_response())
}

// spec[verify summary.turn.automatic] spec[verify helper.vendor-setting]
#[tokio::test]
async fn a_summary_check_belongs_to_one_wrapper_conversation_and_policy() {
    use vapor_proto::{
        AccountId, AdoptSessionRequest, NATIVE_SESSION_FACET, ProviderKind, SessionId,
    };

    const NATIVE: &str = "11111111-1111-1111-1111-111111111111";
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let policy = db.set_auto_summary(host, "all", 20, 2, 1).unwrap();
    let mut task = state
        .adopt_session(AdoptSessionRequest {
            pid: 0,
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("test-session".into()),
            account_id: AccountId("codex:fixture".into()),
            provider: ProviderKind::Codex,
            cwd: home.path().display().to_string(),
            rex_session: None,
            rex_block: None,
            native_session_id: Some(NATIVE.into()),
        })
        .await
        .unwrap();
    let checks = state.summary_checks();
    let mut work = db
        .next_summary(host, DaemonState::now_secs())
        .unwrap()
        .unwrap();
    assert_eq!(work.record, task.id);
    let conversation = vapor_app_core::presenter::trail_session_id("codex", NATIVE).unwrap();
    let rev = policy.revision();
    let result = |task: &TaskRecord| checks.result(task, "test-session", rev);
    assert_eq!(result(&task), None);
    for report in [
        SummaryObservation::WaitingForModel,
        SummaryObservation::Summarized,
    ] {
        checks.note(&work, "test-session", &conversation, report);
        assert_eq!(result(&task), Some(report));
    }
    assert_eq!(checks.result(&task, "another-wrapper", rev), None);
    assert_eq!(Checks::default().result(&task, "test-session", rev), None);
    let disabled = db.set_auto_summary(host, "off", 0, 0, 2).unwrap();
    let returned = db.set_auto_summary(host, "all", 20, 2, 3).unwrap();
    for policy in [disabled, returned] {
        assert_eq!(
            checks.result(&task, "test-session", policy.revision()),
            None
        );
    }
    let original = task.clone();
    task.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["id"] =
        "22222222-2222-2222-2222-222222222222".into();
    assert_eq!(result(&task), None);
    let mut other = original.clone();
    other.id.push_str("-other");
    assert_eq!(result(&other), None);
    for i in 0..64 {
        work.record = format!("other-{i}");
        checks.note(
            &work,
            "test-session",
            &conversation,
            SummaryObservation::EarlierConversation,
        );
    }
    assert_eq!(result(&original), None);
    assert_eq!(checks.0.lock().unwrap().len(), 64);
}
