// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Starts sessions and brings their panes forward.

use super::{No, Reply};
use crate::rex_link::{self, NewPane, Opened, OurGroup};
use crate::state::DaemonState;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;
use vapor_core::dispatch::check_direct_prompt;
use vapor_core::naming::{tidy_title, title_from_intent};
pub(crate) use vapor_proto::dispatch::Started;
use vapor_proto::home::{Choice, Client, Effort, Family, HomeReply, Refusal, Role};
use vapor_proto::missions::{self, mission_of};
use vapor_proto::{ProviderKind, TaskOrigin, TaskRecord, TaskState};
use vapor_providers::mission_receipts;
use vapor_search::history::scrub;

/// A session to start in the background.
#[derive(Debug, Clone)]
pub(crate) struct NewSession {
    /// The same key never starts two sessions. The session takes it as its ID.
    pub(crate) key: String,
    pub(crate) prompt: String,
    /// Absent: the prompt gives the title.
    pub(crate) title: Option<String>,
    pub(crate) family: Family,
    pub(crate) effort: Option<Effort>,
    /// An absolute path.
    pub(crate) folder: String,
    /// The mission it works for. It opens in the Missions group.
    pub(crate) mission: Option<(String, Role)>,
}

/// Whether the client of a start ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Settled {
    Started(String),
    /// It never ran, and it never will.
    Never,
}

/// Why a session's pane went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ended {
    Closed,
    /// The person closed the whole Rex session it was in.
    GroupClosed,
    /// The client ended by itself. The record's state says whether it failed.
    Exited,
    /// The Rex server went away.
    Lost,
}

/// Absent while the session's pane is open.
pub(crate) fn ended(task: &TaskRecord) -> Option<Ended> {
    serde_json::from_value(task.facets.get("vapor.ended")?.clone()).ok()
}

/// Starts a session in the background. The same `key` never starts two.
pub(crate) async fn start(
    state: &DaemonState,
    key: String,
    prompt: String,
    family: Family,
    choice: Choice,
) -> Reply {
    let home = || state.effective_home_dir().to_string_lossy().into_owned();
    let new = NewSession {
        key,
        prompt,
        title: None,
        family,
        effort: choice.effort,
        folder: choice.folder.unwrap_or_else(home),
        mission: None,
    };
    let id = begin(state, new).await?;
    Ok(HomeReply::Started { id })
}

/// Brings a session's pane forward, or reopens a closed session. `from` is the Rex block that
/// shows Vapor's screen.
pub(crate) async fn open(_state: &DaemonState, _session: String, _from: Option<String>) -> Reply {
    Err(No::not_built())
}

/// Returns the session's ID once its record is written and Rex has the request. An error means
/// that nothing started and nothing will.
pub(crate) async fn begin(state: &DaemonState, new: NewSession) -> Result<String, No> {
    let state = state.clone();
    // A start goes on when the screen that asked for it is gone.
    let begun = crate::spawn_background(async move {
        let id = session_id(&new.key);
        let _turn = state.session_turn().lock().await;
        let known = state.get_task(&id);
        if known.as_ref().is_some_and(TaskRecord::has_launch_evidence) {
            return Ok(id);
        }
        let task = record(&state, id, new).await?;
        rex_link::ready(&state).await?;
        if known.is_some() {
            // Rex refused the first try. The person may have changed the prompt since.
            let again = |known: &mut TaskRecord| known.clone_from(&task);
            state.change_session(&task.id, again).await;
        } else if let Err(error) = state.add_session(task.clone()).await {
            eprintln!("vapord: could not write a session: {error}");
            let say = "Vapor couldn't save the new session.";
            return Err(No::new(Refusal::Failed, say));
        }
        launch(&state, &task).await?;
        Ok(task.id)
    });
    let failed = |_| {
        Err(No::new(
            Refusal::Failed,
            "Vapor couldn't start the session.",
        ))
    };
    begun.await.unwrap_or_else(failed)
}

/// The wrapper keeps a file with the session's ID as its name, so another kind of key becomes
/// a number.
fn session_id(key: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if (1..=100).contains(&key.len()) && key.bytes().all(plain) {
        return key.to_owned();
    }
    let digest = Sha256::digest(key);
    let digits: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("task-{digits}")
}

