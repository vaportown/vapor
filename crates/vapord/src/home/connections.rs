// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Named connections belong to the person starting one session from this screen.

use super::{No, actions};
use crate::state::DaemonState;
use serde_json::{Value, json};
use std::path::Path;
use vapor_core::contracts::connection_matches;
use vapor_proto::connection::{
    Bound, CONNECTION_FACET, FOLDER_FACET, Policy, SPACE_FACET, Selection,
};
use vapor_proto::home::{Choice, Choices, Client, Refusal, Target};
use vapor_proto::{
    NATIVE_SESSION_FACET, ProviderKind, RESUME_FACET, TaskRecord, is_conversation_id,
};
use vapor_providers::connections::{Projects, project_id, select};

/// The project watcher compares this entire view, including default-only edits.
pub(super) fn catalog(state: &DaemonState) -> Result<(Vec<Selection>, Projects, Policy), String> {
    let Some(catalog) = state.connection_catalog()? else {
        return Ok(Default::default());
    };
    Ok((
        catalog.connections.iter().map(Bound::selection).collect(),
        catalog.projects,
        catalog.policy,
    ))
}

pub(super) fn offer(state: &DaemonState, choices: &mut Choices) {
    // Read only local configuration. Neither the native profile nor credential references
    // travel to the screen. A stale copy in choices.json cannot grant a launch.
    let catalog = catalog(state);
    choices.connections_invalid = catalog.is_err();
    let (connections, projects, mut policy) = catalog.unwrap_or_default();
    if choices.connections_invalid {
        policy.managed = vapor_providers::connections::managed_file_present();
    }
    choices.connection_policy = policy;
    choices.connections = connections;
    choices.connection_projects = projects
        .into_iter()
        .filter_map(|(path, id)| Some((path.into_os_string().into_string().ok()?, id)))
        .collect();
}

pub(super) fn changed() -> No {
    No::new(
        Refusal::Changed,
        "The connection changed. Press Tab to review the connections.",
    )
}

fn refused(say: String) -> No {
    No::new(Refusal::Changed, say)
}

/// A project binding must also stop a subscription, mission, or OpenCode request.
pub(crate) fn unbound(state: &DaemonState, folder: &str) -> Result<(), No> {
    let Some(catalog) = state.connection_catalog().map_err(refused)? else {
        return Ok(());
    };
    catalog.allow_logins().map_err(refused)?;
    if let Some(id) = project_id(&catalog.projects, Path::new(folder)).map_err(refused)? {
        return Err(refused(format!(
            "Choose {id} for this folder. Press Tab to review connections."
        )));
    }
    Ok(())
}

pub(crate) async fn ordinary(state: &DaemonState, folder: &str) -> Result<(), No> {
    let (reader, folder) = (state.clone(), folder.to_owned());
    crate::blocking::run(move || unbound(&reader, &folder))
        .await
        .map_err(|_| changed())?
}

async fn resolve(
    state: &DaemonState,
    folder: &str,
    provider: ProviderKind,
    id: String,
) -> Result<(Bound, String), No> {
    let (home, folder) = (state.clients_home().ok_or_else(changed)?, folder.to_owned());
    crate::blocking::run(move || {
        let folder = Path::new(&folder);
        let key =
            vapor_providers::trail::profile_key(folder).ok_or_else(super::projects::changed)?;
        let bound = select(&home, folder, provider, Some(&id))
            .map_err(refused)?
            .ok_or_else(changed)?;
        Ok((bound, key))
    })
    .await
    .map_err(|_| changed())?
}

/// Re-read at Enter. A matching name alone doesn't authorize a new payer or model.
pub(super) async fn selected(
    state: &DaemonState,
    folder: &str,
    choice: &Choice,
) -> Result<(Selection, String), No> {
    let provider = match choice.target {
        Target::Connection(Client::Claude) => ProviderKind::Claude,
        Target::Connection(Client::Codex) => ProviderKind::Codex,
        Target::Connection(Client::Antigravity) => ProviderKind::Antigravity,
        _ => return Err(changed()),
    };
    let id = choice.connection_id().ok_or_else(changed)?.to_owned();
    let (current, key) = resolve(state, folder, provider, id).await?;
    let selection = current.selection();
    if !vapor_core::choice::same(choice, &Choice::on_connection(&selection)) {
        return Err(changed());
    }
    Ok((selection, key))
}

/// [prompt.default] The screen records an explicit choice for this client.
pub(super) async fn set_default(state: &DaemonState, choice: Choice) -> super::Reply {
    let folder = choice
        .folder
        .as_deref()
        .filter(|folder| Path::new(folder).is_absolute())
        .ok_or_else(changed)?;
    let (selection, key) = selected(state, folder, &choice).await?;
    let home = state.clients_home().ok_or_else(changed)?;
    let folder = folder.to_owned();
    crate::blocking::run(move || {
        let folder = Path::new(&folder);
        let catalog = vapor_providers::connections::read(&home).map_err(refused)?;
        if vapor_providers::trail::profile_key(folder).as_ref() != Some(&key) {
            return Err(super::projects::changed());
        }
        if project_id(&catalog.projects, folder)
            .map_err(refused)?
            .is_some()
        {
            return Err(refused(
                "Choose a folder without a connection rule to set a default.".into(),
            ));
        }
        vapor_providers::connections::set_default(&home, &selection).map_err(refused)
    })
    .await
    .map_err(|_| changed())??;
    super::touch(state);
    Ok(vapor_proto::home::HomeReply::Done)
}

