// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Context for the local client that opened a persistent browser tab.
//! A panel has already established the host, task and live wrapper binding.

use crate::state::{DaemonState, matches_source_project};
use axum::http::StatusCode;
use serde::Serialize;
use std::path::Path;
use vapor_proto::{
    TaskRecord, TaskState,
    panel::{Kind, Panel, Subject},
    session_views::display_label,
};
use vapor_store::panel::ResultPanel;

#[derive(Serialize)]
pub(super) struct Context {
    panel: Panel,
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mission_panel: Option<Subject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

fn current(state: &DaemonState, id: &str, session: &str) -> Option<TaskRecord> {
    let task = state.get_task(id)?;
    (task.host_id.as_ref() == Some(state.host_id())
        && task.session_id.as_ref()?.0 == session
        && !matches!(task.state, TaskState::Exited | TaskState::Failed)
        && state.task_id_for_session(session).as_ref() == Some(&task.id))
    .then_some(task)
}

// The enrolled wrapper, its session task and the host's launch record
// must agree. A client-provided ID or a matching project is insufficient.
fn current_pass(state: &DaemonState, session: &str) -> Option<String> {
    let task = current(state, session, session)?;
    let facet = task.facets.get("vapor.mission")?;
    if task.id != session || facet.get("run_id")?.as_str()? != session {
        return None;
    }
    Some(facet.get("mission_id")?.as_str()?.to_owned())
}

/// Resolve the subject again for every read or edit. The store checks the
/// active run, claim, settlement and checkpoint inside the panel transaction.
pub(super) async fn pass_panel(
    state: &DaemonState,
    session: &str,
    requested: Option<&Subject>,
    edit: Option<Panel>,
) -> Result<ResultPanel, StatusCode> {
    let host = state.host_id().0.clone();
    let mission = current_pass(state, session).ok_or(StatusCode::FORBIDDEN)?;
    let subject = Subject {
        host_id: host,
        kind: Kind::Mission,
        id: mission,
    };
    if !subject.valid() || requested.is_some_and(|target| target != &subject) {
        return Err(StatusCode::FORBIDDEN);
    }
    let db = state
        .vapor_store()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let run_id = session.to_owned();
    let pass = subject.clone();
    let reply = crate::blocking::run(move || {
        let Some(run) = db.mission_run(&pass.host_id, &run_id)? else {
            return Ok(ResultPanel::Denied);
        };
        if run.run.id != run_id || run.run.mission_id != pass.id || run.waits_for_mailbox() {
            return Ok(ResultPanel::Denied);
        }
        db.conversation_panel(&pass, Some(&run_id), edit)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    if current_pass(state, session).as_ref() != Some(&subject.id) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(reply)
}

fn label(text: &str) -> bool {
    display_label(text)
        && text.trim() == text
        && !text.contains(['/', '\\', '@', '?', '#', '='])
        && ![
            "vapor-session-",
            "vapor-wrapper-",
            "vapor-fuel-",
            "vapor-view-",
        ]
        .iter()
        .any(|prefix| text.contains(prefix))
        && vapor_store::scrub_text_secrets(text).1 == 0
}

async fn checked(state: &DaemonState, text: &str) -> Option<String> {
    if !label(text) {
        return None;
    }
    state
        .checked_name_text(text.to_owned())
        .await
        .ok()
        .filter(|checked| checked == text)
}

// The display title alone may be a prompt excerpt. Require independent
// evidence from the terminal that the session is showing this title.
fn displayed_title(state: &DaemonState, task: &TaskRecord) -> Option<String> {
    let raw = state.terminal_title_of(&task.id)?;
    let title = vapor_core::clean_terminal_title(&raw, &task.cwd)?;
    (title == task.title
        && title != task.project
        && !task.prompt.contains(&title)
        && vapor_core::naming::title_from_intent(&task.prompt).as_ref() != Some(&title)
        && vapor_core::make_pane_slug(vapor_core::extract_at_project(&task.prompt).1) != title)
        .then_some(title)
}

// Both dispatched and adopted tasks can use a plain folder as their
// project. Verify the single local repository before sharing its name.
async fn verified_project(state: &DaemonState, task: &TaskRecord) -> Option<String> {
    let project = checked(state, &task.project).await?;
    let src = state.effective_home_dir().join("src");
    let cwd = task.cwd.clone();
    crate::blocking::run(move || {
        let path = Path::new(&cwd);
        if !path.is_absolute() {
            return None;
        }
        matches_source_project(&src, &project, &path.canonicalize().ok()?).then_some(project)
    })
    .await
    .ok()?
}

// spec[impl field.agent.own-session-only]
pub(super) async fn read(
    state: &DaemonState,
    panel: Panel,
    session: &str,
) -> Result<Context, StatusCode> {
    let task = current(state, &panel.subject.id, session).ok_or(StatusCode::FORBIDDEN)?;
    let project = verified_project(state, &task).await;
    let title = if !task.facets.contains_key("vapor.mission")
        && let Some(title) = displayed_title(state, &task)
    {
        checked(state, &title).await
    } else {
        None
    };
    let mission_panel = if task.facets.contains_key("vapor.mission") {
        let ResultPanel::Ready(mission) = pass_panel(state, session, None, None).await? else {
            return Err(StatusCode::FORBIDDEN);
        };
        Some(mission.subject)
    } else {
        None
    };
    let latest = current(state, &panel.subject.id, session).ok_or(StatusCode::FORBIDDEN)?;
    if latest.facets.get("vapor.mission") != task.facets.get("vapor.mission")
        || latest.created_at_secs != task.created_at_secs
    {
        return Err(StatusCode::CONFLICT);
    }
    if latest.project != task.project || latest.cwd != task.cwd || latest.title != task.title {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Context {
        panel,
        session_id: session.to_owned(),
        mission_panel,
        project,
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn knowing_a_live_mission_and_pass_id_does_not_grant_its_tabs() {
        use serde_json::json;
        use vapor_proto::{AccountId, AdoptSessionRequest, ProviderKind, SessionId};

        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        let host = &state.host_id().0;
        let db = state.vapor_store().unwrap();
        let create = serde_json::from_value(json!({
            "host":host, "mission_id":"daily", "request_id":"start", "expected_revision":0,
            "action":{"kind":"create", "brief":{
                "title":"Review", "project":"sample", "cwd":home.path(), "instructions":"Check the guide",
                "work_class":"routine", "daily_microfuel":0, "capacity_microfuel":100,
                "estimate_microfuel":10, "wake":{"kind":"at", "at_secs":10}
            }}
        })).unwrap();
        db.mission_command(host, &create, 10).unwrap();
        let run = db.mission_admit(host, 10).unwrap().unwrap();
        assert!(db.mission_claim_launch(host, &run.id).unwrap());
        let target = Subject {
            host_id: host.clone(),
            kind: Kind::Mission,
            id: run.mission_id,
        };
        let ResultPanel::Ready(original) =
            db.conversation_panel(&target, Some(&run.id), None).unwrap()
        else {
            panic!("fixture requires an accessible active Mission")
        };
        let mut edited = original.clone();
        let mut session = target.clone();
        session.kind = Kind::Session;
        edited.tabs = Panel::initial(session).tabs;
        // Even reusing the active run ID as a wrapper ID cannot turn an
        // independently adopted session into the Mission's linked pass.
        for caller in ["unrelated", run.id.as_str()] {
            let other = state
                .adopt_session(AdoptSessionRequest {
                    pid: 0,
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId(caller.into()),
                    account_id: AccountId("claude:fixture".into()),
                    provider: ProviderKind::Claude,
                    cwd: home.path().display().to_string(),
                    rex_session: None,
                    rex_block: None,
                    native_session_id: None,
                })
                .await
                .unwrap();
            assert!(current(&state, &other.id, caller).is_some());
            assert_eq!(
                pass_panel(&state, caller, Some(&target), None).await,
                Err(StatusCode::FORBIDDEN)
            );
            assert_eq!(
                pass_panel(&state, caller, Some(&target), Some(edited.clone())).await,
                Err(StatusCode::FORBIDDEN)
            );
        }
        assert_eq!(
            db.conversation_panel(&target, Some(&run.id), None).unwrap(),
            ResultPanel::Ready(original)
        );
    }

    #[test]
    fn panel_context_omits_addresses_paths_credentials_and_hidden_controls() {
        assert!(label("Compare train routes"));
        for text in [
            "Mail someone@example.org",
            "/Users/dev/private",
            "https://example.org?token=example",
            "Bearer abcdefghijklmnopqrstuvwxyz",
            "vapor-session-fixture",
            "Hello\u{202e}there",
            "left\nright",
            &"a".repeat(97),
        ] {
            assert!(!label(text));
        }
    }
}
