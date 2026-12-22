// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Missions, for the screen and for `vapor mission`.
//!
//! What is stored is in `vapor_store::missions`. The program that keeps a mission going is in
//! `crate::missions`. This file only reads, writes down what the person or a session asks
//! for, and wakes that program.

use super::actions::{self, NewSession};
use super::{No, Reply, models};
use crate::events_v2::Guard;
use crate::state::DaemonState;
use crate::tokens::Writer;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use std::sync::Arc;
use vapor_core::missions::{Manager, shown};
use vapor_proto::home::{
    HomeReply, LogKind, LogLine, Mission, MissionAct, Need, NeedKind, Refusal, Role, Secs, Session,
    Target,
};
use vapor_proto::missions::{
    self as wire, Act, Author, Edit, Entry, EntryKind, MissionRecord, Shown, Status, Worker,
};
use vapor_store::VaporStore;
use vapor_store::missions::{Listed, NewEntry, NewMission};

/// How much of a mission the screen gets. The chat has the rest.
const LINES: usize = 6;
const WORDS: usize = 300;
/// Older archived missions are in `vapor mission list --all`.
const ARCHIVED: usize = 30;

/// Runs `work` on the database, away from the async threads.
async fn db<T: Send + 'static>(
    state: &DaemonState,
    work: impl FnOnce(&VaporStore, Secs) -> Result<T, String> + Send + 'static,
) -> Result<T, No> {
    let state = state.clone();
    crate::blocking::run(move || {
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        work(&db, DaemonState::now_secs())
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|done| done)
    .map_err(|say| No::new(Refusal::Failed, say))
}

/// A mission changed, so the screen and the manager look at it.
fn changed(state: &DaemonState) {
    super::touch(state);
    state.mission_wake().notify_one();
}

// ---- What the screen shows ----

pub(crate) fn read(state: &DaemonState, sessions: &[Session], needs: &[Need]) -> Vec<Mission> {
    let missions = state
        .vapor_store()
        .map_err(|e| e.to_string())
        .and_then(|db| db.missions(LINES));
    let missions = missions.unwrap_or_default();
    let title = |id: &str| {
        let mission = missions.iter().find(|m| m.mission.id == id);
        mission.map_or("another mission", |m| m.mission.title.as_str())
    };
    let archived = |m: &&Listed| m.mission.status == Status::Archived;
    let open = missions.iter().filter(|m| !archived(m));
    let archived = missions.iter().filter(archived).take(ARCHIVED);
    open.chain(archived)
        .map(|listed| {
            let mission = &listed.mission;
            let manager = Manager::read(&listed.manager, 0).0;
            let line = |entry: &Entry| LogLine {
                at: entry.at,
                kind: kind(entry.kind),
                by: by(entry, &mission.id, title),
                text: match entry.kind {
                    EntryKind::Brief => "Wrote the brief.".into(),
                    _ => start_of(&entry.text),
                },
            };
            Mission {
                id: mission.id.clone(),
                title: mission.title.clone(),
                brief: start_of(&mission.brief),
                folder: mission.folder.clone(),
                state: state_of(mission, &manager, sessions, needs),
                status: mission.status_line.clone(),
                next_check: mission.check_at,
                chat: mission.chat.clone(),
                workers: manager
                    .workers
                    .iter()
                    .filter(|w| w.holds_place())
                    .filter_map(|w| w.session.clone())
                    .collect(),
                log: listed.log.iter().rev().map(line).collect(),
                updated: mission.updated,
            }
        })
        .collect()
}

fn state_of(
    mission: &MissionRecord,
    manager: &Manager,
    sessions: &[Session],
    needs: &[Need],
) -> vapor_proto::home::MissionState {
    let asked = needs
        .iter()
        .any(|n| n.kind == NeedKind::Question && n.mission.as_ref() == Some(&mission.id));
    shown(mission, manager, asked, |id| {
        sessions.iter().find(|s| s.id == id).map(|s| s.state)
    })
}

fn start_of(text: &str) -> String {
    match text.char_indices().nth(WORDS) {
        Some((end, _)) => format!("{}…", text[..end].trim_end()),
        None => text.into(),
    }
}

const fn kind(kind: EntryKind) -> LogKind {
    match kind {
        EntryKind::Brief => LogKind::Brief,
        EntryKind::Result => LogKind::Result,
        EntryKind::Decision => LogKind::Decision,
        EntryKind::Answer => LogKind::Answer,
        EntryKind::Problem => LogKind::Problem,
        EntryKind::Note | EntryKind::Question | EntryKind::Message => LogKind::Message,
    }
}

fn by<'a>(entry: &Entry, mission: &str, title: impl Fn(&str) -> &'a str) -> String {
    match &entry.author {
        Author::Person => "you".into(),
        Author::Manager => "manager".into(),
        Author::Vapor => "Vapor".into(),
        Author::Chat => "chat".into(),
        Author::Worker => entry
            .session
            .as_deref()
            .and_then(|session| wire::short_name(mission, session))
            .unwrap_or("worker")
            .into(),
        Author::Mission(id) => title(id).into(),
    }
}