pub(crate) fn logins(state: &DaemonState) -> Result<(), No> {
    state.allow_subscriptions().map_err(refused)
}

/// A damaged record must never be interpreted as an ordinary subscription.
pub(super) fn saved(task: &TaskRecord) -> Result<Option<Selection>, No> {
    let Some(value) = task.facets.get(CONNECTION_FACET) else {
        if task.uses_connection() {
            return Err(changed());
        }
        return Ok(None);
    };
    let selection: Selection = serde_json::from_value(value.clone()).map_err(|_| changed())?;
    let token = selection.token();
    if vapor_proto::missions::mission_of(task).is_some()
        || task.facets.contains_key("vapor.trigger")
        || selection.source.provider() != task.provider
        || task.account_id.as_ref().is_some_and(|id| id.0 != token)
        || task.facets.contains_key(NATIVE_SESSION_FACET)
            && (actions::conversation(task).is_none_or(|(_, account)| account != token)
                || task.facets[NATIVE_SESSION_FACET]["provider"] != task.provider.as_str())
    {
        return Err(changed());
    }
    Ok(Some(selection))
}

/// The wrapper attached, then ended before it could report the first conversation.
pub(super) fn unreported(task: &TaskRecord) -> bool {
    task.session_id.is_some()
        && task.account_id.is_some()
        && task.facets.contains_key(CONNECTION_FACET)
        && task.facets.contains_key(FOLDER_FACET)
        && task.facets.contains_key(SPACE_FACET)
        && !task.facets.contains_key(NATIVE_SESSION_FACET)
        && !task.facets.contains_key(RESUME_FACET)
}

/// A pending start can cross a daemon restart. Apply the same checks as a
/// new start to its recorded choice. Never reinterpret it using a default.
pub(super) async fn before_launch(state: &DaemonState, task: &TaskRecord) -> Result<(), No> {
    if let Some(saved) = saved(task)? {
        current(state, task, &saved).await?;
        return Ok(());
    }
    ordinary(state, &task.cwd).await?;
    if let Some(root) = vapor_proto::missions::mission_folder(task)
        && root != task.cwd
    {
        ordinary(state, root).await?;
    }
    Ok(())
}

async fn current(state: &DaemonState, task: &TaskRecord, saved: &Selection) -> Result<Bound, No> {
    let (bound, key) = resolve(state, &task.cwd, task.provider, saved.id.clone()).await?;
    if task.facets.get(FOLDER_FACET).and_then(|v| v.as_str()) != Some(key.as_str()) {
        return Err(super::projects::changed());
    }
    if !connection_matches(saved, &bound) {
        return Err(changed());
    }
    Ok(bound)
}

/// Return a missing native ID only on an explicit open. Save it with the opening
/// under the turn lock, never as a separate write that might win a race.
pub(super) async fn reopen(
    state: &DaemonState,
    task: &TaskRecord,
    prompt: Option<&str>,
    explicit: bool,
) -> Result<Option<Value>, No> {
    let Some(saved) = saved(task)? else {
        return before_launch(state, task).await.map(|()| None);
    };
    // Recovery can only resume an identified native conversation. A new prompt,
    // including a replay of the original one, requires a separate start.
    let recover = explicit && unreported(task);
    if prompt.is_some()
        || !super::sessions::is_here(state, task)
        || (!recover && actions::conversation(task).is_none_or(|(id, _)| !is_conversation_id(id)))
    {
        return Err(refused(
            "Open this request in Closed and review it before starting again.".into(),
        ));
    }
    let space = task
        .facets
        .get(SPACE_FACET)
        .and_then(Value::as_str)
        .filter(|space| is_conversation_id(space))
        .ok_or_else(changed)?;
    let bound = current(state, task, &saved).await?;
    if !recover {
        return Ok(None);
    }
    let home = state.clients_home().ok_or_else(changed)?;
    let (cwd, directory) = (task.cwd.clone(), space.to_owned());
    let native = crate::blocking::run(move || {
        vapor_providers::connection_launch::saved_conversation(
            &home,
            &bound.connection,
            &directory,
            &cwd,
        )
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| {
        refused(
            "Vapor couldn't identify one saved conversation. The prompt was left unsent.".into(),
        )
    })?;
    let busy = state.with_tasks(|tasks| {
        tasks.records().any(|other| {
            other.id != task.id
                && super::sessions::is_here(state, other)
                && actions::ended(other).is_none()
                && (crate::state::runs_conversation(other, &native)
                    || other.facets.get(SPACE_FACET).and_then(Value::as_str) == Some(space))
        })
    });
    if busy != Some(false) {
        return Err(refused(
            "This conversation may already be open. Check Sessions.".into(),
        ));
    }
    Ok(Some(json!({
        "provider": task.provider.as_str(), "id": native, "account_id": saved.token(),
    })))
}
