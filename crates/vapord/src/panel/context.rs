// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Context for the local client that opened a persistent browser tab.
//! A panel has already established the host, task and live wrapper binding.

use crate::state::{DaemonState, matches_source_project};
use axum::http::StatusCode;
use serde::Serialize;
use std::path::Path;
use vapor_proto::{TaskRecord, TaskState, panel::Panel, session_views::display_label};

#[derive(Serialize)]
pub(super) struct Context {
    panel: Panel,
    session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
}

fn current(state: &DaemonState, panel: &Panel, session: &str) -> Option<TaskRecord> {
    let task = state.get_task(&panel.subject.id)?;
    (task.host_id.as_ref() == Some(state.host_id())
        && task.session_id.as_ref()?.0 == session
        && !matches!(task.state, TaskState::Exited | TaskState::Failed)
        && state.task_id_for_session(session).as_ref() == Some(&task.id))
    .then_some(task)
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
    let task = current(state, &panel, session).ok_or(StatusCode::FORBIDDEN)?;
    let project = verified_project(state, &task).await;
    let title = if !task.facets.contains_key("vapor.mission")
        && let Some(title) = displayed_title(state, &task)
    {
        checked(state, &title).await
    } else {
        None
    };
    let latest = current(state, &panel, session).ok_or(StatusCode::FORBIDDEN)?;
    if latest.project != task.project || latest.cwd != task.cwd || latest.title != task.title {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Context {
        panel,
        session_id: session.to_owned(),
        project,
        title,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
