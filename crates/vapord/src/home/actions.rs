// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Starts sessions and brings their panes forward.

use super::{No, Reply, models};
use crate::rex_link::{self, NewPane, Opened, OurGroup};
use crate::state::DaemonState;
use crate::state::rex_panes::{LABEL, given_labels, pane_label};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;
use vapor_core::dispatch::check_direct_prompt;
use vapor_core::naming::{tidy_title, title_from_intent};
pub(crate) use vapor_proto::dispatch::Started;
use vapor_proto::home::{Choice, Client, Effort, Family, HomeReply, Refusal, Role};
use vapor_proto::missions::{self, mission_of};
use vapor_proto::{
    LOST_FACET, NATIVE_SESSION_FACET, ProviderKind, RESUME_FACET, TaskOrigin, TaskRecord, TaskState,
};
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

/// The facet that says how a pane went away while the client in it still ran.
pub(crate) const ENDED: &str = "vapor.ended";

/// The facet with the key of a session's newest opening in Rex. Absent: the session's ID.
const OPENING: &str = "vapor.opening";

/// Absent while the session's pane is open.
pub(crate) fn ended(task: &TaskRecord) -> Option<Ended> {
    let noted = task.facets.get(ENDED);
    if let Some(ended) = noted.and_then(|ended| serde_json::from_value(ended.clone()).ok()) {
        return Some(ended);
    }
    if !matches!(task.state, TaskState::Exited | TaskState::Failed) {
        return None;
    }
    Some(if crate::tasks::is_closed(task) {
        Ended::Closed
    } else if task.facets.contains_key(LOST_FACET) {
        Ended::Lost
    } else {
        Ended::Exited
    })
}

/// Starts a session in the background. The same `key` never starts two.
pub(crate) async fn start(
    state: &DaemonState,
    key: String,
    prompt: String,
    family: Family,
    mut choice: Choice,
) -> Reply {
    let folder = choice.folder.take();
    let folder = folder.unwrap_or_else(|| models::last_folder(state));
    choice.folder = Some(folder.clone());
    let new = NewSession {
        key,
        prompt,
        title: None,
        family,
        effort: choice.effort,
        folder,
        mission: None,
    };
    let id = begin(state, new).await?;
    models::started(state, &choice);
    Ok(HomeReply::Started { id })
}

/// Brings a session's pane forward, or reopens a closed session. `from` is the Rex block that
/// shows Vapor's screen.
pub(crate) async fn open(state: &DaemonState, session: String, from: Option<String>) -> Reply {
    let task = state.get_task(&session).ok_or_else(unknown)?;
    rex_link::ready(state).await?;
    let block = if ended(&task).is_none() {
        let layout = rex_link::layout(state).unwrap_or_default();
        match task.rex_block {
            Some(block) if layout.pane(&block).is_some() => block,
            None if task.state == TaskState::Launching => {
                let say = "Rex hasn't opened this session's pane yet. Try again in a moment.";
                return Err(No::new(Refusal::Rex, say));
            }
            _ => return Err(outside()),
        }
    } else {
        let id = reopen(state, &session, &rex_link::random(), None).await?;
        let Some(block) = state.get_task(&id).and_then(|task| task.rex_block) else {
            return Ok(HomeReply::Done);
        };
        rex_link::appears(state, &block).await;
        block
    };
    rex_link::focus(state, &block, from.as_deref()).await?;
    Ok(HomeReply::Done)
}

fn outside() -> No {
    let say = "This session runs outside Rex. Find it in the terminal where you started it.";
    No::new(Refusal::Failed, say)
}

fn unknown() -> No {
    No::new(Refusal::Gone, "That session is gone.")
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
        let family = new.family;
        let mut task = record(&state, id, new).await?;
        if let Some(key) = known.as_ref().and_then(|known| known.facets.get(OPENING)) {
            task.facets.insert(OPENING.into(), key.clone());
        }
        // A model that is used up or signed out must not start as another one.
        models::launch(&state, family)?;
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
        launch(&state, &task, None).await?;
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
    }
    .unwrap_or_else(|| project.clone());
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
    let mut task = TaskRecord {
        id,
        title,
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
    };
    task.facets.insert(LABEL.into(), json!(given_labels(&task)));
    Ok(task)
}