// ---- What the person does on the screen ----

/// Starts a mission with `prompt` as its brief. The same `key` never starts two.
pub(crate) async fn start(
    state: &DaemonState,
    key: String,
    prompt: String,
    folder: Option<String>,
) -> Reply {
    let choices = models::choices(state);
    let folder = folder
        .or(choices.default.folder)
        .or_else(|| choices.folders.first().cloned())
        .unwrap_or_else(|| state.effective_home_dir().to_string_lossy().into_owned());
    let new = NewMission {
        key,
        title: title(&prompt),
        brief: prompt,
        folder,
        by: Author::Person,
    };
    let (mission, _) = db(state, move |db, now| db.create_mission(&new, now)).await?;
    if mission.chat.is_none()
        && let Err(No(_, why)) = open_chat(state, &mission).await
    {
        let line = NewEntry {
            author: Author::Vapor,
            kind: EntryKind::Problem,
            text: format!("The chat didn't open. The mission goes on without it. {why}"),
            session: None,
            key: Some("no-chat".into()),
        };
        let id = mission.id.clone();
        db(state, move |db, now| db.add_to_mission(&id, &line, now)).await?;
    }
    changed(state);
    Ok(HomeReply::Started { id: mission.id })
}

/// The first line of the prompt that says something. The chat finds a better one.
fn title(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(|l| l.trim_start_matches(['#', '-', '*', ' ', '\t']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("Mission");
    let clean: String = line.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= 60 {
        return clean;
    }
    let cut: String = clean.chars().take(60).collect();
    let end = cut.rfind(' ').filter(|end| *end > 30).unwrap_or(cut.len());
    format!("{}…", cut[..end].trim_end())
}

pub(crate) async fn act(state: &DaemonState, id: String, act: MissionAct) -> Reply {
    set(state, id, act).await?;
    Ok(HomeReply::Done)
}

async fn set(state: &DaemonState, id: String, act: MissionAct) -> Result<MissionRecord, No> {
    let host = state.host_id().0.clone();
    let mission = db(state, move |db, now| db.set_mission(&host, &id, act, now)).await?;
    changed(state);
    if act == MissionAct::Reopen {
        // The mission goes on without its chat, so a chat that doesn't open is no refusal.
        let _ = match &mission.chat {
            Some(chat) => {
                let key = format!("{}-chat-{}", mission.id, mission.revision);
                actions::reopen(state, chat, &key, None).await
            }
            None => open_chat(state, &mission).await,
        };
    }
    Ok(mission)
}

/// The session that `id` stands for. A mission stands for its chat, which opens now when it
/// has none. Looking at an archived mission brings it back paused, so that it spends nothing.
pub(crate) async fn chat(state: &DaemonState, id: String) -> Result<String, No> {
    // The closed chat of an archived mission is also in the list of sessions.
    let mission = match state.get_task(&id).as_ref().map(wire::mission_of) {
        None => id.clone(),
        Some(Some((mission, Role::Chat))) => mission.to_owned(),
        Some(_) => return Ok(id),
    };
    let host = state.host_id().0.clone();
    let mission = db(state, move |db, now| match db.mission_record(&mission)? {
        Some(m) if m.status == Status::Archived => db
            .set_mission(&host, &m.id, MissionAct::Pause, now)
            .map(Some),
        other => Ok(other),
    });
    let Some(mission) = mission.await? else {
        return Ok(id);
    };
    changed(state);
    match mission.chat {
        Some(chat) => Ok(chat),
        None => open_chat(state, &mission).await,
    }
}

/// Opens a new chat for a mission that has none.
async fn open_chat(state: &DaemonState, mission: &MissionRecord) -> Result<String, No> {
    fresh_chat(state, &mission.id, format!("{}-chat", mission.id)).await
}

/// Opens a chat that begins with the brief and the newest log entries. The same `key` never
/// opens two.
pub(crate) async fn fresh_chat(
    state: &DaemonState,
    mission: &str,
    key: String,
) -> Result<String, No> {
    let id = mission.to_owned();
    let found = db(state, move |db, _| {
        let mission = db
            .mission_record(&id)?
            .ok_or_else(|| format!("There is no mission {id}."))?;
        Ok((db.mission_log(&id, 20)?, mission))
    });
    let (log, mission) = found.await?;
    let choices = models::choices(state);
    let family = match choices.default.target {
        Target::Model(family) => Some(family),
        Target::Mission => choices.models.first().copied(),
    };
    let new = NewSession {
        key,
        prompt: chat_prompt(&mission, &log),
        title: Some(mission.title),
        family: family.unwrap_or(vapor_proto::home::Family::Opus),
        effort: choices.default.effort,
        folder: mission.folder,
        mission: Some((mission.id, Role::Chat)),
    };
    actions::begin(state, new).await
}

fn chat_prompt(mission: &MissionRecord, log: &[Entry]) -> String {
    let mut prompt = String::from(include_str!("missions_chat.md"));
    if mission.status == Status::Paused {
        prompt.push_str(
            "\nThe mission is paused. Nothing starts until the person says to resume it, so \
             don't resume it by yourself.\n",
        );
    }
    // The first entry is the brief itself.
    let log: Vec<_> = log.iter().filter(|e| e.kind != EntryKind::Brief).collect();
    if !log.is_empty() {
        prompt.push_str("\nThe newest entries of the log:\n\n");
        for entry in log {
            let who = by(entry, &mission.id, |_| "another mission");
            prompt.push_str(&format!("- {who}: {}\n", start_of(&entry.text)));
        }
    }
    prompt.push_str("\nThe brief:\n\n");
    prompt.push_str(&mission.brief);
    prompt
}

// ---- The commands ----

/// Merge these behind `events_v2::guarded_read`, on the local listener only.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route(
        wire::ROUTE,
        post(command).layer(DefaultBodyLimit::max(256 * 1024)),
    )
}

