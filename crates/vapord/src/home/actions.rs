// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Starts sessions and brings their panes forward.

use super::{No, Reply, connections, models, needs::lost};
use crate::rex_link::{self, Closes, Closing, NewPane, Opened, OurGroup};
use crate::state::rex_panes::{LABEL, given_labels, pane_label};
use crate::state::{DaemonState, base_title, local_hostname, runs_conversation};
use crate::trail::trail_session_id;
use crate::untracked;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use tokio::time::Instant;
use vapor_core::dispatch::check_direct_prompt;
use vapor_core::naming::tidy_title;
use vapor_proto::connection::{CONNECTION_FACET, FOLDER_FACET, SPACE_FACET};
use vapor_proto::dispatch::DispatchRequestId;
pub(crate) use vapor_proto::dispatch::Started;
use vapor_proto::home::{
    Choice, Client, Cost, Effort, Family, HomeReply, OpenRouterModel, OpenRouterReview,
    ProjectMatch, Refusal, Role, Target,
};
use vapor_proto::missions::{self, mission_of};
use vapor_proto::{
    AccountRecord, FIRST_LOGIN, HostId, LOST_FACET, NATIVE_SESSION_FACET, ProviderKind,
    RESUME_FACET, TaskOrigin, TaskRecord, TaskState, is_conversation_id,
};
use vapor_providers::host_identity::local_enrollment;
use vapor_providers::rex_recovery::Options;
use vapor_providers::session_options::{FACET as OPTIONS, LEFT_OUT, Saved};
use vapor_providers::{mission_receipts, model_cache};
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
    pub(crate) openrouter_model: Option<OpenRouterModel>,
    pub(crate) effort: Option<Effort>,
    /// Splitting large tasks among agents, where the model can.
    pub(crate) ultra: bool,
    /// An absolute path.
    pub(crate) folder: String,
    /// The mission's own folder when Vapor started this worker in a worktree of it.
    pub(crate) mission_folder: Option<String>,
    /// The login to start on, and no other. Absent: the one that Vapor would take.
    pub(crate) login: Option<String>,
    /// The mission it works for. It opens in the Missions group.
    pub(crate) mission: Option<(String, Role)>,
}

/// Only the local screen can request a connection or review an OpenRouter start.
enum Launch {
    Model(NewSession, Option<crate::missions::Spare>),
    OpenRouter(NewSession, OpenRouterReview),
    Connection {
        key: String,
        prompt: String,
        folder: String,
        choice: Choice,
    },
}

impl Launch {
    /// A retry may arrive after Rex has accepted the first request. Its key
    /// cannot be reused to send a prompt through a different connection.
    fn settled(&self, task: &TaskRecord, project: Option<&str>) -> Result<bool, No> {
        if let Self::OpenRouter(new, review) = self {
            confirm_start(task, new, project, Some(review))?;
            return Ok(true);
        }
        if task.facets.contains_key(OPENROUTER_START) {
            return Err(review_again());
        }
        match (self, connections::saved(task)?) {
            (Self::Model(_, _), None) => Ok(done(task)),
            (Self::Connection { choice, folder, .. }, Some(saved))
                if *folder == task.cwd
                    && vapor_core::choice::same(choice, &Choice::on_connection(&saved)) =>
            {
                // A failed reopen clears the wrapper ID. The original Start
                // remains settled even though the resume can be tried again.
                Ok(done(task)
                    || task.account_id.is_some()
                    || [SPACE_FACET, NATIVE_SESSION_FACET, RESUME_FACET]
                        .iter()
                        .any(|key| task.facets.contains_key(*key)))
            }
            _ => Err(connections::changed()),
        }
    }
}

/// For comparing retries only. The wrapper needs the private opening receipt.
const OPENROUTER_START: &str = "vapor.openrouter_start";

fn review_again() -> No {
    No::new(
        Refusal::Changed,
        "Review the OpenRouter model and price before starting again.",
    )
}