async fn record(state: &DaemonState, id: String, new: NewSession) -> Result<TaskRecord, No> {
    let folder = Path::new(&new.folder);
    if !folder.is_absolute() || !folder.is_dir() {
        let say = format!("There is no folder {}.", new.folder);
        return Err(No::new(Refusal::Failed, say));
    }
    if new.prompt.trim().is_empty() {
        return Err(No::new(Refusal::Failed, "Type a prompt first."));
    }
    check_direct_prompt(&new.prompt).map_err(|why| No::new(Refusal::Failed, why))?;
    let project = folder.file_name().unwrap_or(folder.as_os_str());
    let project = project.to_string_lossy().into_owned();
    // Rex shows the title, and a prompt may begin with a key or a password.
    let words = scrub(new.title.as_ref().unwrap_or(&new.prompt));
    let words = state.checked_name_text(words).await.unwrap_or_default();
    let title = match new.title {
        Some(_) => tidy_title(&words),
        None => title_from_intent(&words),
    };
    let started = Started {
        family: new.family,
        effort: new.effort,
    };
    let mut facets = std::collections::BTreeMap::from([
        (Started::FACET.to_owned(), json!(started)),
        // The model belongs to one client, so the wrapper stays with it.
        ("vapor.initial_provider".to_owned(), true.into()),
    ]);
    if let Some((mission, role)) = &new.mission {
        facets.insert(missions::FACET.into(), missions::facet(mission, *role));
    }
    let now = DaemonState::now_secs();
    Ok(TaskRecord {
        id,
        title: title.unwrap_or_else(|| project.clone()),
        prompt: new.prompt,
        provider: match new.family.client() {
            // A record can't name OpenCode. Its family does.
            Client::Claude | Client::OpenCode => ProviderKind::Claude,
            Client::Codex => ProviderKind::Codex,
            Client::Antigravity => ProviderKind::Antigravity,
        },
        cwd: new.folder,
        project,
        rex_session: String::new(),
        rex_window: None,
        rex_block: None,
        account_id: None,
        session_id: None,
        pid: None,
        state: TaskState::Launching,
        headline: String::new(),
        created_at_secs: now,
        updated_at_secs: now,
        host_id: Some(state.host_id().clone()),
        tier: None,
        model: None,
        attention: None,
        origin: TaskOrigin::Dispatch,
        facets,
    })
}

/// Opens the pane of a session whose record is written. Its key is the session's ID, so Rex
/// opens one pane even when Vapor asks again after a lost answer.
async fn launch(state: &DaemonState, task: &TaskRecord) -> Result<(), No> {
    let (home, id) = (state.effective_home_dir(), task.id.clone());
    let allowed = crate::blocking::run(move || mission_receipts::allow(&home, &id)).await;
    // Its wrapper is running.
    if matches!(allowed, Ok(Ok(false))) {
        return Ok(());
    }
    let client = match Started::of(task) {
        Some(started) => started.family.client(),
        None => match task.provider {
            ProviderKind::Claude => Client::Claude,
            ProviderKind::Codex => Client::Codex,
            ProviderKind::Antigravity => Client::Antigravity,
        },
    };
    let client = match client {
        Client::Claude => "claude",
        Client::Codex => "codex",
        Client::Antigravity => "agy",
        Client::OpenCode => "opencode",
    };
    let pane = NewPane {
        key: task.id.clone(),
        group: match mission_of(task) {
            Some(_) => OurGroup::Missions,
            None => OurGroup::Sessions,
        },
        title: task.title.clone(),
        folder: task.cwd.clone(),
        command: state.rex_client().session_command(&task.id, client),
    };
    let opened = rex_link::open(state, pane).await;
    let change = |task: &mut TaskRecord| match &opened {
        // The wrapper may have told Vapor first.
        Ok(Opened::Pane { group, block }) if task.rex_block.is_none() => {
            task.rex_session.clone_from(group);
            task.rex_block = Some(block.clone());
        }
        Ok(_) => {}
        Err(_) => {
            task.state = TaskState::Failed;
            task.headline = "Rex didn't open a pane.".into();
        }
    };
    state.change_session(&task.id, change).await;
    opened.map(drop)
}

/// Finds out whether the start with this key ran, and stops one that hasn't.
pub(crate) async fn settle(_state: &DaemonState, _key: &str) -> Settled {
    Settled::Never
}

/// Opens a new pane that continues a session's conversation, and sends `prompt` first. It
/// changes nothing when the session's pane is open.
pub(crate) async fn reopen(
    _state: &DaemonState,
    _session: &str,
    _key: &str,
    _prompt: Option<String>,
) -> Result<String, No> {
    Err(No::not_built())
}

/// Closes a session's pane, also while it works.
pub(crate) async fn close(_state: &DaemonState, _session: &str) -> Result<(), No> {
    Err(No::not_built())
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