/// Who runs a command.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Caller {
    Person,
    /// A session of a mission.
    Member {
        mission: String,
        role: Role,
        session: String,
    },
    /// Any other session. It may look, and nothing else.
    Other,
}

impl Caller {
    fn author(&self) -> Author {
        match self {
            Self::Member {
                role: Role::Chat, ..
            } => Author::Chat,
            Self::Member { .. } => Author::Worker,
            Self::Person | Self::Other => Author::Person,
        }
    }

    fn session(&self) -> Option<String> {
        match self {
            Self::Member { session, .. } => Some(session.clone()),
            Self::Person | Self::Other => None,
        }
    }

    /// A mission is changed by the person and by its own chat. A worker writes to the log.
    fn may_change(&self, mission: &str) -> Result<(), No> {
        let may = match self {
            Self::Person => true,
            Self::Member {
                mission: own, role, ..
            } => own == mission && *role == Role::Chat,
            Self::Other => false,
        };
        if may {
            return Ok(());
        }
        Err(No::new(
            Refusal::NotAllowed,
            "Only the person and the mission's own chat can change it. A worker writes what it \
             found into the log: vapor mission log \"TEXT\"",
        ))
    }
}

async fn command(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    Json(request): Json<wire::Request>,
) -> Response {
    let caller = match guard.authenticated_writer(&headers) {
        Err((status, _)) => return status.into_response(),
        Ok(Writer::Wrapper { session } | Writer::Session { session }) => member(&state, &session),
        // A session that lost its own token must not pass for the person.
        Ok(Writer::Person) => {
            match crate::connections::not_from_a_session(&state, peer.map(|p| p.0.0)) {
                Ok(()) => Caller::Person,
                Err(_) => Caller::Other,
            }
        }
    };
    let reply = answer(&state, &caller, request).await;
    Json(reply.unwrap_or_else(|No(_, say)| wire::Reply::Refused { say })).into_response()
}