/// Opens the pane of a session whose record is written. The record has the key, so Rex opens
/// one pane even when Vapor asks again after a lost answer.
async fn launch(state: &DaemonState, task: &TaskRecord, instead: Option<String>) -> Result<(), No> {
    let (home, id) = (state.effective_home_dir(), task.id.clone());
    let allowed = crate::blocking::run(move || mission_receipts::allow(&home, &id)).await;
    // Its wrapper is running.
    if matches!(allowed, Ok(Ok(false))) {
        return Ok(());
    }
    let started = Started::of(task).map(|started| started.family.client());
    let client = match (started, task.provider) {
        (Some(Client::OpenCode), _) => "opencode",
        // The conversation may have moved to another client since the start.
        (_, ProviderKind::Claude) => "claude",
        (_, ProviderKind::Codex) => "codex",
        (_, ProviderKind::Antigravity) => "agy",
    };
    let key = task.facets.get(OPENING).and_then(|key| key.as_str());
    let pane = NewPane {
        key: key.unwrap_or(&task.id).to_owned(),
        instead,
        group: match mission_of(task) {
            Some(_) => OurGroup::Missions,
            None => OurGroup::Sessions,
        },
        title: pane_label(task),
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
pub(crate) async fn settle(state: &DaemonState, key: &str) -> Settled {
    let id = session_id(key);
    let _turn = state.session_turn().lock().await;
    match state.get_task(&id) {
        Some(task) if task.has_launch_evidence() || !fence(state, &id).await => {
            Settled::Started(id)
        }
        Some(_) => {
            let never = |task: &mut TaskRecord| {
                task.state = TaskState::Failed;
                task.headline = "It never started.".into();
                // Rex may have opened a pane under the old key, and its wrapper stops at once.
                // The next try needs a pane of its own.
                task.facets
                    .insert(OPENING.into(), rex_link::random().into());
            };
            state.change_session(&id, never).await;
            Settled::Never
        }
        None => Settled::Never,
    }
}

/// Stops an opening whose client hasn't started. No: a client started.
async fn fence(state: &DaemonState, id: &str) -> bool {
    let (home, id) = (state.effective_home_dir(), id.to_owned());
    let stop = move || mission_receipts::fence(&home, &id);
    crate::blocking::run(stop).await.unwrap_or(false)
}

/// Opens a new pane that continues a session's conversation, and sends `prompt` first. A
/// session without a conversation starts again with its own prompt. It changes nothing when the
/// session's pane is open, or when the same `key` opened it before.
pub(crate) async fn reopen(
    state: &DaemonState,
    session: &str,
    key: &str,
    prompt: Option<String>,
) -> Result<String, No> {
    let (state, id, key) = (state.clone(), session.to_owned(), key.to_owned());
    let opened = crate::spawn_background(async move {
        let _turn = state.session_turn().lock().await;
        let task = state.get_task(&id).ok_or_else(unknown)?;
        let again = task.facets.get(OPENING).is_some_and(|last| *last == *key);
        if ended(&task).is_none() || (again && task.has_launch_evidence()) {
            return Ok(id);
        }
        rex_link::ready(&state).await?;
        let (home, name) = (state.effective_home_dir(), id.clone());
        let allowed = crate::blocking::run(move || mission_receipts::allow(&home, &name)).await;
        if matches!(allowed, Ok(Ok(false))) {
            let say = "This session is still closing. Try again in a minute.";
            return Err(No::new(Refusal::Failed, say));
        }
        let old = task.rex_block.clone();
        let change = |task: &mut TaskRecord| open_again(task, &key, prompt);
        state.change_session(&id, change).await;
        let task = state.get_task(&id).ok_or_else(unknown)?;
        launch(&state, &task, old).await?;
        Ok(id)
    });
    let failed = |_| {
        Err(No::new(
            Refusal::Failed,
            "Vapor couldn't reopen the session.",
        ))
    };
    opened.await.unwrap_or_else(failed)
}

fn open_again(task: &mut TaskRecord, key: &str, prompt: Option<String>) {
    let conversation = task.facets.get(NATIVE_SESSION_FACET);
    let resume = conversation.and_then(|known| {
        let (id, account) = (known["id"].as_str()?, known["account_id"].as_str()?);
        let mut resume = json!({"id": id, "account_id": account});
        if let Some(prompt) = prompt {
            resume["prompt"] = prompt.into();
        }
        Some(resume)
    });
    for facet in [RESUME_FACET, ENDED, LOST_FACET] {
        task.facets.remove(facet);
    }
    if let Some(resume) = resume {
        task.facets.insert(RESUME_FACET.into(), resume);
    }
    task.facets.insert(OPENING.into(), key.into());
    task.facets.insert(LABEL.into(), json!(given_labels(task)));
    task.state = TaskState::Launching;
    task.headline.clear();
    task.attention = None;
    task.pid = None;
    task.session_id = None;
    task.rex_block = None;
    task.rex_window = None;
    task.updated_at_secs = DaemonState::now_secs();
}

/// Closes a session's pane, also while it works. An error means that its client may still run.
pub(crate) async fn close(state: &DaemonState, session: &str) -> Result<(), No> {
    let _turn = state.session_turn().lock().await;
    let Some(task) = state.get_task(session) else {
        return Ok(());
    };
    let had_ended = ended(&task).is_some();
    // A pane that Rex opens late must not start a client.
    let stopped = fence(state, session).await;
    let mut closed = false;
    if let Some(block) = &task.rex_block {
        rex_link::ready(state).await?;
        if !had_ended {
            // Rex may have opened it a moment ago.
            rex_link::appears(state, block).await;
        }
        closed = rex_link::close(state, block).await?;
    }
    if !(had_ended || stopped || closed) {
        return Err(outside());
    }
    let closed = |task: &mut TaskRecord| {
        if ended(task).is_none() {
            task.facets.insert(ENDED.into(), json!(Ended::Closed));
        }
    };
    state.change_session(session, closed).await;
    Ok(())
}

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;