/// A lost reply must not replace a session, even if its first pane failed.
/// The saved prompt can ask what happened without supplying the original quote.
fn confirm_start(
    task: &TaskRecord,
    new: &NewSession,
    project: Option<&str>,
    review: Option<&OpenRouterReview>,
) -> Result<(), No> {
    // A new quote can arrive after the first request ran and its reply
    // was lost. Recover that start by identity. It can never spend again.
    // A conflicting key must not tell Home to mint a new one.
    let conflict = || {
        No::new(
            Refusal::Failed,
            "This request may have started. Check Sessions before trying again.",
        )
    };
    // [prompt.start] The active choice follows the model in the pane.
    // Older starts saved only a flag and kept the original choice there.
    let started = match task.facets.get(OPENROUTER_START) {
        Some(Value::Bool(true)) => Started::of(task),
        Some(value) => serde_json::from_value::<Started>(value.clone()).ok(),
        None => None,
    }
    .ok_or_else(conflict)?;
    let release = started.release.as_deref().ok_or_else(conflict)?;
    if task.prompt != new.prompt
        || task.cwd != new.folder
        || task
            .facets
            .get(vapor_proto::home::PROJECT_IDENTITY)
            .and_then(Value::as_str)
            != project
        || started.family != new.family
        || new
            .openrouter_model
            .as_ref()
            .is_some_and(|id| id.as_str() != release)
        || review.is_some_and(|r| r.model.as_str() != release)
    {
        return Err(conflict());
    }
    if done(task) || task.account_id.is_some() || conversation(task).is_some() {
        return Ok(());
    }
    if starting(task) {
        return Err(No::new(Refusal::Rex, UNCLEAR));
    }
    Err(review_again())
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

/// How long the wrapper in a new pane may take to register its session. Rex remembers a key for
/// longer.
const STARTING: Duration = Duration::from_secs(2 * 60);
const NEVER_STARTED: &str = "It never started.";

/// How long the wrapper of a closed pane may take to end. Rex hangs it up, and ends it by force
/// four seconds later.
const CLOSING: Duration = Duration::from_secs(6);

/// The facet that says how a pane went away while the client in it still ran.
pub(crate) const ENDED: &str = "vapor.ended";

/// The facet with the key of a session's newest opening in Rex. Absent: the session's ID.
const OPENING: &str = "vapor.opening";

/// The key the manager issued, even if Rex needs a new key after a failure.
const MISSION_KEY: &str = "vapor.mission_opening";

/// Set on each session that Vapor starts. Its model or its conversation belongs to one
/// client, so the wrapper stays with that client. False when the session's model has no room
/// and another client stands in for it: then its first login is only Vapor's choice.
const ONE_CLIENT: &str = "vapor.initial_provider";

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

/// The pane of a session that went away with Rex. After its restart, Rex shows a shell there.
/// The pane of a client that never started says why, so it isn't one of these.
pub(crate) fn lost_pane(task: &TaskRecord) -> Option<&str> {
    let lost = task.session_id.is_some() && ended(task) == Some(Ended::Lost);
    task.rex_block.as_deref().filter(|_| lost)
}

/// Whether this daemon opened the session's pane. The wrapper in it runs on this machine then.
pub(crate) fn opened_here(task: &TaskRecord) -> bool {
    [ONE_CLIENT, OPENING]
        .iter()
        .any(|facet| task.facets.contains_key(*facet))
}

/// Whether the request that opened this session is done, so that it opens nothing again: its
/// client ran or may still start, or the person closed it.
fn done(task: &TaskRecord) -> bool {
    let closed = matches!(ended(task), Some(Ended::Closed | Ended::GroupClosed));
    let has_pane = task.rex_block.is_some() && task.state != TaskState::Failed;
    closed || has_pane || task.session_id.is_some()
}

/// Whether nobody knows yet if the client in the session's new pane starts.
fn starting(task: &TaskRecord) -> bool {
    task.state == TaskState::Launching
        && task.session_id.is_none()
        && opened_here(task)
        && ended(task).is_none()
}

/// Only the authenticated screen can submit a review. After a restart it can only
/// check its key, even if the saved prompt contains a model and a folder.
pub(super) async fn start_openrouter(
    state: &DaemonState,
    key: String,
    prompt: String,
    choice: Choice,
    project: Option<ProjectMatch>,
    review: Option<OpenRouterReview>,
) -> Reply {
    let key = DispatchRequestId::try_from(key).map_err(|why| No::new(Refusal::Changed, why))?;
    let Target::Model(family) = choice.target else {
        return Err(review_again());
    };
    let folder = choice.folder.clone().ok_or_else(review_again)?;
    if Cost::for_family(family) != Cost::PerRequest
        || choice.login.is_some()
        || choice.effort.is_some()
        || choice.ultra
        || (family == Family::OpenRouter) != choice.openrouter_model.is_some()
        || project.as_ref().is_some_and(|p| p.folder != folder)
    {
        return Err(review_again());
    }
    let new = NewSession {
        key: key.as_str().into(),
        prompt,
        title: None,
        family,
        openrouter_model: choice.openrouter_model.clone(),
        effort: None,
        ultra: false,
        folder,
        mission_folder: None,
        login: None,
        mission: None,
    };
    if review.is_none() || state.get_task(&new.key).is_some() {
        let _turn = state.session_turn().lock().await;
        let task = state.get_task(&new.key).ok_or_else(|| {
            No::new(
                Refusal::Failed,
                "Vapor couldn't confirm this start. Review the draft before trying again.",
            )
        })?;
        let identity = project.as_ref().map(|p| p.identity.as_str());
        confirm_start(&task, &new, identity, review.as_ref())?;
        return Ok(HomeReply::Started { id: task.id });
    }
    let launch = Launch::OpenRouter(new, review.ok_or_else(review_again)?);
    let id = begin_from(state, launch, None, None, project).await?;
    models::started(state, &choice);
    Ok(HomeReply::Started { id })
}

/// Starts a session in the background. The same `key` never starts two. While the default has no
/// room, `instead_of` names it, and the model stands in for it.
pub(crate) async fn start(
    state: &DaemonState,
    key: String,
    prompt: String,
    mut choice: Choice,
    from: Option<String>,
    instead_of: Option<Choice>,
    project: Option<vapor_proto::home::ProjectMatch>,
) -> Reply {
    // The key becomes the session's ID. Only the sessions of a mission have readable ones.
    let key = DispatchRequestId::try_from(key).map_err(|why| No::new(Refusal::Failed, why))?;
    let Target::Model(family) = choice.target else {
        if !matches!(choice.target, Target::Connection(_)) || instead_of.is_some() {
            return Err(connections::changed());
        }
        let folder = choice.folder.clone().ok_or_else(connections::changed)?;
        let launch = Launch::Connection {
            key: key.as_str().into(),
            prompt,
            folder,
            choice,
        };
        let id = begin_from(state, launch, from, None, project).await?;
        return Ok(HomeReply::Started { id });
    };
    let folder = choice
        .folder
        .get_or_insert_with(|| models::last_folder(state))
        .clone();
    if choice
        .login
        .as_deref()
        .is_some_and(|id| id.starts_with("connection/"))
        || instead_of
            .as_ref()
            .is_some_and(|c| !matches!(c.target, Target::Model(_)))
    {
        return Err(connections::changed());
    }
    let mut new = NewSession {
        openrouter_model: choice.openrouter_model.clone(),
        key: key.as_str().into(),
        prompt,
        title: None,
        family,
        effort: choice.effort,
        ultra: choice.ultra,
        folder,
        mission_folder: None,
        login: choice.login.clone(),
        mission: None,
    };
    // Away from its client a session stays what the person wanted, so that it can come home.
    // On the same client nothing leads back, and it is what it starts as.
    if let Some(Choice {
        target: Target::Model(wanted),
        effort,
        ultra,
        ..
    }) = instead_of
        && wanted.client() != family.client()
    {
        (new.family, new.effort, new.ultra) = (wanted, effort, ultra);
    }
    let stands_in = instead_of.clone().map(|default| (default, choice.clone()));
    let id = begin_from(state, Launch::Model(new, None), from, stands_in, project).await?;
    // Nobody chose what stood in for the default.
    if let Some(default) = instead_of {
        let folder = choice.folder;
        choice = Choice { folder, ..default };
    }
    models::started(state, &choice);
    Ok(HomeReply::Started { id })
}

pub(crate) const BACKGROUND: &str = "Rex opened it in the background.";
pub(crate) const UNCLEAR: &str =
    "Vapor couldn't tell whether Rex opened the pane. Check Sessions in a moment.";

/// Brings a session's pane forward, or reopens a closed session. `from` is the Rex block that
/// shows Vapor's screen.
pub(crate) async fn open(state: &DaemonState, session: String, from: Option<String>) -> Reply {
    let task = state.get_task(&session).ok_or_else(unknown)?;
    let task = match successor(state, &task) {
        Some(other) if went_on(state, &task).await.is_none() => other,
        _ => task,
    };
    let reopening = ended(&task).is_some();
    if reopening
        && mission_of(&task).is_none()
        && conversation(&task).is_none()
        && !connections::unreported(&task)
    {
        if task.prompt.trim().is_empty() {
            return Err(No::new(
                Refusal::Gone,
                "This session has no saved conversation or request.",
            ));
        }
        if let Some(saved) = connections::saved(&task)? {
            return Ok(HomeReply::Draft {
                prompt: task.prompt,
                choice: Choice {
                    folder: Some(task.cwd),
                    ..Choice::on_connection(&saved)
                },
            });
        }
        let wanted = super::sessions::started(&task);
        let family = wanted.as_ref().map(|s| s.family).unwrap_or_else(|| {
            let client = super::sessions::client(&task);
            super::sessions::family(task.model.as_deref().unwrap_or_default(), client)
                .unwrap_or_else(|| vapor_core::choice::first_model(&models::choices(state), client))
        });
        // [sessions.reopen] A family shortcut can move. Return a paid draft
        // with its exact model and require a fresh review before starting it.
        let pinned = saved_options(&task)
            .and_then(|options| options["model"].as_str())
            .or_else(|| wanted.as_ref()?.release.as_deref());
        let (family, openrouter_model) = match (Cost::for_family(family), pinned) {
            (Cost::PerRequest, Some(id)) => (Family::OpenRouter, id.to_owned().try_into().ok()),
            _ => (family, None),
        };
        let choice = Choice {
            openrouter_model,
            target: Target::Model(family),
            effort: wanted.as_ref().and_then(Started::choice_effort),
            ultra: wanted.is_some_and(|s| s.ultra == Some(true)),
            login: first_login(&task),
            folder: Some(task.cwd),
        };
        return Ok(HomeReply::Draft {
            prompt: task.prompt,
            choice,
        });
    }
    rex_link::ready(state).await?;
    let cut_off = crate::tasks::cut_off(&task);
    let block = if !reopening {
        // The reply that opens a pane can beat the layout that shows it. In
        // particular, a person can open a chat as soon as a mission is made.
        if let Some(block) = task.rex_block.as_deref()
            && opened_here(&task)
            && !rex_link::layout(state).is_some_and(|layout| layout.pane(block).is_some())
        {
            rex_link::appears(state, block).await;
            if !state
                .get_task(&task.id)
                .is_some_and(|now| now.rex_block == task.rex_block && ended(&now).is_none())
            {
                return Err(unknown());
            }
        }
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
        let id = reopen_inner(
            state,
            &task.id,
            &rex_link::random(),
            None,
            mission_of(&task).is_none(),
        )
        .await?;
        let Some(block) = state.get_task(&id).and_then(|task| task.rex_block) else {
            return Err(No::new(Refusal::Rex, UNCLEAR));
        };
        rex_link::appears(state, &block).await;
        if !rex_link::layout(state).is_some_and(|layout| layout.pane(&block).is_some()) {
            return Err(No::new(Refusal::Rex, BACKGROUND));
        }
        block
    };
    if let Err(mut no) = rex_link::focus(state, &block, from.as_deref()).await {
        if reopening {
            no.1 = format!("{BACKGROUND} {}", no.1);
        }
        return Err(no);
    }
    if cut_off {
        state
            .change_session(&task.id, |task| crate::tasks::seen(task, &block))
            .await;
    }
    Ok(HomeReply::Done)
}

/// The session that goes on with the conversation of one that ended. Two clients must never
/// write to one conversation.
pub(crate) fn successor(state: &DaemonState, task: &TaskRecord) -> Option<TaskRecord> {
    ended(task)?;
    let conversation = task.facets.get(NATIVE_SESSION_FACET)?["id"].as_str()?;
    holder(state, conversation).filter(|holder| {
        ended(holder).is_none()
            && holder.facets.get(CONNECTION_FACET) == task.facets.get(CONNECTION_FACET)
            && holder.facets.get(SPACE_FACET) == task.facets.get(SPACE_FACET)
            && holder.facets.get(FOLDER_FACET) == task.facets.get(FOLDER_FACET)
    })
}

/// The session on this machine with this ID, or with the conversation that has it. One that
/// runs comes before one that ended.
fn holder(state: &DaemonState, id: &str) -> Option<TaskRecord> {
    let here = |host: &HostId| host == state.host_id();
    let holds = |task: &&TaskRecord| {
        task.host_id.as_ref().is_none_or(here) && (task.id == id || runs_conversation(task, id))
    };
    let last = state.with_tasks(|tasks| {
        let held = tasks.records().filter(holds);
        held.max_by_key(|task| (ended(task).is_none(), task.updated_at_secs))
            .cloned()
    });
    last.flatten()
}

/// The session that had this conversation until it went on in another client.
fn left(state: &DaemonState, id: &str) -> Option<TaskRecord> {
    let db = state.vapor_store().ok()?;
    let clients = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ];
    let sources = clients.map(|client| trail_session_id(client.as_str(), id));
    let left = sources.into_iter().flatten();
    let left = left.filter_map(|sid| db.sessions_that_left(&state.host_id().0, &sid).ok());
    let left = left.flatten().filter_map(|id| state.get_task(&id));
    left.max_by_key(|task| (ended(task).is_none(), task.updated_at_secs))
}