fn member(state: &DaemonState, session: &str) -> Caller {
    let task = state
        .task_id_for_session(session)
        .and_then(|id| state.get_task(&id));
    match task.as_ref().and_then(|t| Some((t, wire::mission_of(t)?))) {
        Some((task, (mission, role))) => Caller::Member {
            mission: mission.into(),
            role,
            session: task.id.clone(),
        },
        None => Caller::Other,
    }
}

/// Finds the mission that a command names, or the one that the session belongs to.
async fn find(
    state: &DaemonState,
    caller: &Caller,
    name: Option<String>,
) -> Result<MissionRecord, No> {
    let name = match (name, caller) {
        (Some(name), _) => name,
        (None, Caller::Member { mission, .. }) => mission.clone(),
        (None, _) => {
            return Err(No::new(
                Refusal::Failed,
                "Say which mission. `vapor mission list` shows them.",
            ));
        }
    };
    db(state, move |db, _| {
        if let Some(mission) = db.mission_record(&name)? {
            return Ok(mission);
        }
        let mut found = db.mission_records()?;
        found.retain(|m| m.title.to_lowercase() == name.to_lowercase());
        if found.len() > 1 {
            found.retain(|m| m.status != Status::Archived);
        }
        match (found.pop(), found.is_empty()) {
            (Some(mission), true) => Ok(mission),
            (Some(_), false) => Err(format!(
                "Several missions are called {name}. Use an ID from `vapor mission list`."
            )),
            (None, _) => Err(format!(
                "There is no mission {name}. `vapor mission list` shows them."
            )),
        }
    })
    .await
}

async fn answer(
    state: &DaemonState,
    caller: &Caller,
    request: wire::Request,
) -> Result<wire::Reply, No> {
    use wire::Request;
    match request {
        Request::List { all } => {
            let missions = look(state, None, 0).await?;
            let kept = |m: &Shown| all || m.mission.status != Status::Archived;
            Ok(wire::Reply::Missions {
                missions: missions.into_iter().filter(kept).collect(),
            })
        }
        Request::Show { mission, log } => {
            let id = find(state, caller, mission).await?.id;
            show(state, id, log as usize).await
        }
        Request::Log {
            to,
            kind,
            text,
            key,
        } => {
            let (id, line) = entry(state, caller, to, kind, text, key).await?;
            let seq = db(state, move |db, now| db.add_to_mission(&id, &line, now)).await?;
            changed(state);
            Ok(wire::Reply::Logged { seq })
        }
        Request::Edit { mission, edit } => {
            let id = find(state, caller, mission).await?.id;
            caller.may_change(&id)?;
            save(state, caller, id.clone(), edit).await?;
            show(state, id, 0).await
        }
        Request::Set { mission, act } => {
            let id = find(state, caller, mission).await?.id;
            caller.may_change(&id)?;
            set(state, id.clone(), act).await?;
            show(state, id, 0).await
        }
        Request::StartWorker {
            mission,
            brief,
            model,
            effort,
        } => {
            let mission = find(state, caller, mission).await?;
            let usual = || match models::choices(state).default.target {
                Target::Model(family) => Some(family),
                Target::Mission => None,
            };
            let model = model
                .or_else(|| mission.models.first().copied())
                .or_else(usual)
                .unwrap_or(vapor_proto::home::Family::Opus);
            let start = Act::Start {
                client: model.client(),
                model,
                effort,
                brief,
            };
            work(state, caller, mission, start).await
        }
        Request::TellWorker {
            mission,
            worker: session,
            text,
        } => {
            let mission = find(state, caller, mission).await?;
            work(state, caller, mission, Act::Tell { session, text }).await
        }
        Request::StopWorker {
            mission,
            worker: session,
        } => {
            let mission = find(state, caller, mission).await?;
            work(state, caller, mission, Act::Stop { session }).await
        }
    }
}

async fn save(state: &DaemonState, caller: &Caller, id: String, edit: Edit) -> Result<(), No> {
    let (by, session) = (caller.author(), caller.session());
    db(state, move |db, now| {
        db.edit_mission(&id, &edit, by, session.as_deref(), now)
    })
    .await?;
    changed(state);
    Ok(())
}

/// The log that a `vapor mission log` writes to, and what it writes.
async fn entry(
    state: &DaemonState,
    caller: &Caller,
    to: Option<String>,
    kind: EntryKind,
    text: String,
    key: String,
) -> Result<(String, NewEntry), No> {
    let to = match (&to, caller) {
        (_, Caller::Other) => {
            return Err(No::new(
                Refusal::NotAllowed,
                "Only the person and a mission's own sessions write to a log.",
            ));
        }
        _ => find(state, caller, to).await?.id,
    };
    let own = matches!(caller, Caller::Member { mission, .. } if *mission == to);
    let line = NewEntry {
        // The manager wakes on a message, a result, and a problem. A note waits.
        kind: match kind {
            _ if !own => EntryKind::Message,
            EntryKind::Result | EntryKind::Problem => kind,
            _ => EntryKind::Note,
        },
        author: match caller {
            Caller::Member { mission, .. } if !own => Author::Mission(mission.clone()),
            _ => caller.author(),
        },
        text,
        session: caller.session(),
        key: Some(key),
    };
    Ok((to, line))
}

async fn work(
    state: &DaemonState,
    caller: &Caller,
    mission: MissionRecord,
    act: Act,
) -> Result<wire::Reply, No> {
    caller.may_change(&mission.id)?;
    let name = crate::missions::act(state, &mission.id, caller.author(), act)
        .await
        .map_err(|say| No::new(Refusal::Failed, say))?;
    changed(state);
    Ok(wire::Reply::Worker { name })
}

async fn show(state: &DaemonState, id: String, log: usize) -> Result<wire::Reply, No> {
    let mission = look(state, Some(id), log).await?.pop();
    let mission = mission.ok_or_else(|| No::new(Refusal::Gone, "This mission is gone."))?;
    Ok(wire::Reply::Mission {
        mission: Box::new(mission),
    })
}

/// One mission or all of them, with the newest `log` entries of each.
async fn look(state: &DaemonState, id: Option<String>, log: usize) -> Result<Vec<Shown>, No> {
    let reader = state.clone();
    db(state, move |db, _| {
        let (_, sessions, _) = super::sessions::read(&reader);
        let needs = super::needs::read(&reader);
        let mut missions = db.missions(log)?;
        missions.retain(|m| id.as_ref().is_none_or(|id| m.mission.id == *id));
        let shown = missions.into_iter().map(|listed| {
            let manager = Manager::read(&listed.manager, 0).0;
            let state = state_of(&listed.mission, &manager, &sessions, &needs);
            let workers = manager.workers.into_iter().map(|w| Worker {
                state: w
                    .session
                    .as_ref()
                    .and_then(|id| sessions.iter().find(|s| s.id == *id))
                    .map(|s| s.state),
                name: w.name,
                model: w.model,
                effort: w.effort,
                brief: w.brief,
                session: w.session,
            });
            Shown {
                state,
                workers: workers.collect(),
                log: listed.log,
                mission: listed.mission,
            }
        });
        Ok(shown.collect())
    })
    .await
}

#[cfg(test)]
#[path = "missions_tests.rs"]
mod tests;