fn outside() -> No {
    let say = "This session runs outside Rex. Find it in the terminal where you started it.";
    No::new(Refusal::Failed, say)
}

fn unsaved() -> No {
    No::new(Refusal::Failed, "Vapor couldn't save the new session.")
}

fn unknown() -> No {
    No::new(Refusal::Gone, "That session is gone.")
}

/// Returns the session's ID once its record is written and Rex has the request. An error means
/// that nothing started and nothing will.
pub(crate) async fn begin(state: &DaemonState, new: NewSession) -> Result<String, No> {
    begin_from(state, Launch::Model(new, None), None, None, None).await
}

/// `stands_in` is the default and what the person saw in its place.
pub(crate) async fn begin_worker(
    state: &DaemonState,
    new: NewSession,
    pass: Option<crate::missions::Spare>,
) -> Result<String, No> {
    begin_from(state, Launch::Model(new, pass), None, None, None).await
}

async fn begin_from(
    state: &DaemonState,
    launch_request: Launch,
    from: Option<String>,
    stands_in: Option<(Choice, Choice)>,
    project: Option<vapor_proto::home::ProjectMatch>,
) -> Result<String, No> {
    let state = state.clone();
    // A start goes on when the screen that asked for it is gone.
    let begun = crate::spawn_background(async move {
        let pass = match &launch_request {
            Launch::Model(_, pass) => pass.clone(),
            _ => None,
        };
        let (key, folder, review) = match &launch_request {
            Launch::Model(new, _) => (&new.key, &new.folder, None),
            Launch::OpenRouter(new, review) => (&new.key, &new.folder, Some(review.clone())),
            Launch::Connection { key, folder, .. } => (key, folder, None),
        };
        let id = session_id(key);
        let old = if review.is_some() {
            // A simultaneous request may already have opened this pane.
            None
        } else {
            if let Some(known) = state.get_task(&id)
                && launch_request.settled(&known, None)?
            {
                return Ok(id);
            }
            // Check before asking a previous shell to leave its pane, then
            // recheck under the session lock before launching.
            if matches!(launch_request, Launch::Model(_, _)) {
                connections::ordinary(&state, folder).await?;
            }
            leaves(&state, &id).await
        };
        // A slow --version must leave other sessions free. Its answer matters only
        // if we still need a new pane when we get the lock.
        let program = session_program(&state).await;
        // A failed launch returned to the editor retains its checkout check.
        let project = project.or_else(|| {
            let prior = state.get_task(from.as_ref()?)?;
            if prior.cwd != *folder {
                return None;
            }
            let identity = prior.facets.get(vapor_proto::home::PROJECT_IDENTITY)?;
            Some(vapor_proto::home::ProjectMatch {
                folder: prior.cwd,
                identity: identity.as_str().unwrap_or_default().into(),
            })
        });
        let identity = project.as_ref().map(|p| p.identity.clone());
        let trusted = match project {
            Some(project) => super::projects::valid(&state, project).await,
            None => true,
        };
        let _turn = state.session_turn().lock().await;
        let known = state.get_task(&id);
        if let Some(known) = &known
            && launch_request.settled(known, identity.as_deref())?
        {
            return Ok(id);
        }
        if !trusted {
            return Err(super::projects::changed());
        }
        let mut task = match launch_request {
            Launch::Model(new, _) | Launch::OpenRouter(new, _) => {
                let (family, login) = (new.family, new.login.clone());
                let mut task = record(&state, id, new)?;
                if let Some(pass) = pass {
                    pass.pin(&mut task);
                }
                if let Some(review) = &review {
                    pin_openrouter(&state, &mut task, review)?;
                }
                connections::before_launch(&state, &task).await?;
                if let Some((default, shown)) = &stands_in {
                    let (runs, login) = models::stands_in(&state, default, shown)?;
                    if runs.family != family {
                        task.facets.insert(ONE_CLIENT.into(), false.into());
                        task.facets.insert(FIRST_LOGIN.into(), login.0.into());
                        task.facets
                            .insert(crate::tasks::STAND_IN.into(), json!(runs));
                    }
                } else {
                    // A model that is used up or signed out must not start as another one.
                    models::launch(&state, family, login.as_deref())?;
                }
                task
            }
            Launch::Connection {
                prompt,
                folder,
                choice,
                ..
            } => {
                check_prompt(&prompt)?;
                exists(&folder)?;
                let (saved, key) = connections::selected(&state, &folder, &choice).await?;
                if known.as_ref().is_some_and(|task| {
                    task.facets.get(FOLDER_FACET).and_then(Value::as_str) != Some(key.as_str())
                }) {
                    return Err(super::projects::changed());
                }
                let facets = BTreeMap::from([
                    (CONNECTION_FACET.to_owned(), json!(saved)),
                    (FOLDER_FACET.to_owned(), key.into()),
                ]);
                let mut task = blank(
                    &state,
                    id,
                    saved.source.provider(),
                    folder,
                    prompt,
                    None,
                    facets,
                )?;
                task.model = Some(saved.model);
                task
            }
        };
        if let Some(identity) = identity {
            task.facets
                .insert(vapor_proto::home::PROJECT_IDENTITY.into(), identity.into());
        }
        if let Some(from) = from {
            let mut original = state.get_task(&from).ok_or_else(unknown)?;
            if connections::saved(&original)? != connections::saved(&task)?
                || original.facets.get(FOLDER_FACET) != task.facets.get(FOLDER_FACET)
            {
                return Err(connections::changed());
            }
            if !task.uses_connection() {
                recover_limits(&state, &mut original, None).await?;
                inherit_limits(&mut task, &original);
            }
        }
        rex_link::ready(&state).await?;
        let program = program?;
        if let Some(known) = known {
            if known.state == TaskState::Failed {
                // Rex may still open a pane under the old key, and its wrapper stops at once.
                let key = rex_link::random();
                allow(&state, &task.id, &key).await?;
                task.facets.insert(OPENING.into(), key.into());
            } else if let Some(key) = known.facets.get(OPENING) {
                task.facets.insert(OPENING.into(), key.clone());
            }
            // The person may have changed the prompt since.
            let again = |known: &mut TaskRecord| known.clone_from(&task);
            state.change_session(&task.id, again).await;
        } else {
            if let Some(review) = review {
                let home = state.effective_home_dir();
                let row = task.clone();
                crate::blocking::run(move || {
                    mission_receipts::prepare_openrouter(&home, &row, &review)
                })
                .await
                .map_err(|_| unsaved())?
                .map_err(|error| {
                    No::new(Refusal::Changed, mission_receipts::start_error(&error))
                })?;
            }
            if state.add_session(task.clone()).await.is_err() {
                if task.facets.contains_key(OPENROUTER_START) {
                    fence(&state, &task.id).await;
                    return Err(No::new(Refusal::Changed, unsaved().1));
                }
                return Err(unsaved());
            }
        }
        launch(&state, &task, old, program).await?;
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
pub(crate) fn session_id(key: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    if (1..=100).contains(&key.len()) && key.bytes().all(plain) {
        return key.to_owned();
    }
    let digest = Sha256::digest(key);
    let digits: String = digest[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("task-{digits}")
}

fn check_prompt(prompt: &str) -> Result<(), No> {
    if prompt.trim().is_empty() {
        return Err(No::new(Refusal::Failed, "Type a prompt first."));
    }
    check_direct_prompt(prompt).map_err(|why| No::new(Refusal::Failed, why))
}

fn record(state: &DaemonState, id: String, new: NewSession) -> Result<TaskRecord, No> {
    check_prompt(&new.prompt)?;
    let effort = new.effort.or_else(|| models::usual(state, new.family));
    // A dispatch can ask for Ultra without choosing a level. Codex takes
    // only one mode, so that request supersedes a persistent default.
    let effort = match effort {
        Some(Effort::Persistent) if new.ultra => Some(Effort::Max),
        other => other,
    };
    let mut started = Started::new(new.family, effort);
    if let Some(id) = new.openrouter_model {
        if new.family != Family::OpenRouter || vapor_core::choice::deepseek_flash(id.as_str()) {
            return Err(No::new(
                Refusal::Failed,
                "Choose an OpenRouter model in Search OpenRouter.",
            ));
        }
        started.release = Some(id.as_str().to_owned());
    }
    started.ultra = started.ultra.or(new.ultra.then_some(true));
    let mut facets = BTreeMap::from([(Started::FACET.to_owned(), json!(started))]);
    if let Some(login) = new.login {
        facets.insert(FIRST_LOGIN.into(), login.into());
    }
    if let Some((mission, role)) = &new.mission {
        facets.insert(
            missions::FACET.into(),
            missions::facet_in(mission, *role, new.mission_folder.as_deref()),
        );
        if *role == Role::Worker {
            facets.insert(MISSION_KEY.into(), new.key.into());
        }
    }
    let provider = match new.family.client() {
        // A record can't name OpenCode. Its family does.
        Client::Claude | Client::OpenCode => ProviderKind::Claude,
        Client::Codex => ProviderKind::Codex,
        Client::Antigravity => ProviderKind::Antigravity,
    };
    blank(
        state, id, provider, new.folder, new.prompt, new.title, facets,
    )
}

/// Search names the exact release. A named family must still offer the release
/// that the person reviewed. Keep that same release for the wrapper.
fn pin_openrouter(
    state: &DaemonState,
    task: &mut TaskRecord,
    review: &OpenRouterReview,
) -> Result<(), No> {
    let mut started = Started::of(task).ok_or_else(review_again)?;
    if review.fallback {
        if started.family != Family::Mistral {
            return Err(review_again());
        }
        models::paid_stand_in(state)?;
    }
    if started.family != Family::OpenRouter {
        let login = vapor_proto::AccountId(models::OPENCODE.into());
        let offer = model_cache::offer(&state.effective_home_dir(), &login, started.family);
        started.release = offer.map(|offer| offer.release);
    }
    if started.release.as_deref() != Some(review.model.as_str()) {
        return Err(review_again());
    }
    task.facets.insert(Started::FACET.into(), json!(started));
    // Reuse the launch limits for a resumed session. The pane may
    // restrict them further, but can never enable more automation.
    task.facets.insert(
        OPTIONS.into(),
        json!({
            "model": review.model,
            "permissions": review.permissions,
            "retries": review.continue_turns,
            "paid_fallback": review.fallback
        }),
    );
    task.facets.insert(OPENROUTER_START.into(), json!(started));
    Ok(())
}

/// The login that the person chose for the session's start.
fn first_login(task: &TaskRecord) -> Option<String> {
    let by_vapor = task.facets.get(ONE_CLIENT) == Some(&Value::Bool(false));
    let login = task.facets.get(FIRST_LOGIN).filter(|_| !by_vapor)?;
    login.as_str().map(str::to_owned)
}

fn saved_options(task: &TaskRecord) -> Option<&Value> {
    task.facets
        .get(OPTIONS)
        .or_else(|| task.facets.get(RESUME_FACET)?.get("options"))
}

pub(super) fn missing_options(task: &TaskRecord) -> bool {
    task.session_id.is_some()
        && mission_of(task).is_none()
        && saved_options(task).is_none()
        && !task.uses_connection()
}

fn unreadable_limits() -> No {
    No::new(
        Refusal::Failed,
        "Vapor cannot read the saved client options.",
    )
}

/// In 0.7.85 the live hook policy was in memory. A checkpoint could retain launch
/// switches, and the store kept an explicit change to this session's approval toggle.
pub(super) fn older_options(
    state: &DaemonState,
    task: &TaskRecord,
    checkpoint: Option<Options>,
) -> Result<Option<Options>, No> {
    use vapor_providers::rex_recovery::{Recovery, reference};
    let Some(session) = &task.session_id else {
        return Ok(None);
    };
    let mut saved = checkpoint.or_else(|| {
        Recovery::new(&state.effective_home_dir())
            .get(&reference(session))
            .filter(|run| {
                run.matches(task) && conversation(task).is_none_or(|(id, _)| id == run.conversation)
            })
            .map(|run| run.options)
    });
    let subject = vapor_proto::session_approval::Subject {
        host_id: state.host_id().0.clone(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: session.0.clone(),
    };
    let db = state.vapor_store().map_err(|_| unreadable_limits())?;
    let (_, enabled) = db
        .session_approval(&subject)
        .map_err(|_| unreadable_limits())?;
    if !enabled {
        // Leave unrelated choices to the person's current settings.
        let limits = saved.get_or_insert_with(|| Options {
            launch_questions: true,
            retries: true,
            followup: true,
            primer: true,
            ..Options::default()
        });
        limits.permissions = if limits.permissions.starts_with("no-copy:") {
            "no-copy:off".into()
        } else {
            "off".into()
        };
    }
    Ok(saved)
}

async fn recover_limits(
    state: &DaemonState,
    task: &mut TaskRecord,
    checkpoint: Option<Options>,
) -> Result<(), No> {
    let options = if missing_options(task) {
        let (state, old) = (state.clone(), task.clone());
        crate::blocking::run(move || older_options(&state, &old, checkpoint))
            .await
            .map_err(|_| unreadable_limits())??
    } else {
        checkpoint
    };
    if let Some(options) = options {
        task.facets.insert(OPTIONS.into(), json!(options));
    }
    Ok(())
}

/// After editing a returned request the person may choose another model. Keep the
/// restrictions without overriding that new choice or passing flags to another client.
fn inherit_limits(task: &mut TaskRecord, original: &TaskRecord) {
    // OpenCode has no automatic approvals. Its "off" says nothing about the
    // person's choice for a client that offers them.
    if original.session_id.is_none() || super::sessions::client(original) == Client::OpenCode {
        return;
    }
    let Some(saved) = saved_options(original) else {
        return;
    };
    // The request must not wait for a release that knows every option of the session.
    let Saved {
        mut options,
        left_out,
    } = Saved::from(saved.clone());
    options.model = None;
    options.effort = None;
    if original.provider != task.provider {
        options.mode = None;
        options.approval = None;
        options.sandbox = None;
    }
    task.facets.insert(OPTIONS.into(), json!(options));
    if !left_out.is_empty() {
        task.facets.insert(LEFT_OUT.into(), json!(left_out));
    }
}

/// Nothing starts in a folder that isn't there.
pub(crate) fn exists(folder: &str) -> Result<&Path, No> {
    let path = Path::new(folder);
    if path.is_absolute() && path.is_dir() {
        return Ok(path);
    }
    let say = format!("There is no folder {folder}.");
    Err(No::new(Refusal::Failed, say))
}

fn blank(
    state: &DaemonState,
    id: String,
    provider: ProviderKind,
    folder: String,
    prompt: String,
    title: Option<String>,
    mut facets: BTreeMap<String, Value>,
) -> Result<TaskRecord, No> {
    let path = exists(&folder)?;
    let project = path.file_name().unwrap_or(path.as_os_str());
    let project = project.to_string_lossy().into_owned();
    facets.insert(ONE_CLIENT.into(), true.into());
    let now = DaemonState::now_secs();
    let mut task = TaskRecord {
        id,
        title: String::new(),
        prompt,
        provider,
        cwd: folder,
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
    let title = title.and_then(|title| tidy_title(&scrub(&title)));
    task.title = title.unwrap_or_else(|| base_title(&task));
    task.facets.insert(LABEL.into(), json!(given_labels(&task)));
    Ok(task)
}

async fn session_program(state: &DaemonState) -> Result<String, No> {
    crate::rex_client::session_program(state)
        .await
        .map_err(|why| No::new(Refusal::Failed, why))
}

fn note_opening(task: &mut TaskRecord, group: &str, block: &str) {
    if task.rex_block.is_none()
        || task.rex_block.as_deref() == Some(block) && task.rex_session.is_empty()
    {
        task.rex_session = group.to_owned();
        task.rex_block = Some(block.to_owned());
    }
}

/// Opens the pane of a session whose record is written. The record has the key, so Rex opens
/// one pane even when Vapor asks again after a lost answer.
async fn launch(
    state: &DaemonState,
    task: &TaskRecord,
    instead: Option<String>,
    program: String,
) -> Result<(), No> {
    // An older Vapor must fail on an unknown command before it can pick a login.
    // Other conversations may have moved to another client since the start.
    let client = match super::sessions::client(task) {
        _ if task.facets.contains_key(vapor_proto::missions::SPARE) => {
            let choice = vapor_proto::missions::SPARE_WRAPPERS
                .into_iter()
                .find(|(_, kind)| {
                    vapor_providers::model_cache::client(*kind) == super::sessions::client(task)
                });
            choice
                .map(|(command, _)| command)
                .ok_or_else(|| No::new(Refusal::Failed, "Extra work needs a subscription."))?
        }
        _ if task.uses_connection() => "connection-wrapper",
        Client::Claude => "claude",
        Client::Codex => "codex",
        Client::Antigravity => "agy",
        Client::OpenCode => "opencode",
    };
    let key = task.facets.get(OPENING).and_then(|key| key.as_str());
    let opening = session_id(key.unwrap_or(&task.id));
    let pane = NewPane {
        key: key.unwrap_or(&task.id).to_owned(),
        instead,
        group: match mission_of(task) {
            Some(_) => OurGroup::Missions,
            None => OurGroup::Sessions,
        },
        title: pane_label(task),
        folder: task.cwd.clone(),
        command: (state.rex_client()).session_command(program, &task.id, &opening, client),
        closes: Closes::Never,
    };
    // A paused mission's chat stays available, including its first opening.
    let opening = mission_of(task).and_then(|(mission, role)| {
        if role != Role::Worker {
            return None;
        }
        // Older daemons saved only the Rex key. A person's reopen has a
        // random key, while the manager's keys start with the mission ID.
        let original = task.facets.get(MISSION_KEY).and_then(Value::as_str);
        let legacy = key.is_none() || pane.key.starts_with(&format!("{mission}-"));
        original
            .or(legacy.then_some(pane.key.as_str()))
            .map(|key| (mission, key.to_owned()))
    });
    let opened = match connections::before_launch(state, task).await {
        Err(no) => Err(no),
        Ok(()) => match opening {
            Some((mission, opening)) => {
                state
                    .open_worker_pane(mission, &task.id, &opening, pane)
                    .await
            }
            None => rex_link::open(state, pane).await,
        },
    };
    let mut opened = opened;
    if let Err(no) = &mut opened
        && task.facets.contains_key(OPENROUTER_START)
        && key.is_none()
    {
        // Rex can refuse a retry after the original wrapper claimed its
        // receipt. Leave that start for registration or the timeout sweep.
        if !fence(state, &task.id).await {
            return Err(No::new(Refusal::Rex, UNCLEAR));
        }
        // A definite refusal retires this key. A fresh Enter needs a new receipt.
        no.0 = Refusal::Changed;
    }
    let change = |task: &mut TaskRecord| match &opened {
        // The wrapper may have told Vapor first.
        Ok(Opened::Pane { group, block }) => note_opening(task, group, block),
        Err(no) if task.session_id.is_none() => {
            task.state = TaskState::Failed;
            task.headline = if no.0 == Refusal::Changed {
                no.1.clone()
            } else {
                "Rex didn't open a pane.".into()
            };
            if lost::refused(task, &no.1) {
                // The same key may be tried again because Rex definitely opened nothing.
                task.facets.remove(OPENING);
            }
        }
        _ => {}
    };
    state.change_session(&task.id, change).await;
    // Keep the original two-minute deadline even if the sweep is busy.
    // The manager settles its workers. The sweep also catches a wrapper
    // that outlives this timer, and starts left by another daemon.
    if opened.is_ok() && !matches!(mission_of(task), Some((_, Role::Worker))) {
        let (state, id) = (state.clone(), task.id.clone());
        let opening = task.facets.get(OPENING).cloned();
        crate::spawn_background(async move {
            tokio::time::sleep(STARTING).await;
            settle_timeout(&state, &id, opening.as_ref()).await;
        });
    }
    opened.map(drop)
}

fn overdue(task: &TaskRecord, now: u64) -> bool {
    now.saturating_sub(task.updated_at_secs) >= STARTING.as_secs()
}

fn starting_here(state: &DaemonState, task: &TaskRecord) -> bool {
    starting(task) && task.host_id.as_ref() == Some(state.host_id())
}

fn pending_starts(
    state: &DaemonState,
    include: impl Fn(&TaskRecord) -> bool,
) -> Vec<(String, Option<Value>)> {
    state
        .with_tasks(|tasks| {
            tasks
                .records()
                .filter(|task| starting_here(state, task) && include(task))
                .map(|task| (task.id.clone(), task.facets.get(OPENING).cloned()))
                .collect()
        })
        .unwrap_or_default()
}

/// Goes on with the starts that were under way when Rex or this daemon went away.
pub(crate) fn finish_starts(state: &DaemonState) {
    let state = state.clone();
    crate::spawn_background(async move {
        let missing =
            |task: &TaskRecord| task.rex_block.is_none() && !overdue(task, DaemonState::now_secs());
        for (id, opening) in pending_starts(&state, missing) {
            let program = session_program(&state).await;
            let _turn = state.session_turn().lock().await;
            let Some(task) = state.get_task(&id).filter(missing) else {
                continue;
            };
            if starting_here(&state, &task) && task.facets.get(OPENING) == opening.as_ref() {
                // Rex knows the key if it opened a pane for it, and brings that one.
                match program {
                    Ok(program) => {
                        let _ = launch(&state, &task, None, program).await;
                    }
                    Err(no) => {
                        // A wrapper may have claimed the earlier request while we checked.
                        if fence(&state, &id).await {
                            state
                                .change_session(&id, |task| {
                                    if starting(task) {
                                        task.state = TaskState::Failed;
                                        task.headline = no.1;
                                        lost::refused(task, NEVER_STARTED);
                                    }
                                })
                                .await;
                        }
                    }
                }
            }
        }
        // Check the wrapper for unanswered openings before waiting on the
        // session lock for unrelated timeouts.
        reap_starts(&state, DaemonState::now_secs()).await;
    });
}

/// A wrapper can hold the claim past the start timeout, then die before it
/// registers a PID. Revisit those starts until the wrapper registers or exits.
pub(crate) async fn reap_starts(state: &DaemonState, now: u64) {
    for (id, opening) in pending_starts(state, |task| overdue(task, now)) {
        settle_timeout(state, &id, opening.as_ref()).await;
    }
}

async fn settle_timeout(state: &DaemonState, id: &str, opening: Option<&Value>) {
    // A reopen can replace the opening while this sweep waits for its turn.
    let _turn = state.session_turn().lock().await;
    if let Some(task) = state.get_task(id)
        && starting_here(state, &task)
        && task.facets.get(OPENING) == opening
    {
        settle_locked(state, task, false).await;
    }
}

/// Finds out whether the start with this key ran, and stops one that hasn't. Its wrapper had
/// time to register.
pub(crate) async fn settle(state: &DaemonState, key: &str) -> Settled {
    let id = session_id(key);
    let _turn = state.session_turn().lock().await;
    let Some(task) = state.get_task(&id) else {
        return Settled::Never;
    };
    settle_locked(state, task, true).await
}

async fn settle_locked(state: &DaemonState, task: TaskRecord, close_unclaimed: bool) -> Settled {
    let id = task.id.clone();
    if task.session_id.is_some() {
        return Settled::Started(id);
    }
    let stopped = fence(state, &id).await;
    if !stopped && runs(state, &id).await {
        return Settled::Started(id);
    }
    // A pause can arrive after Rex opened the pane but before the wrapper
    // claimed it. Only a successful fence proves this pane never ran.
    if close_unclaimed
        && stopped
        && starting(&task)
        && mission_of(&task).is_some()
        && let Some(block) = &task.rex_block
    {
        rex_link::appears(state, block).await;
        let _ = close_pane(state, &task, block).await;
    }
    if ended(&task).is_none() {
        let never = |task: &mut TaskRecord| {
            if task.session_id.is_none() {
                let now = DaemonState::now_secs();
                let reason = if matches!(mission_of(task), Some((_, Role::Worker)))
                    && task.facets.contains_key(RESUME_FACET)
                {
                    if !close_unclaimed || overdue(task, now) {
                        "The client timed out while reopening the conversation."
                    } else {
                        "The conversation didn't reopen."
                    }
                } else {
                    NEVER_STARTED
                };
                task.state = TaskState::Failed;
                task.headline = reason.into();
                task.updated_at_secs = now;
                lost::refused(task, reason);
            }
        };
        state.change_session(&id, never).await;
    }
    Settled::Never
}

/// Stops an opening whose client hasn't started. No: a client started.
async fn fence(state: &DaemonState, id: &str) -> bool {
    let (home, id) = (state.effective_home_dir(), id.to_owned());
    let stop = move || mission_receipts::fence(&home, &id);
    crate::blocking::run(stop).await.unwrap_or(false)
}

/// Whether the wrapper of a session is running.
async fn runs(state: &DaemonState, id: &str) -> bool {
    let (state, id) = (state.clone(), id.to_owned());
    let look = move || {
        crate::connections::wrapper(&state, &id).is_some()
            || mission_receipts::runs(&state.effective_home_dir(), &id)
    };
    crate::blocking::run(look).await.unwrap_or(false)
}

/// Lets a session that ended start once more, with the opening `key`. Any other wrapper gets a
/// no. Two clients must never write to one conversation.
async fn allow(state: &DaemonState, id: &str, key: &str) -> Result<(), No> {
    let closing = || {
        let say = "This session is still closing. Try again in a minute.";
        Err(No::new(Refusal::Failed, say))
    };
    let (state, id, key) = (state.clone(), id.to_owned(), session_id(key));
    let allow = move || {
        // One that the person started outside this daemon has no file, but it registered.
        if crate::connections::wrapper(&state, &id).is_some() {
            return Ok(false);
        }
        mission_receipts::allow(&state.effective_home_dir(), &id, &key)
    };
    match crate::blocking::run(allow).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => closing(),
        Ok(Err(error)) => Err(No::new(
            Refusal::Failed,
            mission_receipts::start_error(&error),
        )),
        Err(_) => Err(unsaved()),
    }
}

/// Tells the wrapper of a session that its terminal is gone.
async fn hang_up(state: &DaemonState, id: &str) {
    let (state, id) = (state.clone(), id.to_owned());
    let hang_up = move || {
        if let Some(wrapper) = crate::connections::wrapper(&state, &id)
            && let Err(error) = vapor_os::process::hang_up(wrapper)
        {
            eprintln!("vapord: could not end the program of a closed session: {error}");
        }
    };
    let _ = crate::blocking::run(hang_up).await;
}

/// Waits a moment for a session's wrapper to end, while it is `wanted`.
async fn ends(state: &DaemonState, id: &str, wanted: impl Fn() -> bool) {
    let since = Instant::now();
    while wanted() && since.elapsed() < CLOSING && runs(state, id).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits for the wrapper of a session that ended, and names the pane that it leaves.
async fn leaves(state: &DaemonState, id: &str) -> Option<String> {
    let closed = || state.get_task(id).filter(|task| ended(task).is_some());
    let how = closed().as_ref().and_then(ended);
    if matches!(how, Some(Ended::Closed | Ended::GroupClosed)) {
        // Rex waits a minute or more with this, so that the person can take the close back.
        hang_up(state, id).await;
    }
    ends(state, id, || closed().is_some()).await;
    let task = closed()?;
    let block = task.rex_block.clone()?;
    // Where the person started the session, the shell is theirs.
    if opened_here(&task) {
        // [missions.recover] For an older opening the task can be the only
        // record of the pane. A retry can replace its block even before
        // the lost-session check runs. The sweep rechecks recovery.
        if mission_of(&task).is_some() && state.finished_here(&task) {
            rex_link::remember_session_pane(state, &task.rex_session, &block);
        }
        rex_link::clear_shell(state, &block, &task.cwd).await;
    }
    Some(block)
}

/// The conversation that a session goes on with in a new pane, and the login that has it.
pub(crate) fn conversation(task: &TaskRecord) -> Option<(&str, &str)> {
    let known = task.facets.get(NATIVE_SESSION_FACET)?;
    let id = known["id"].as_str()?.trim();
    let account = known["account_id"].as_str()?;
    (!id.is_empty()).then_some((id, account))
}

/// A switch can commit before the new client reports a conversation. Until
/// then only the previous client can open the recorded conversation.
pub(crate) fn subscription_provider(task: &TaskRecord) -> Option<ProviderKind> {
    // Connections pin their source. OpenCode uses a subscription provider's
    // name for its wrapper, and the login identifies the actual client.
    if task.uses_connection() || super::sessions::client(task) == Client::OpenCode {
        return None;
    }
    task.conversation_provider()
}

/// Opens a new pane that continues a session's conversation, and sends `prompt` first. A
/// session without a conversation starts again, with `prompt` or else with the one that it had.
/// It changes nothing when the session's pane is open, or when the same `key` opened it before.
pub(crate) async fn reopen(
    state: &DaemonState,
    session: &str,
    key: &str,
    prompt: Option<String>,
) -> Result<String, No> {
    reopen_inner(state, session, key, prompt, false).await
}

async fn reopen_inner(
    state: &DaemonState,
    session: &str,
    key: &str,
    prompt: Option<String>,
    needs_conversation: bool,
) -> Result<String, No> {
    let (state, id, key) = (state.clone(), session.to_owned(), key.to_owned());
    let opened = crate::spawn_background(async move {
        // Check before asking a shell to leave its pane.
        let recovered = if let Some(task) = state.get_task(&id)
            && ended(&task).is_some()
            && successor(&state, &task).is_none()
        {
            lost::folder(&state, &task.cwd)?;
            connections::reopen(&state, &task, prompt.as_deref(), needs_conversation).await?
        } else {
            None
        };
        let old = leaves(&state, &id).await;
        let program = session_program(&state).await;
        let before = state.get_task(&id).filter(|task| ended(task).is_some());
        let copy = match &before {
            Some(task) => went_on(&state, task).await,
            None => None,
        };
        let _turn = state.session_turn().lock().await;
        let task = state.get_task(&id).ok_or_else(unknown)?;
        let again = task.facets.get(OPENING).is_some_and(|last| *last == *key);
        if ended(&task).is_none() || (again && done(&task)) {
            return Ok(id);
        }
        // The session can have got another conversation since.
        let same = before.as_ref().and_then(conversation) == conversation(&task);
        let copy = copy.filter(|_| same);
        let runs = |id: &str| holder(&state, id).filter(|other| ended(other).is_none());
        // A session of 0.7.85 that runs has the copy too when its record says the same.
        let alike = |other: &TaskRecord| conversation(other) == conversation(&task);
        let other = successor(&state, &task);
        let other = match &copy {
            Some(copy) => runs(copy).or(other.filter(alike)),
            None => other,
        };
        if let Some(other) = other {
            return Ok(other.id);
        }
        lost::folder(&state, &task.cwd)?;
        let current =
            connections::reopen(&state, &task, prompt.as_deref(), needs_conversation).await?;
        // A wrapper or the files may have changed while this request waited for the lock.
        if recovered != current
            || (needs_conversation && current.is_none() && conversation(&task).is_none())
        {
            return Err(No::new(
                Refusal::Failed,
                "The session changed. Open it again from Closed.",
            ));
        }
        rex_link::ready(&state).await?;
        let program = match program {
            Ok(program) => program,
            Err(no) => {
                state.recovery_program_failed(&task, &key, &no.1).await;
                return Err(no);
            }
        };
        let mut next = task.clone();
        if let Some(native) = current {
            next.facets.insert(NATIVE_SESSION_FACET.into(), native);
        }
        DaemonState::count_recovery(&mut next, &key)?;
        allow(&state, &id, &key).await?;
        let run = state.saved_run(&task).await;
        let checkpoint = run.as_ref().map(|run| run.options.clone());
        if !task.uses_connection() {
            recover_limits(&state, &mut next, checkpoint).await?;
        }
        if let Some(known) = next.facets.get_mut(NATIVE_SESSION_FACET)
            && let Some(copy) = copy
        {
            known["id"] = copy.into();
        }
        backfill_mission_folder(&state, &mut next).await;
        open_again(&mut next, &key, prompt);
        lost::remember(&task, &mut next);
        let task = state.save_opening(task, next).await.map_err(|_| {
            No::new(
                Refusal::Failed,
                "Vapor couldn't save the session. Try opening it again.",
            )
        })?;
        if let Some(run) = run {
            state.spend_run(run).await;
        }
        launch(&state, &task, old, program).await?;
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

/// Restores `vapor.mission.folder` when reopening a worker created before it was recorded,
/// provided `task.cwd` is a linked worktree of the mission's folder.
async fn backfill_mission_folder(state: &DaemonState, task: &mut TaskRecord) {
    let Some((mission_id, Role::Worker)) = mission_of(task) else {
        return;
    };
    if missions::mission_folder(task).is_some() {
        return;
    }
    let mission_id = mission_id.to_owned();
    let cwd = task.cwd.clone();
    let state_bg = state.clone();
    let id_bg = mission_id.clone();
    let folder = crate::blocking::run(move || {
        let db = state_bg.vapor_store().ok()?;
        let mission = db.mission_record(&id_bg).ok()??;
        is_linked_worktree_of(&cwd, &mission.folder).then_some(mission.folder)
    })
    .await
    .ok()
    .flatten();
    if let Some(folder) = folder {
        task.facets.insert(
            missions::FACET.into(),
            missions::facet_in(&mission_id, Role::Worker, Some(&folder)),
        );
    }
}

fn is_linked_worktree_of(cwd: &str, mission_folder: &str) -> bool {
    vapor_providers::folder_trust::mission_worktree_repository(
        Path::new(cwd),
        Path::new(mission_folder),
    )
    .is_some()
}

/// The logins that are signed in on this machine.
async fn logins_here(state: &DaemonState) -> Vec<AccountRecord> {
    let (host, name) = (state.host_id(), local_hostname());
    let mut logins = state.accounts().await;
    logins.retain(|login| local_enrollment(login, Some(host), &name));
    logins
}

/// The copy that a session went on in after its record was written. Vapor 0.7.85 kept the ID
/// from before the copy. One that no other session has comes first. If another session has them
/// all, it goes on with this conversation.
async fn went_on(state: &DaemonState, task: &TaskRecord) -> Option<String> {
    let claude = subscription_provider(task) == Some(ProviderKind::Claude);
    let (id, login) = conversation(task).filter(|_| claude)?;
    let (id, login, session) = (id.to_owned(), login.to_owned(), task.id.clone());
    let (logins, state) = (logins_here(state).await, state.clone());
    let find = move || {
        let home = state.effective_home_dir();
        let copies = untracked::copied_for_login(&home, &logins, &login, &id);
        let free = |copy: &&String| holder(&state, copy).is_none_or(|task| task.id == session);
        copies.iter().find(free).or(copies.first()).cloned()
    };
    crate::blocking::run(find).await.ok()?
}

/// The conversation that `id` leads to, and the session that has that one. Claude Code opens
/// the conversation of another login as a copy with its own ID, and the original stops growing.
/// If the agent worked in several copies, the person says which one.
async fn newest(state: &DaemonState, id: &str) -> Result<(String, Option<TaskRecord>), No> {
    let logins = logins_here(state).await;
    let (home, first) = (state.effective_home_dir(), id.to_owned());
    let find = move || untracked::goes_on(&home, &logins, &first);
    let places = crate::blocking::run(find).await.unwrap_or_default();
    if places.len() > 1 {
        let (open, now) = ("vapor sessions resume", DaemonState::now_secs());
        let ask = vapor_providers::claude::which_one(&places, open, now);
        return Err(No::new(Refusal::Failed, ask));
    }
    let place = places.into_iter().next();
    let ids = place.map_or_else(|| vec![id.to_owned()], |place| place.ids);
    let newest = &ids[ids.len() - 1];
    let mut session = holder(state, newest);
    for older in ids.iter().rev() {
        if session.is_none()
            && let Some(task) = holder(state, older)
            && went_on(state, &task).await.as_ref() == Some(newest)
        {
            session = Some(task);
        }
    }
    let session = session.or_else(|| ids.iter().rev().find_map(|id| left(state, id)));
    Ok((newest.clone(), session))
}

/// Goes on with what `id` names in a new pane: a session, or a Claude conversation that ran
/// outside Vapor. None: nobody knows it.
pub(crate) async fn resume(state: &DaemonState, id: &str) -> Result<Option<String>, No> {
    // A running session has the conversation open. One that ended can have kept an old ID.
    let (id, known) = match holder(state, id) {
        Some(task) if ended(&task).is_none() || task.uses_connection() => {
            (id.to_owned(), Some(task))
        }
        _ if is_conversation_id(id) => newest(state, id).await?,
        known => (id.to_owned(), known),
    };
    if let Some(task) = known {
        if conversation(&task).is_none()
            && ended(&task).is_some()
            && !connections::unreported(&task)
        {
            return Err(No::new(
                Refusal::Failed,
                "This session has no saved conversation, so review its request in Closed on the Vapor screen.",
            ));
        }
        let key = rex_link::random();
        let opened = reopen_inner(state, &task.id, &key, None, true).await;
        return opened.map(Some);
    }
    if !is_conversation_id(&id) {
        return Ok(None);
    }
    let state = state.clone();
    // The files that this puts in place belong to the new pane, also when nobody waits for it.
    let adopted = crate::spawn_background(async move { adopt(&state, &id).await });
    let failed = |_| {
        Err(No::new(
            Refusal::Failed,
            "Vapor couldn't open the conversation.",
        ))
    };
    adopted.await.unwrap_or_else(failed)
}

/// Makes a session of a Claude conversation that ran outside Vapor.
async fn adopt(state: &DaemonState, conversation: &str) -> Result<Option<String>, No> {
    let program = session_program(state).await;
    let _turn = state.session_turn().lock().await;
    // The same request may have come twice.
    if let Some(task) = holder(state, conversation) {
        return Ok(Some(task.id));
    }
    connections::logins(state)?;
    rex_link::ready(state).await?;
    let logins = logins_here(state).await;
    let (home, id) = (state.effective_home_dir(), conversation.to_owned());
    let find = move || untracked::locate(&home, &logins, &id, DaemonState::now_secs());
    let found = crate::blocking::run(find).await;
    let found = found.unwrap_or_else(|_| Err("Vapor couldn't look for it.".into()));
    let Some(found) = found.map_err(|why| No::new(Refusal::Failed, why))? else {
        return Ok(None);
    };
    connections::ordinary(state, &found.cwd).await?;
    let known = json!({"id": conversation, "account_id": found.account.0});
    let mut native = known.clone();
    native["provider"] = json!(ProviderKind::Claude);
    let facets = BTreeMap::from([
        (RESUME_FACET.to_owned(), known),
        (NATIVE_SESSION_FACET.to_owned(), native),
    ]);
    let short = conversation.split('-').next().unwrap_or_default();
    let prompt = format!("Resume Claude conversation {short}");
    let id = rex_link::random();
    let task = blank(
        state,
        id,
        ProviderKind::Claude,
        found.cwd,
        prompt,
        None,
        facets,
    )?;
    let program = program?;
    let opened = match state.add_session(task.clone()).await {
        Ok(()) => launch(state, &task, None, program).await,
        Err(_) => Err(unsaved()),
    };
    if let Some(files) = found.adoption {
        if opened.is_ok() {
            files.keep();
        } else {
            let _ = crate::blocking::run(move || drop(files)).await;
        }
    }
    if let Err(no) = opened {
        // Without its files the session can't come back. The next try finds the conversation.
        let _ = state.dismiss_task(&task.id).await;
        return Err(no);
    }
    Ok(Some(task.id))
}

fn open_again(task: &mut TaskRecord, key: &str, prompt: Option<String>) {
    // A person reopening a session uses a random key and sends no prompt.
    let managed = prompt.is_some() && matches!(mission_of(task), Some((_, Role::Worker)));
    // A checkpoint can know about changes made inside the client. A normal close
    // has only the wrapper's registration, or the last resume from an older wrapper.
    let mut options = saved_options(task).cloned();
    if let Some(provider) = subscription_provider(task)
        && let Some((_, login)) = conversation(task)
        && !login.is_empty()
        && (provider != task.provider || task.account_id.as_ref().is_none_or(|id| id.0 != login))
    {
        task.account_id = Some(vapor_proto::AccountId(login.to_owned()));
        task.tier = None;
        if provider != task.provider {
            task.provider = provider;
            task.model = None;
            // Only a different client needs a different model name.
            if let Some(Value::Object(saved)) = &mut options {
                saved.remove("model");
            }
        }
    }
    if let Some(options) = &options {
        task.facets.insert(OPTIONS.into(), options.clone());
    }
    let resume = conversation(task).map(|(id, account)| {
        let mut resume = json!({"id": id, "account_id": account});
        if let Some(prompt) = &prompt {
            resume["prompt"] = json!(prompt);
        }
        if let Some(options) = options {
            resume["options"] = options;
        }
        resume
    });
    crate::tasks::back_in_rex(task);
    for facet in [
        RESUME_FACET,
        ENDED,
        super::finish::FACET,
        MISSION_KEY,
        crate::tasks::STAND_IN,
        vapor_proto::dispatch::Launched::FACET,
    ] {
        task.facets.remove(facet);
    }
    if managed {
        task.facets.insert(MISSION_KEY.into(), key.into());
    }
    if let Some(resume) = resume {
        task.facets.insert(RESUME_FACET.into(), resume);
    } else if let Some(prompt) = prompt {
        task.prompt = prompt;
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

/// Closes the pane of a session. After a restart, Rex may have started it again inside a shell.
/// That shell goes too, unless the person used it. No: Rex doesn't show the pane.
async fn close_pane(state: &DaemonState, task: &TaskRecord, block: &str) -> Result<bool, No> {
    match rex_link::close(state, block).await? {
        Closing::Closed => return Ok(true),
        Closing::Unknown => return Ok(false),
        Closing::Shell => {}
    }
    hang_up(state, &task.id).await;
    ends(state, &task.id, || true).await;
    if opened_here(task) {
        rex_link::clear_shell(state, block, &task.cwd).await;
        rex_link::close(state, block).await?;
    }
    Ok(true)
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
        closed = close_pane(state, &task, block).await?;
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

/// Closes the pane of a session that ended by itself or went away with Rex. The pane stays while
/// somebody uses a shell in it.
pub(crate) async fn clear(state: &DaemonState, session: &str) {
    let left = || {
        let task = state.get_task(session)?;
        let alone = matches!(ended(&task), Some(Ended::Exited | Ended::Lost));
        task.rex_block.filter(|_| alone)
    };
    if left().is_none() {
        return;
    }
    leaves(state, session).await;
    let _turn = state.session_turn().lock().await;
    // The person may have opened it again. A client that still runs only lost touch with Vapor.
    if let Some(block) = left()
        && !runs(state, session).await
        && let Some(layout) = rex_link::layout(state)
        && let Some(pane) = layout.pane(&block)
    {
        rex_link::close_ended(state, pane).await;
    }
}

#[cfg(test)]
#[path = "actions_tests.rs"]
pub(crate) mod tests;
