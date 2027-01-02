// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Missions, for the screen and for `vapor mission`.
//!
//! What is stored is in `vapor_store::missions`. The program that keeps a mission going is in
//! `crate::missions`. This file reads, writes down what the person or a session asks for, and
//! wakes that program.

use super::actions::{self, NewSession, Started};
use super::{No, Reply, models, usage};
use crate::events_v2::Guard;
use crate::http::PrivateJson;
use crate::state::DaemonState;
use crate::tokens::Writer;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use vapor_core::missions::{
    Count, Manager, Stage, StopOutcome, Worker as Hired, finished_with_sessions, for_a_model,
    model_for, shown,
};
use vapor_core::naming::title_from_intent;
use vapor_core::secrets::redact_secrets;
use vapor_proto::TaskState;
use vapor_proto::home::{
    Choice, Family, Home, HomeReply, LogKind, LogLine, Mission, MissionAct, MissionState, Need,
    Refusal, Role, Secs, Session, SessionState, Target,
};
use vapor_proto::missions::{
    self as wire, Act, Author, Entry, EntryKind, Limit, MissionRecord, Shown, Status, StopPolicy,
    Worker, mission_of,
};
use vapor_store::VaporStore;
use vapor_store::missions::{Listed, NewEntry, NewMission};

pub(crate) mod findings;

/// How much of a mission the screen gets. Its chat and `vapor mission show` have the rest.
const LINES: usize = 12;
const WORDS: usize = 300;
const BRIEF: usize = 2_000;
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
    // A new mission gets its letters.
    state.used().wake.notify_one();
}

/// Check for changes made during a rollback before scheduling any work.
pub(crate) fn move_old(state: &DaemonState, db: &VaporStore) {
    if !import(state, db, DaemonState::now_secs()) {
        state.mission_memory().wait_for_import();
    }
    let _ = usage::managed(state, db);
}

pub(crate) fn import(state: &DaemonState, db: &VaporStore, now: Secs) -> bool {
    let folder = state.database_path().map(|p| p.with_file_name("missions"));
    match db.move_old_missions(&state.host_id().0, folder.as_deref(), now) {
        Ok(unread) => {
            for line in unread {
                eprintln!("vapord: {line}");
            }
            true
        }
        Err(e) => {
            eprintln!("vapord: couldn't import saved missions: {e}");
            false
        }
    }
}

// ---- What the screen shows ----

pub(crate) fn read(state: &DaemonState, sessions: &[Session], needs: &[Need]) -> Vec<Mission> {
    let recovering = state.notifications().recovering_results();
    let mut missions = state
        .vapor_store()
        .map_err(|e| e.to_string())
        .and_then(|db| db.list_missions(None, LINES))
        .unwrap_or_else(|_| {
            state.notifications().retry_read();
            Vec::new()
        });
    for listed in &mut missions {
        vapor_store::missions::checking_result(&mut listed.mission, recovering);
        state.mission_memory().show_checks(&mut listed.mission);
    }
    let title = |id: &str| {
        let other = missions.iter().find(|m| m.mission.id == id);
        other.map_or("another mission".into(), |m| m.mission.title.clone())
    };
    let mut reports = findings::Reports::default();
    let (archived, open): (Vec<_>, Vec<_>) = missions
        .iter()
        .partition(|m| m.mission.status == Status::Archived);
    let (recent, older) = archived.split_at(ARCHIVED.min(archived.len()));
    let mut rows: Vec<_> = open
        .into_iter()
        .chain(recent.iter().copied())
        .map(|listed| {
            let used = state.used().of(&listed.mission.id);
            let (mut row, items) = on_the_screen(listed, sessions, needs, title);
            state
                .mission_memory()
                .show_scaling(&listed.mission, &mut row.summary);
            reports.remember(&row.id, row.state, items);
            Mission {
                code: used.code,
                fuel: used.fuel,
                ..row
            }
        })
        .collect();
    reports.include_archives(older);
    for row in &mut rows {
        row.findings.extend(reports.summary(&row.id));
    }
    rows
}

fn session_state(sessions: &[Session]) -> impl Fn(&str) -> Option<SessionState> + Copy {
    |id| {
        let session = sessions.iter().find(|s| s.id == id)?;
        Some(super::sessions::mission_activity(
            session.state,
            session.turn_end,
        ))
    }
}

// [missions.list] The list groups launching and working tasks together.
// Wait for the manager to confirm the opening before counting work. Keep
// questions, usage limits, and results visible even if they arrive first.
fn worker_state(
    worker: &Hired,
    state: impl Fn(&str) -> Option<SessionState>,
) -> Option<SessionState> {
    let activity = worker.session.as_deref().and_then(state)?;
    if matches!(worker.stage, Stage::Opening { .. }) && activity == SessionState::Working {
        return None;
    }
    Some(activity)
}

// [missions.recover] Show only the known limit. The next check can be for
// a worker or a watch, before another manager turn is allowed.
fn rejected_action_limit(mission: &MissionRecord, manager: &Manager) -> Option<usize> {
    (mission.status == Status::Active && manager.trouble.too_many_actions())
        .then_some(vapor_core::missions::MAX_ACTIONS)
}

/// Only the list and the command see a pause. Keep the saved schedule and
/// the person's choice intact for a version that can read this manager.
fn for_display<'a>(
    listed: &'a Listed,
    sessions: &[Session],
    needs: &[Need],
) -> (std::borrow::Cow<'a, MissionRecord>, Manager, bool) {
    let mut mission = std::borrow::Cow::Borrowed(&listed.mission);
    let (manager, problem) = Manager::read(&listed.manager, 0);
    // A fallback manager has no findings. Propagate the failed read
    // through both list projections even when the log itself is intact.
    let incomplete = listed.incomplete || problem.is_some();
    // [missions.stop] A manager's provisional answer can precede the last worker.
    if mission.done
        && mission.auto_stop.is_some()
        && mission.status != Status::Archived
        && (!finished_with_sessions(&mission, &manager, session_state(sessions))
            // [queue.changed] A declared question can outlive its session.
            || needs.iter().any(|need| {
                need.kind == vapor_proto::home::NeedKind::Question
                    && need.mission.as_ref() == Some(&mission.id)
                    && need.session.is_some()
            }))
        && mission
            .checks
            .as_ref()
            .is_none_or(|checks| checks.problem.is_none())
    {
        let mission = mission.to_mut();
        mission.done = false;
        mission.status_line = match mission.chat.as_deref().and_then(session_state(sessions)) {
            Some(SessionState::Working) => "The chat is working.",
            Some(SessionState::NeedsYou) => "The chat needs your answer.",
            Some(SessionState::WaitingForUsage { .. }) => "The chat is waiting for usage.",
            _ => "Vapor hasn’t confirmed the result.",
        }
        .into();
    }
    if let Some(problem) = problem {
        let mission = mission.to_mut();
        if mission.status != Status::Archived {
            mission.status = Status::Paused;
            mission.check_at = None;
        }
        mission.status_line = problem.text;
    } else if mission.status == Status::Active {
        let mut workers = manager.workers.iter().filter(|w| w.holds_place());
        let weaker = workers.find_map(|w| w.weaker.clone());
        let full = manager.limit.full.map(|full| {
            let now = DaemonState::now_secs();
            full.words(now, vapor_os::terminal::utc_offset(now).unwrap_or(0))
        });
        let count = manager.limit.count.words().map(str::to_owned);
        let pacing = manager.pace.waiting.then(|| manager.pace.reason.clone());
        let rejected = rejected_action_limit(&mission, &manager).map(|limit| {
            format!("The manager proposed more than {limit} actions in its last answer. None ran.")
        });
        for why in weaker
            .into_iter()
            .chain(full)
            .chain(count)
            .chain(pacing)
            .chain(rejected)
        {
            let line = format!("{why} {}", mission.status_line);
            mission.to_mut().status_line = line.trim_end().into();
        }
    }
    if mission.done
        && let Some(why) = mission.checks.as_ref().and_then(|c| c.problem.clone())
    {
        let mission = mission.to_mut();
        mission.done = false;
        mission.status_line = why;
    }
    (mission, manager, incomplete)
}

/// [missions.list] Reuse the session list's live PR watches. A past log
/// entry about a pull request cannot establish that a watch still runs.
fn summary(
    listed: &Listed,
    mission: &MissionRecord,
    manager: &Manager,
    state: MissionState,
    sessions: &[Session],
    incomplete: bool,
) -> wire::MissionSummary {
    let landing = state == MissionState::Resting
        && sessions.iter().any(|s| {
            s.mission.as_ref() == Some(&mission.id)
                && s.section() == vapor_proto::home::SessionSection::Landing
                && (mission.chat.as_ref() == Some(&s.id)
                    || manager
                        .workers
                        .iter()
                        .any(|w| w.holds_place() && w.session.as_ref() == Some(&s.id)))
        });
    let mut summary =
        vapor_core::missions::summary(mission, manager, state, landing, &listed.reports);
    summary.incomplete = incomplete;
    // [missions.any-client] [missions.recover] for_display adds restrictions
    // the reader needs to see. An hourly wait already occupies the saved line.
    summary.status_first = summary.latest.is_some()
        && !mission.status_line.is_empty()
        && (mission.status_line != listed.mission.status_line
            || manager.before_hourly_wait.is_some());
    summary
}

// [missions.stop] Keep as much of the final report in Missions as the
// old notice could show. Keep shorter previews for work in progress and archives.
fn status_preview(mission: &MissionRecord) -> String {
    if mission.status != Status::Paused || !mission.done {
        return start_of(&mission.status_line, WORDS);
    }
    let mut text = start_of(&mission.status_line, vapor_notify::record::MAX_BODY);
    if text != mission.status_line {
        text.push_str(&format!(
            "\nFull report · vapor mission show {}",
            mission.id
        ));
    }
    text
}

fn on_the_screen(
    listed: &Listed,
    sessions: &[Session],
    needs: &[Need],
    title: impl Fn(&str) -> String,
) -> (Mission, findings::Records) {
    let (record, manager, incomplete) = for_display(listed, sessions, needs);
    let mission = record.as_ref();
    let line = |entry: &Entry| LogLine {
        at: entry.at,
        kind: kind(entry.kind),
        by: by(entry, &mission.id, &title),
        text: match entry.kind {
            EntryKind::Brief => "Wrote the brief.".into(),
            _ => start_of(&entry.text, WORDS),
        },
    };
    // Every change sends all missions, and there can be many archived ones.
    let (brief, lines) = match mission.status {
        Status::Archived => (WORDS, 3),
        _ => (BRIEF, LINES),
    };
    let state = session_state(sessions);
    let open = open_workers(&manager, state);
    let waiting = manager.workers.iter().filter_map(|worker| {
        let why = waits(worker, mission, &manager, state)?;
        // Its session gets the same title.
        let work = title_from_intent(&worker.brief).unwrap_or_default();
        Some(format!("{} {why}: {work}", worker.name))
    });
    let current = shown(mission, &manager, has_open_request(mission, needs), state);
    let row = Mission {
        id: mission.id.clone(),
        title: mission.title.clone(),
        brief: start_of(&mission.brief, brief),
        folder: mission.folder.clone(),
        state: current,
        summary: summary(listed, mission, &manager, current, sessions, incomplete),
        status: status_preview(mission),
        findings: manager
            .expected_findings
            .into_iter()
            .map(|counts| vapor_proto::home::FindingLine {
                repair_status: None,
                text: vapor_core::missions::findings::earlier_count(counts),
                mission: None,
            })
            .collect(),
        next_check: mission.check_at,
        chat: mission.chat.clone(),
        workers: open,
        waiting: waiting.take(LINES).collect(),
        log: listed.log.iter().rev().take(lines).map(line).collect(),
        updated: mission.updated,
        code: String::new(),
        fuel: None,
        limit: mission.limit,
        models: mission.models.clone(),
        every: mission.every_secs,
        auto_stop: mission.auto_stop,
        checks: mission.checks.clone(),
        failed: mission.status == Status::Paused
            && manager.stop.outcome == Some(StopOutcome::Failed),
        report_pause: (mission.status == Status::Paused && !mission.done)
            .then(|| {
                manager
                    .plan
                    .reported_deadline(manager.wake.reported_at, manager.wake.observed_at.is_some())
            })
            .flatten()
            .map(|_| {
                use vapor_proto::home::ReportPause;
                let stop = &manager.stop;
                if mission.auto_stop.is_some_and(|p| {
                    p.holds_report(
                        u64::from(stop.checks),
                        stop.asked.is_some() || stop.outcome.is_some(),
                    )
                }) {
                    ReportPause::Limited
                } else {
                    ReportPause::Resume {
                        revision: mission.revision,
                    }
                }
            }),
    };
    (row, (mission.status, manager.findings, manager.follow_up))
}

fn open_workers(
    manager: &Manager,
    state: impl Fn(&str) -> Option<SessionState> + Copy,
) -> Vec<String> {
    let open = manager.workers.iter().filter(|w| {
        w.holds_place()
            && (!matches!(w.stage, Stage::Opening { .. }) || worker_state(w, state).is_some())
    });
    open.filter_map(|w| w.session.clone()).collect()
}

fn has_open_request(mission: &MissionRecord, needs: &[Need]) -> bool {
    needs.iter().any(|n| {
        n.kind.waits_for_person()
            && !n.waiting_for_info()
            && n.mission.as_ref() == Some(&mission.id)
    })
}

/// What a worker waits for that isn't open, such as `waits for w1`.
fn waits(
    worker: &Hired,
    mission: &MissionRecord,
    manager: &Manager,
    state: impl Fn(&str) -> Option<SessionState>,
) -> Option<String> {
    let state = |w: &Hired| worker_state(w, &state);
    match worker.stage {
        Stage::Ended {
            why: vapor_core::missions::Why::Failed,
            closing: false,
        } if mission.status == Status::Active
            && state(worker).is_none_or(|s| s == SessionState::Closed) =>
        {
            Some("closed after a failure".into())
        }
        Stage::Open | Stage::Ended { .. } => None,
        Stage::Queued if mission.status != Status::Active => Some("waits".into()),
        Stage::Queued if manager.limit.full.is_some() => Some("waits for the limit".into()),
        Stage::Queued if manager.limit.count == Count::Fails => Some("waits for the count".into()),
        // The worker can ask a question or finish before the manager clears
        // the reason why an earlier attempt had to wait.
        Stage::Opening { .. } if state(worker).is_some_and(|s| s != SessionState::Closed) => None,
        Stage::Queued | Stage::Opening { asked: false, .. } if worker.silent => {
            Some(match &worker.start_wait {
                Some(why) => {
                    let why = redact_secrets(why);
                    format!("can't start yet ({})", why.trim_end_matches('.'))
                }
                None => "can't start yet".into(),
            })
        }
        Stage::Opening { .. } => Some("is starting".into()),
        Stage::Queued if worker.retry_at > DaemonState::now_secs() => {
            Some("waits for its next try".into())
        }
        Stage::Queued => {
            let open = manager.workers.iter().filter(|w| w.holds_place());
            if open.clone().count() >= mission.max_workers as usize {
                return Some("waits for a place".into());
            }
            // Without Git, one worker at a time works in the folder.
            let mut works = open.filter(|w| state(w) != Some(SessionState::Done));
            let other = works.next().map(|w| format!("waits for {}", w.name));
            Some(other.unwrap_or_else(|| "waits".into()))
        }
    }
}

/// Home uses a title for each waiting assignment. An open reader gets the
/// actual briefs, including all waiting workers, only from the same team.
fn fill_briefs(
    listed: &Listed,
    row: &mut Mission,
    home: &Home,
    mut give: impl FnMut(&str, &str),
) -> bool {
    let (m, manager, _) = for_display(listed, &home.sessions, &home.needs);
    let state = session_state(&home.sessions);
    if m.updated != row.updated
        || m.title != row.title
        || m.id != row.id
        || m.chat != row.chat
        || open_workers(&manager, state) != row.workers
    {
        return false;
    }
    let brief = if m.status == Status::Archived {
        WORDS
    } else {
        BRIEF
    };
    // Several edits can land in a second. Check the preview itself too.
    if row.brief == start_of(&m.brief, brief) {
        row.brief.clone_from(&m.brief);
    }
    if row.status == status_preview(&m) {
        row.status.clone_from(&m.status_line);
    }
    row.waiting.clear();
    for worker in &manager.workers {
        if let Some(why) = waits(worker, &m, &manager, state) {
            let brief = redact_secrets(&worker.brief);
            row.waiting.push(format!("{} {why}\n{brief}", worker.name));
        } else if worker.holds_place()
            && let Some(session) = &worker.session
            && row.workers.contains(session)
        {
            give(session, &redact_secrets(&worker.brief));
        }
    }
    true
}

/// Keep the shared Home preview small. Only a reader on the Log tab needs
/// a page of original entries, including the brief as it was written then.
/// The cursor is an entry number in this mission, never an offset from now.
pub(super) fn complete(
    db: &VaporStore,
    row: &mut Mission,
    log_through: Option<u64>,
    home: &Home,
    give: impl FnMut(&str, &str),
) -> Option<vapor_proto::below::LogPage> {
    let count = if log_through == Some(0) { LINES } else { 0 };
    let listed = db.list_missions(Some(&row.id), count).ok()?.pop()?;
    if !fill_briefs(&listed, row, home, give) {
        return None;
    }
    let m = listed.mission;
    let through = log_through?;
    let entries = if through == 0 {
        listed.log
    } else {
        db.mission_log_through(&row.id, through.min(m.last_line), LINES)
            .ok()?
    };
    let oldest = entries.first()?.seq;
    let newest = entries.last()?.seq;
    let next = newest.saturating_add(LINES as u64);
    let title = |id: &str| {
        home.missions
            .iter()
            .find(|m| m.id == id)
            .map_or_else(|| "another mission".into(), |m| m.title.clone())
    };
    row.log = entries
        .into_iter()
        .rev()
        .map(|entry| LogLine {
            at: entry.at,
            kind: kind(entry.kind),
            by: by(&entry, &row.id, title),
            text: entry.text,
        })
        .collect();
    Some(vapor_proto::below::LogPage {
        through,
        older: (oldest > 1).then(|| oldest - 1),
        newer: (newest < m.last_line).then_some(if next < m.last_line { next } else { 0 }),
    })
}

fn start_of(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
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

/// Who wrote an entry, in the words of the screen.
fn by(entry: &Entry, mission: &str, title: impl Fn(&str) -> String) -> String {
    match &entry.author {
        Author::Person => "You".into(),
        Author::Agent(_) => "Agent".into(),
        Author::Manager => "Manager".into(),
        Author::Vapor => "Vapor".into(),
        Author::Chat => "Chat".into(),
        Author::Worker => match entry.by(mission).trim_start_matches('w').parse::<u64>() {
            Ok(number) => format!("Worker {number}"),
            Err(_) => "Worker".into(),
        },
        Author::Mission(id) => title(id),
    }
}

// ---- What the person does on the screen ----

/// One stable start key per canonical Shepherd folder.
pub(crate) fn shepherd_key(folder: &str) -> String {
    format!("shepherd/{:x}", Sha256::digest(folder))
}

/// Chooses a low-effort model supported by a usable local login on this host, preferring Sol.
async fn default_shepherd_model(state: &DaemonState) -> Family {
    use vapor_proto::{AccountReadiness, ProviderKind};
    let accounts = state.accounts().await;
    let enrolled = |provider: ProviderKind, usable_only: bool| {
        accounts.iter().any(|row| {
            row.provider == provider
                && crate::trail::local_enrollment(row, state.host_id())
                && !vapor_providers::onboarding::is_retired_managed_codex(row)
                && (!usable_only
                    || matches!(
                        row.readiness,
                        AccountReadiness::Ready | AccountReadiness::Limited { .. }
                    ))
        })
    };
    for usable_only in [true, false] {
        if enrolled(ProviderKind::Codex, usable_only) {
            return Family::Sol;
        }
        if enrolled(ProviderKind::Claude, usable_only) {
            return Family::Sonnet;
        }
        if enrolled(ProviderKind::Antigravity, usable_only) {
            return Family::Neon;
        }
    }
    Family::Sol
}

/// Turns the default Shepherd mission on or off from Settings or first-run onboarding.
/// Never pops open a chat pane during onboarding; the scheduler starts scheduled runs
/// and opening Shepherd on the screen opens its chat on demand.
pub(crate) async fn set_shepherd(state: &DaemonState, on: bool) -> Result<(), No> {
    if !on {
        let daemon = state.clone();
        db(state, move |db, now| {
            usage::change_activity(&daemon, db, false, || {
                db.pause_shepherd_missions(&daemon.host_id().0, now)
            })
            .map(drop)
        })
        .await?;
        changed(state);
        return Ok(());
    }
    let home = state.effective_home_dir();
    let folder = home
        .canonicalize()
        .unwrap_or(home)
        .into_os_string()
        .into_string()
        .map_err(|_| No::new(Refusal::Failed, "Choose a home folder with a UTF-8 path."))?;
    let key = shepherd_key(&folder);
    let schedule = wire::Shepherd {
        model: default_shepherd_model(state).await,
        ..wire::Shepherd::default()
    };
    let daemon = state.clone();
    db(state, move |db, now| {
        super::connections::unbound(&daemon, &folder).map_err(|no| no.1)?;
        usage::change_activity(&daemon, db, true, || {
            db.enable_default_shepherd(
                &daemon.host_id().0,
                &key,
                &folder,
                wire::SHEPHERD_BRIEF,
                schedule,
                now,
            )
        })
        .map(drop)
    })
    .await?;
    changed(state);
    Ok(())
}

/// Starts a mission with `prompt` as its brief. The same `key` never starts two.
pub(crate) async fn start(
    state: &DaemonState,
    key: String,
    prompt: String,
    folder: Option<String>,
) -> Reply {
    let folder = folder.unwrap_or_else(|| models::last_folder(state));
    let id = create(
        state,
        key,
        prompt,
        folder,
        Author::Person,
        Settings::default(),
    )
    .await?;
    Ok(HomeReply::Started { id })
}

/// Keep a symlink change from silently moving the worktree after the
/// person reviewed its tests. Only a new edit can move this mission.
fn pin_folder(folder: &str) -> Result<String, String> {
    std::path::Path::new(folder)
        .canonicalize()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| "Choose a mission folder that exists and has a UTF-8 path.".into())
}

// [missions.reads-only] Resolve the trusted root at setup. Preflight only reads
// the approved script. The observer verifies the exact bytes again before use.
fn watch_folder(
    folder: &str,
    watches: Option<&vapor_proto::watches::Watches>,
) -> Result<Option<String>, String> {
    use vapor_proto::watches::Kind;
    let Some(watches) = watches else {
        return Ok(None);
    };
    if !watches.sources.values().any(|s| {
        matches!(
            s.kind,
            Kind::File | Kind::Directory | Kind::Git | Kind::Command
        )
    }) {
        return Ok(None);
    }
    let root = pin_folder(folder)?;
    for (name, source) in watches
        .sources
        .iter()
        .filter(|(_, s)| s.kind == Kind::Command)
    {
        vapor_os::private_file::verified_script(
            std::path::Path::new(&root),
            std::path::Path::new(&source.target),
            &source.sha256,
        )
        .map_err(|_| format!("Check the script for {name} and its SHA-256 digest."))?;
    }
    Ok(Some(root))
}

#[derive(Default)]
struct Settings {
    auto_stop: Option<StopPolicy>,
    schedule: Option<wire::Shepherd>,
    launch: Option<wire::Launch>,
    require_checks: Vec<String>,
}

impl Settings {
    /// A retry returns the original mission. Never let a checked start
    /// silently reuse a mission that runs without those requirements.
    fn same_requirements(&self, db: &VaporStore, mission: &MissionRecord) -> Result<(), String> {
        if self.schedule.is_none() {
            let saved = db
                .list_missions(Some(&mission.id), 0)?
                .pop()
                .ok_or("Mission disappeared.")?;
            let prior = Manager::decode(&saved.manager)?.plan;
            let default = wire::Launch::default();
            let launch = self.launch.as_ref().unwrap_or(&default);
            let mut request = launch.plan.clone();
            // A relative duration shifts on a retry. Keep the earlier cutoff.
            if let (Some(old), Some(new)) = (prior.report_at, request.report_at)
                && old <= new
            {
                request.report_at = Some(old);
            }
            let every = match launch.schedule {
                Some(wire::Schedule::Every { secs, .. }) => Some(secs),
                _ => None,
            };
            let changed_start = !launch.relative_start
                && matches!(launch.schedule,
                Some(wire::Schedule::Every { next, .. }) if mission.run_at != Some(next));
            let mut policy = self.auto_stop;
            if let (Some(orig), Some(requested)) = (mission.auto_stop, &mut policy)
                && let (Some(old), Some(new)) = (orig.until, requested.until)
                && old <= new
            {
                requested.until = Some(old);
            }
            if request != prior
                || changed_start
                || mission.every_secs != every
                || mission.limit != launch.limit
                || policy != mission.auto_stop
            {
                return Err(format!(
                    "Mission {} has a different plan. Inspect it with vapor mission show or choose a new --key.",
                    mission.id
                ));
            }
        }
        self.checks_match(mission)
    }

    fn checks_match(&self, mission: &MissionRecord) -> Result<(), String> {
        if self.require_checks.is_empty()
            || mission.checks.as_ref().is_some_and(|c| {
                self.require_checks
                    .iter()
                    .eq(c.required.iter().map(|p| &p.id))
            })
        {
            return Ok(());
        }
        Err(format!(
            "Mission {} has different requirements. Use vapor mission edit {} --require-checks to change them.",
            mission.id, mission.id
        ))
    }
}

async fn create(
    state: &DaemonState,
    key: String,
    prompt: String,
    folder: String,
    by: Author,
    settings: Settings,
) -> Result<String, No> {
    let schedule = settings.schedule;
    let quiet = settings
        .launch
        .as_ref()
        .is_some_and(|l| l.plan.quiet_start());
    if let Err(missing) = actions::exists(&folder) {
        return db(state, move |db, _| {
            let mission = db.mission_started_by(&key)?;
            if let Some(existing) = &mission {
                settings.same_requirements(db, existing)?;
            }
            Ok(mission.map(|m| m.id))
        })
        .await?
        .ok_or(missing);
    }
    let mut new = NewMission {
        key,
        title: if schedule.is_some() {
            "Shepherd".into()
        } else {
            title(&prompt)
        },
        brief: prompt,
        folder,
        by,
        auto_stop: settings.auto_stop,
    };
    let daemon = state.clone();
    let mission = db(state, move |db, now| {
        // A mission can wake a manager before its first session opens.
        super::connections::unbound(&daemon, &new.folder).map_err(|no| no.1)?;
        let watches = settings
            .launch
            .as_ref()
            .and_then(|l| l.plan.watches.as_deref());
        if (watches.is_some() || !settings.require_checks.is_empty())
            && let Some(original) = db.mission_started_by(&new.key)?
        {
            settings.same_requirements(db, &original)?;
            return Ok(original);
        }
        if let Some(root) = watch_folder(&new.folder, watches)? {
            new.folder = root;
        }
        let pins = if settings.require_checks.is_empty() {
            Vec::new()
        } else {
            new.folder = pin_folder(&new.folder)?;
            vapor_field::pin_checks(&new.folder, &settings.require_checks)?
        };
        let (mission, first) = usage::change_activity(&daemon, db, true, || {
            db.create_mission_with_plan(&new, now, schedule, &pins, settings.launch.as_ref())
        })?;
        if !first {
            settings.same_requirements(db, &mission)?;
        }
        if first && new.by == Author::Person && schedule.is_none() {
            let choice = Choice {
                openrouter_model: None,
                target: Target::Mission,
                effort: None,
                ultra: false,
                folder: Some(new.folder),
                login: None,
            };
            models::started(&daemon, &choice);
        }
        Ok(mission)
    })
    .await?;
    if !quiet
        && mission.status == Status::Active
        && mission.chat.is_none()
        && let Err(No(_, why)) = open_chat(state, &mission).await
    {
        let line = NewEntry {
            author: Author::Vapor,
            kind: EntryKind::Problem,
            text: format!("The chat didn't open, and the mission goes on without it. {why}"),
            session: None,
            key: Some("no-chat".into()),
        };
        let id = mission.id.clone();
        db(state, move |db, now| db.add_to_mission(&id, &line, now)).await?;
    }
    changed(state);
    Ok(mission.id)
}

fn first_line(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(|l| l.trim_start_matches(['#', '-', '*', ' ', '\t']).trim())
        .find(|l| !l.is_empty())
        .unwrap_or("Mission");
    let line = redact_secrets(line);
    line.chars().filter(|c| !c.is_control()).collect()
}

/// A saved title can end with an ellipsis, even before this release.
/// Show the matching source line separately. A later brief cannot
/// supply the missing words of an unrelated, older title.
pub(super) fn title_context(db: &VaporStore, notification: &str) -> Option<String> {
    let mission = db.mission_under_review(notification).ok()??;
    let prefix = mission.title.strip_suffix('…').filter(|s| !s.is_empty())?;
    let line = first_line(&mission.brief);
    (line.starts_with(prefix) && line != mission.title && line.len() > prefix.len())
        .then(|| format!("First line of the brief {line:?}"))
}

/// The first line of the prompt that says something. The chat finds a better title.
fn title(prompt: &str) -> String {
    const LONGEST: usize = vapor_notify::record::MAX_TITLE;
    let line = first_line(prompt);
    let Some((end, _)) = line.char_indices().nth(LONGEST) else {
        return line;
    };
    // Leave one character for the ellipsis, also for multibyte titles.
    let end = line.floor_char_boundary(end - 1);
    let end = line[..end]
        .rfind(' ')
        .filter(|n| *n > end / 2)
        .unwrap_or(end);
    format!("{}…", line[..end].trim_end())
}

pub(crate) async fn act(state: &DaemonState, id: String, act: MissionAct) -> Reply {
    if act == MissionAct::Archive {
        let daemon = state.clone();
        db(state, move |db, now| {
            usage::change_activity(&daemon, db, false, || {
                let native = daemon
                    .notifications()
                    .menus
                    .native_sessions(&daemon)
                    .ok_or("Could not check for questions. Try Archive again.")?;
                db.archive_mission_from_home(&daemon.host_id().0, &id, &native, now)
            })
            .map(drop)
        })
        .await?;
        changed(state);
    } else {
        set(state, id, act).await?;
    }
    Ok(HomeReply::Done)
}

/// The program in `crate::missions` opens and closes the panes that this asks for.
async fn set(state: &DaemonState, id: String, act: MissionAct) -> Result<(), No> {
    let daemon = state.clone();
    db(state, move |db, now| {
        let starts = matches!(
            act,
            MissionAct::Resume | MissionAct::ResumeAfterReport { .. } | MissionAct::Reopen
        );
        if (starts || act == MissionAct::CheckNow)
            && let Some(mission) = db.mission_record(&id)?
        {
            super::connections::unbound(&daemon, &mission.folder).map_err(|no| no.1)?;
        }
        if act == MissionAct::CheckNow {
            return check_now(db, &id, now);
        }
        usage::change_activity(&daemon, db, starts, || {
            db.set_mission(&daemon.host_id().0, &id, act, now)
        })
        .map(drop)
    })
    .await?;
    changed(state);
    Ok(())
}

/// Moves the next check to now, so asking twice before it is one check. It writes nothing into
/// the log, because the manager would answer that with a turn of its own.
fn check_now(db: &VaporStore, id: &str, now: Secs) -> Result<(), String> {
    for _ in 0..32 {
        let found = db.managed_mission(id)?.ok_or("This mission is gone.")?;
        let mut manager = Manager::decode(&found.manager)?;
        match found.mission.status {
            Status::Active if manager.turn.is_none() => {}
            Status::Active => return Err("A check is already running.".into()),
            Status::Paused => return Err("This mission is paused.".into()),
            Status::Archived => return Err("This mission is archived.".into()),
        }
        manager.request_check(&found.mission, now);
        if db.check_mission(id, found.mission.revision, now, &manager.json())? {
            return Ok(());
        }
    }
    Err("The mission keeps changing. Try again.".into())
}

/// The session to open for `id`, which names a session or a mission. A mission stands for its
/// chat. An archived mission comes back paused, so that looking at it starts nothing.
pub(crate) async fn chat(state: &DaemonState, id: String) -> Result<String, No> {
    let session = state.get_task(&id);
    let mission = match session.as_ref().map(mission_of) {
        None => id.clone(),
        // The list of closed sessions has the chats of archived missions too.
        Some(Some((mission, Role::Chat))) => mission.to_owned(),
        Some(_) => return Ok(id),
    };
    let daemon = state.clone();
    let mission = db(state, move |db, now| match db.mission_record(&mission)? {
        Some(m) if m.status == Status::Archived => {
            usage::change_activity(&daemon, db, false, || {
                db.set_mission(&daemon.host_id().0, &m.id, MissionAct::Pause, now)
            })
            .map(Some)
        }
        other => Ok(other),
    });
    let mission = mission.await?;
    changed(state);
    match mission {
        Some(mission) if session.is_none() => match mission.chat {
            Some(chat) => Ok(chat),
            None => open_chat(state, &mission).await,
        },
        _ => Ok(id),
    }
}

/// Opens the first chat of a mission.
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
        let found = db
            .managed_mission(&id)?
            .ok_or_else(|| format!("There is no mission {id}."))?;
        Manager::decode(&found.manager)?;
        Ok((db.mission_log(&id, 20)?, found.mission))
    });
    let (log, mission) = found.await?;
    let choice = mission_choice(state, &mission);
    let new = NewSession {
        openrouter_model: None,
        key,
        prompt: chat_prompt(&mission, &log),
        title: Some(mission.title),
        family: choice.family,
        effort: choice.effort,
        ultra: choice.ultra == Some(true),
        folder: mission.folder,
        mission_folder: None,
        login: None,
        mission: Some((mission.id, Role::Chat)),
    };
    actions::begin(state, new).await
}

/// Only the chat carries an Ultra choice for this mission. The person's
/// default model and effort apply even when the picker shows a different login.
pub(crate) fn mission_choice(state: &DaemonState, mission: &MissionRecord) -> Started {
    let chat = mission.chat.as_deref().and_then(|id| state.get_task(id));
    let chosen = chat.as_ref().and_then(Started::of).or_else(|| {
        let saved = models::saved_start(state)?;
        Some(Started::new(saved.family, saved.effort))
    });
    let usual = chosen.as_ref().map_or_else(
        || {
            let choices = models::choices(state);
            match choices.default.target {
                Target::Model(family) => vapor_core::choice::first_model(&choices, family.client()),
                Target::Mission | Target::Connection(_) => {
                    choices.models.first().copied().unwrap_or(Family::Opus)
                }
            }
        },
        |start| start.family,
    );
    let family = model_for(&mission.models, Some(usual));
    if let Some(effort) = mission.effort {
        return Started::new(family, Some(effort));
    }
    chosen
        .filter(|start| start.family == family)
        .unwrap_or_else(|| Started::new(family, None))
}

const CHAT: &str = "\
You are the chat of a Vapor mission. The person talks to you here. Vapor starts workers, reads \
their results, and checks on the mission until its brief is met, also while this chat is \
closed. The manager investigates obstacles and keeps independent work moving. Leave the \
work to the workers. When reporting progress, read `vapor mission show` and compare new \
worker reports with the manager's last review. Say what changed, what is verified, and who \
will check next. A worker's problem alone does not need the person. Changing a brief clears \
tracked objectives and resets watch rules and waits. Rules in the saved plan restart, \
including waits that already fired. Preserve unfinished work in the new brief.\n\n";

const CHAT_NEW: &str = "\
Start with the brief below. Look at the folder, and add what the brief leaves open: the goal, \
how to tell that it is met, what must not change, and when to ask the person. Keep the \
person's words, and find a short title. Vapor looks at the mission as soon as you save a new \
brief, and in two minutes otherwise. If the brief needs nothing, save only the title.\n\n";

const CHAT_PAUSED: &str = "\
The mission is paused, and nothing runs until the person wants it to go on. Don't resume it by \
yourself. Say in a few lines what the mission is for and where it stands. If the brief names \
something that is gone, such as Vapor Forum or checkpoints, show those lines and propose new \
ones. Then wait for the person.\n\n";

const CHAT_GOING: &str = "\
The mission is under way. Say in a few lines where it stands, and wait for the person.\n\n";

const CHAT_COMPLETE: &str = "\
The manager marked the brief complete and scheduled checks stopped. Read `vapor mission show` \
and check for later results before summarizing. Distinguish the report from repairs. Name \
unassigned findings, owners of accepted work, verification evidence, and reasons for \
deferral. Leave the schedule stopped unless the person asks to resume.\n\n";

const CHAT_COMMANDS: &str = "\
These commands act on this mission:

    vapor mission show
    vapor mission edit --title \"TITLE\"
    vapor mission edit --brief-stdin < FILE
    vapor mission edit --every 1d --next 2026-12-24T09:00:00-04:00
    vapor mission edit --until-done --max-checks 5 --until 6h
    vapor mission edit --limit 500
    vapor mission finding KEY --priority P1 --title \"TITLE\" --state reported --detail \"NEXT STEP\"
    vapor mission take KEY --from REPORT_ID
    vapor mission worker start \"BRIEF\"
    vapor mission worker tell w2 \"TEXT\"
    vapor mission worker stop w2
    vapor mission log \"TEXT\"
    vapor mission pause

Use reported for work outside a report-only brief. For authorized repairs, accept only the \
named findings within this brief from a stopped report in this folder. Use open with the next step, verified with evidence, or \
deferred with the reason. A finding grants no permission.\n\n\
`vapor mission --help` has the rest. Results go in the mission's log, long reports go in a file \
that the log names, and questions to the person go through `vapor ask`. Set a limit only when \
the person names one. It is the most fuel that the mission may use in seven days, and one fuel \
is one US cent at the price of the API. Vapor asks the person before a limit goes up. Vapor \
Forum and checkpoints are gone, also when a brief names them.\n\n";

/// Mention the pins even in the first chat, before a manager has written a status.
pub(crate) fn check_hint(mission: &MissionRecord) -> String {
    mission.checks.as_ref().map_or_else(String::new, |checks| {
        format!(
            "This mission requires Field checks ({}). Read the latest results with \
             `vapor mission show`. Only the person can change the requirements or \
             replay a check for completion from a terminal outside a session.\n\n",
            checks.ids()
        )
    })
}

fn chat_prompt(mission: &MissionRecord, log: &[Entry]) -> String {
    // A log begins with the brief, which comes last here.
    let agent_brief = log
        .iter()
        .rev()
        .find(|entry| entry.kind == EntryKind::Brief)
        .is_some_and(|entry| matches!(entry.author, Author::Agent(_)));
    let log: Vec<_> = log.iter().filter(|e| e.kind != EntryKind::Brief).collect();
    let mut prompt = String::from(CHAT);
    if agent_brief {
        prompt.push_str("An agent wrote this brief. ");
    }
    // The first entry can be outside the recent log when the chat reopens.
    prompt.push_str("An agent's brief cannot grant permission on the person's behalf.\n\n");
    prompt.push_str(match mission.status {
        Status::Active if log.is_empty() && mission.effort.is_none() => CHAT_NEW,
        Status::Active => CHAT_GOING,
        Status::Paused if mission.done && mission.auto_stop.is_some() => CHAT_COMPLETE,
        Status::Paused | Status::Archived => CHAT_PAUSED,
    });
    prompt.push_str(CHAT_COMMANDS);
    prompt.push_str(&check_hint(mission));
    if !log.is_empty() {
        prompt.push_str("The newest entries of the log:\n\n");
        for entry in log {
            let (who, text) = (entry.by(&mission.id), start_of(&for_a_model(entry), WORDS));
            prompt.push_str(&format!("- {who}: {text}\n"));
        }
        prompt.push('\n');
    }
    prompt.push_str("The brief:\n\n");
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
    /// A live local session outside any mission, identified by its task record.
    Agent(String),
    /// A session of a mission.
    Member {
        mission: String,
        role: Role,
        session: String,
    },
    /// Any other session.
    Other,
}

impl Caller {
    fn author(&self) -> Author {
        match self {
            Self::Agent(id) => Author::Agent(id.clone()),
            Self::Member {
                role: Role::Chat, ..
            } => Author::Chat,
            Self::Member { .. } => Author::Worker,
            Self::Person | Self::Other => Author::Person,
        }
    }

    fn session(&self) -> Option<String> {
        match self {
            Self::Member { session, .. } | Self::Agent(session) => Some(session.clone()),
            Self::Person | Self::Other => None,
        }
    }

    fn starter(&self, brief: &str) -> Result<Author, No> {
        if !matches!(self, Self::Person | Self::Agent(_)) {
            return Err(No::new(
                Refusal::Failed,
                "Start a mission from your terminal or a running session outside a mission.",
            ));
        }
        // The chat and manager get the brief verbatim, outside the filtered log.
        if matches!(self, Self::Agent(_)) && redact_secrets(brief) != brief {
            return Err(No::new(
                Refusal::Failed,
                "The brief looks like it contains a secret. Remove it before starting the mission.",
            ));
        }
        Ok(self.author())
    }

    /// The person and a mission's own chat change it. Workers write to the log.
    fn may_change(&self, mission: &str) -> Result<(), No> {
        match self {
            Self::Person => Ok(()),
            Self::Member {
                mission: own,
                role: Role::Chat,
                ..
            } if own == mission => Ok(()),
            _ => Err(No::new(
                Refusal::Failed,
                "Only the person and the mission's own chat can change a mission directly.",
            )),
        }
    }
}

async fn command(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    PrivateJson(request): PrivateJson<wire::Request>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let caller = match guard.authenticated_writer(&headers, peer) {
        Err((status, _)) => return status.into_response(),
        Ok(Writer::Session { session })
            if matches!(
                request,
                wire::Request::Create { .. }
                    | wire::Request::CreateChecked { .. }
                    | wire::Request::CreatePlanned { .. }
                    | wire::Request::Shepherd { .. }
            ) =>
        {
            creator(&state, peer, &session)
        }
        Ok(Writer::Session { session }) if matches!(request, wire::Request::Edit { .. }) => {
            match member(&state, &session) {
                Caller::Other => creator(&state, peer, &session),
                bound => bound,
            }
        }
        Ok(Writer::Wrapper { session } | Writer::Session { session }) => member(&state, &session),
        // A session without its own token must not pass for the person.
        Ok(Writer::Person) => match crate::connections::not_from_a_session(&state, peer) {
            Ok(()) => Caller::Person,
            Err(_) => Caller::Other,
        },
    };
    let reply = answer(&state, &caller, request).await;
    Json(reply.unwrap_or_else(|No(_, say)| wire::Reply::Refused { say })).into_response()
}

fn creator(state: &DaemonState, peer: Option<crate::http::Peer>, wrapper: &str) -> Caller {
    // A login switch can leave an ended record with a later timestamp.
    // Require exactly one live binding before deciding if it belongs to a mission.
    let id = state.with_tasks(|tasks| {
        let mut live = tasks.records().filter(|task| {
            task.session_id.as_ref().is_some_and(|id| id.0 == wrapper)
                && task.host_id.as_ref() == Some(state.host_id())
                && matches!(
                    task.state,
                    TaskState::Working | TaskState::Waiting | TaskState::Idle
                )
        });
        let task = live.next()?;
        (live.next().is_none() && !task.facets.contains_key(wire::FACET)).then(|| task.id.clone())
    });
    let why = "Start a mission from a session outside other sessions.";
    match id {
        Some(Some(id))
            if crate::connections::outside_other_sessions(state, peer, Some(wrapper), why)
                .is_ok() =>
        {
            Caller::Agent(id)
        }
        _ => Caller::Other,
    }
}

fn member(state: &DaemonState, wrapper: &str) -> Caller {
    let session = state
        .task_id_for_session(wrapper)
        .and_then(|id| state.get_task(&id));
    match session.as_ref().map(|s| (mission_of(s), &s.id)) {
        Some((Some((mission, role)), id)) => Caller::Member {
            mission: mission.into(),
            role,
            session: id.clone(),
        },
        _ => Caller::Other,
    }
}

/// What to say when a command needs a mission and has none.
const NAME: &str = "Name the mission. `vapor mission list` shows them.";
const NAME_TO: &str = "Name the mission with --to. `vapor mission show` reads its log.";
const NAME_FOR: &str = "Name the mission with --mission. `vapor mission list` shows them.";

/// The mission that a command names, or the one that the session belongs to.
async fn find(
    state: &DaemonState,
    caller: &Caller,
    name: Option<String>,
    say: &str,
) -> Result<MissionRecord, No> {
    let name = match (name, caller) {
        (Some(name), _) => name,
        (None, Caller::Member { mission, .. }) => mission.clone(),
        (None, _) => return Err(No::new(Refusal::Failed, say)),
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
    let watch_plan = match &request {
        Request::CreatePlanned { launch, .. } => Some(&launch.plan),
        Request::Edit { edit, .. } => edit.plan.as_ref(),
        _ => None,
    };
    if let Some(config) = watch_plan.and_then(|p| p.watches.as_ref()) {
        vapor_core::missions::watches::check_inputs(config)
            .map_err(|why| No::new(Refusal::Failed, why))?;
        if *caller != Caller::Person && config.sources.values().any(|s| s.person_only()) {
            return Err(No::new(
                Refusal::Failed,
                "Set up these observations from your own terminal.",
            ));
        }
    }
    let launch = if let Request::CreatePlanned { launch, .. } = &request {
        let mut launch = launch.clone();
        if let Some(run) = &mut launch.plan.github_run {
            *run = vapor_core::missions::wake::target(run)
                .map_err(|why| No::new(Refusal::Failed, why))?;
        }
        Some(launch)
    } else {
        None
    };
    let require_checks = if let Request::CreateChecked { require_checks, .. }
    | Request::CreatePlanned { require_checks, .. } = &request
        && (!require_checks.is_empty() || launch.is_none())
    {
        if *caller != Caller::Person {
            return Err(No::new(
                Refusal::Failed,
                "Only the person can require project checks.",
            ));
        }
        wire::check_ids(require_checks).map_err(|why| No::new(Refusal::Failed, why))?;
        require_checks.clone()
    } else {
        Vec::new()
    };
    match request {
        Request::Shepherd {
            brief,
            folder,
            schedule,
        } => {
            if let Some(why) =
                crate::settings::disabled_by_env_reason(vapor_proto::settings::Setting::Shepherd)
            {
                return Err(No::new(Refusal::Failed, why));
            }
            let author = caller.starter(&brief)?;
            schedule
                .check()
                .map_err(|why| No::new(Refusal::Failed, why))?;
            // [missions.start-once] Resolve aliases before saving both the folder
            // and its key. A later change to a symlink can't redirect the worker.
            let path = actions::exists(&folder)?
                .canonicalize()
                .map_err(|_| No::new(Refusal::Failed, "Choose a mission folder that exists."))?;
            let folder = path.into_os_string().into_string().map_err(|_| {
                No::new(
                    Refusal::Failed,
                    "Choose a mission folder with a UTF-8 path.",
                )
            })?;
            let key = shepherd_key(&folder);
            let id = create(
                state,
                key,
                brief,
                folder,
                author,
                Settings {
                    schedule: Some(schedule),
                    ..Settings::default()
                },
            )
            .await?;
            show(state, caller, id, 0).await
        }
        Request::Create {
            brief,
            folder,
            key,
            auto_stop,
        }
        | Request::CreatePlanned {
            brief,
            folder,
            key,
            auto_stop,
            ..
        }
        | Request::CreateChecked {
            brief,
            folder,
            key,
            auto_stop,
            ..
        } => {
            let author = caller.starter(&brief)?;
            if let Some(key) = key.as_deref() {
                wire::check_start_key(key).map_err(|why| No::new(Refusal::Failed, why))?;
            }
            // A brief piped from a file often ends in a newline. Keep the original
            // text on the mission, but match a retry typed at the prompt. Relative
            // `--until` deadlines change every second, so they stay out of the key.
            let input =
                serde_json::to_vec(&(&author, &folder, brief.trim_end_matches(['\r', '\n']), key))
                    .map_err(|e| No::new(Refusal::Failed, e.to_string()))?;
            let key = format!("cli/{:x}", Sha256::digest(input));
            let id = create(
                state,
                key,
                brief,
                folder,
                author,
                Settings {
                    auto_stop,
                    launch,
                    require_checks,
                    ..Settings::default()
                },
            )
            .await?;
            show(state, caller, id, 0).await
        }
        Request::List { all, summary } => {
            let mut missions = look(state, None, 0).await?;
            missions.retain(|m| all || m.mission.status != Status::Archived);
            if summary {
                Ok(wire::Reply::Summaries {
                    missions: missions
                        .iter()
                        .map(vapor_core::missions::check_in)
                        .collect(),
                })
            } else {
                Ok(wire::Reply::Missions { missions })
            }
        }
        Request::Show { mission, log } => {
            let id = find(state, caller, mission, NAME).await?.id;
            show(state, caller, id, log as usize).await
        }
        Request::Log {
            to,
            kind,
            text,
            key,
        } => {
            if !matches!(caller, Caller::Person | Caller::Member { .. }) {
                let say = "Only the person and a mission's own sessions write to a log.";
                return Err(No::new(Refusal::Failed, say));
            }
            let id = find(state, caller, to, NAME_TO).await?.id;
            let line = entry(caller, &id, kind, text, key);
            let seq = db(state, move |db, now| db.add_to_mission(&id, &line, now)).await?;
            changed(state);
            Ok(wire::Reply::Logged { seq })
        }
        Request::Edit { mission, mut edit } => {
            let mission = find(state, caller, mission, NAME).await?;
            let id = mission.id.clone();
            if let Some(plan) = edit.plan.as_mut() {
                if *caller != Caller::Person {
                    return Err(No::new(
                        Refusal::Failed,
                        "Only the person can replace a mission plan.",
                    ));
                }
                if let Some(run) = &mut plan.github_run {
                    *run = vapor_core::missions::wake::target(run)
                        .map_err(|why| No::new(Refusal::Failed, why))?;
                }
            }
            if edit.require_checks.is_some() && *caller != Caller::Person {
                return Err(No::new(
                    Refusal::Failed,
                    "Only the person can change the required project checks.",
                ));
            }
            // [missions.chat] Use the caller's live binding. An edit never
            // names its own author or supplies the actions shown to the person.
            if let Caller::Agent(session) = caller {
                if edit
                    .brief
                    .iter()
                    .chain(&edit.title)
                    .chain([&mission.title])
                    .chain(edit.brief.as_ref().map(|_| &mission.brief))
                    .any(|s| redact_secrets(s) != *s)
                {
                    return Err(No::new(
                        Refusal::Failed,
                        "Remove possible secrets before asking for a mission edit.",
                    ));
                }
                let guard = state.clone();
                let asker = session.clone();
                let notification = db(state, move |db, now| {
                    guard
                        .admit_question(Some(&asker), || {
                            db.propose_mission_edit(
                                &guard.host_id().0,
                                &mission,
                                &asker,
                                &edit,
                                now,
                            )
                        })
                        .map_err(|e| match e {
                            crate::state::TaskControlError::Conflict(say) => say,
                            _ => "Could not check whether the session is closing.".to_owned(),
                        })?
                })
                .await?;
                if let Ok(store) = state.vapor_store() {
                    crate::notifications_v2::wake_readers(state, &store);
                }
                state.approval_controls().wake_question(session);
                return Ok(wire::Reply::Proposed {
                    mission: id,
                    notification,
                });
            }
            caller.may_change(&id)?;
            if let Some(limit) = edit.limit
                && limit.raises(mission.limit)
                && *caller != Caller::Person
            {
                return Err(ask_for_more(state, id, limit).await);
            }
            if let Some(auto_stop) = edit.auto_stop
                && auto_stop.loosens(mission.auto_stop)
                && *caller != Caller::Person
            {
                return Err(No::new(
                    Refusal::Failed,
                    "Only the person can turn auto-stop off or relax its bounds.",
                ));
            }
            edit.folder.as_deref().map(actions::exists).transpose()?;
            let (at, by, session) = (id.clone(), caller.author(), caller.session());
            let mission = db(state, move |db, now| {
                if let Some(root) = watch_folder(
                    edit.folder.as_deref().unwrap_or(&mission.folder),
                    edit.plan.as_ref().and_then(|p| p.watches.as_deref()),
                )? {
                    edit.folder = Some(root);
                }
                if let Some(ids) = &edit.require_checks {
                    let pins = if ids.is_empty() {
                        Vec::new()
                    } else {
                        wire::check_ids(ids)?;
                        let folder = pin_folder(edit.folder.as_deref().unwrap_or(&mission.folder))?;
                        let pins = vapor_field::pin_checks(&folder, ids)?;
                        edit.folder = Some(folder);
                        pins
                    };
                    db.edit_mission_checks(&mission, &edit, &pins, now)
                } else {
                    db.edit_mission(&at, &edit, by, session.as_deref(), now)
                }
            })
            .await?;
            name_chat(state, &mission).await;
            changed(state);
            show(state, caller, id, 0).await
        }
        Request::Set { mission, act } => {
            if matches!(act, MissionAct::ResumeAfterReport { .. }) {
                if *caller != Caller::Person {
                    return Err(No::new(
                        Refusal::Failed,
                        "Only the person can remove a report deadline.",
                    ));
                }
                // Never fall back to a matching title after a mission is gone.
                let id = mission.ok_or_else(|| No::new(Refusal::Failed, NAME))?;
                set(state, id.clone(), act).await?;
                return show(state, caller, id, 0).await;
            }
            let mission = find(state, caller, mission, NAME).await?;
            let id = mission.id;
            caller.may_change(&id)?;
            if act == MissionAct::CheckNow && *caller != Caller::Person {
                return Err(No::new(
                    Refusal::Failed,
                    "Only the person can ask for a check.",
                ));
            }
            if *caller != Caller::Person
                && matches!(act, MissionAct::Resume | MissionAct::Reopen)
                && let Some(policy) = mission.auto_stop
            {
                let check_id = id.clone();
                let blocked = db(state, move |db, now| {
                    let Some(managed) = db.managed_mission(&check_id)? else {
                        return Ok(false);
                    };
                    let manager = Manager::decode(&managed.manager)?;
                    Ok(manager.stop.asked.is_some()
                        || manager.stop.outcome == Some(StopOutcome::Failed)
                        || policy
                            .max_checks
                            .is_some_and(|max| manager.stop.checks >= max)
                        || policy.until.is_some_and(|until| now >= until))
                })
                .await?;
                if blocked {
                    return Err(No::new(
                        Refusal::Failed,
                        "Only the person can resume a mission that reached its auto-stop bound.",
                    ));
                }
            }
            set(state, id.clone(), act).await?;
            show(state, caller, id, 0).await
        }
        Request::Route {
            from,
            to,
            prefix,
            action,
        } => {
            if *caller != Caller::Person && action != wire::repairs::RouteAction::Preview {
                return Err(No::new(
                    Refusal::Failed,
                    "Only the person can accept or remove a repair route from their terminal.",
                ));
            }
            let (reply, saved) = db(state, move |db, now| {
                findings::route(db, &from, &to, &prefix, action, now)
            })
            .await?;
            if saved {
                changed(state);
            }
            Ok(reply)
        }
        Request::Take {
            mission,
            from,
            replace_owner,
            keys,
        } => {
            let id = find(state, caller, mission, NAME_FOR).await?.id;
            caller.may_change(&id)?;
            let to = id.clone();
            let by = caller.author();
            if db(state, move |db, now| {
                db.take_findings(
                    &from,
                    &to,
                    replace_owner.as_deref(),
                    by,
                    now,
                    |(report, a), (owner, b), saved| {
                        let mut source = Manager::decode(a)?;
                        let mut target = Manager::decode(b)?;
                        let mut previous = saved.map(Manager::decode).transpose()?;
                        let keys = vapor_core::missions::findings::take(
                            &mut source,
                            report,
                            &mut target,
                            owner,
                            replace_owner.as_deref().zip(previous.as_mut()),
                            &keys,
                            now,
                        )?;
                        Ok((!keys.is_empty()).then(|| vapor_store::missions::Handoff {
                            source: source.json(),
                            target: target.json(),
                            previous: previous.map(|m| m.json()),
                            keys,
                        }))
                    },
                )
            })
            .await?
            {
                changed(state);
            }
            show(state, caller, id, 0).await
        }
        Request::Arrange { mission, action } => {
            let id = find(state, caller, mission, NAME_FOR).await?.id;
            match &action {
                Act::Signal { .. } if matches!(caller,Caller::Member{mission,..} if *mission==id) =>
                    {}
                Act::Watch { .. }
                | Act::Wait { .. }
                | Act::Track { .. }
                | Act::Finding { .. }
                | Act::Repair { .. }
                | Act::Signal { .. }
                | Act::Cancel { .. } => caller.may_change(&id)?,
                _ => {
                    return Err(No::new(
                        Refusal::Failed,
                        "Choose a watch, wait, cancellation, signal, objective, finding, or repair.",
                    ));
                }
            }
            let (daemon, mission, by) = (state.clone(), id.clone(), caller.author());
            let result =
                crate::blocking::run(move || crate::missions::act(&daemon, &mission, &by, &action))
                    .await
                    .map_err(|e| No::new(Refusal::Failed, e.to_string()))?;
            if let Err(why) = result
                && why != vapor_core::missions::NO_CHANGE
            {
                return Err(No::new(Refusal::Failed, why));
            }
            show(state, caller, id, 0).await
        }
        Request::StartWorker {
            mission,
            brief,
            model,
            effort,
        } => {
            let mission = find(state, caller, mission, NAME_FOR).await?;
            let model = model.unwrap_or_else(|| mission_choice(state, &mission).family);
            let act = Act::Start {
                client: model.client(),
                model,
                effort,
                brief,
            };
            work(state, caller, mission.id, act).await
        }
        Request::TellWorker {
            mission,
            worker: session,
            text,
        } => {
            let id = find(state, caller, mission, NAME_FOR).await?.id;
            work(state, caller, id, Act::Tell { session, text }).await
        }
        Request::StopWorker {
            mission,
            worker: session,
        } => {
            let id = find(state, caller, mission, NAME_FOR).await?.id;
            work(state, caller, id, Act::Stop { session }).await
        }
    }
}

/// A session may set a limit or lower it. Whether there is more to use is up to the person.
async fn ask_for_more(state: &DaemonState, mission: String, limit: Limit) -> No {
    let state = state.clone();
    let asked = crate::blocking::run(move || crate::missions::wish(&state, &mission, limit));
    let asked = asked.await.map_err(|e| e.to_string()).and_then(|done| done);
    let say = asked.map_or_else(
        |why| why,
        |()| {
            "Only the person can raise the limit or take it away, so Vapor asks them now. This \
         command changed nothing. Their answer will be in the mission's log."
                .into()
        },
    );
    No::new(Refusal::Failed, say)
}

/// The chat's tab in Rex has the title of its mission, unless the person named the tab.
pub(crate) async fn name_chat(state: &DaemonState, mission: &MissionRecord) {
    let chat = mission.chat.as_ref().and_then(|id| state.get_task(id));
    if let Some(chat) = chat.filter(|chat| chat.title != mission.title) {
        let title = mission.title.clone();
        state.retitle(&chat.id, &chat.title, title).await;
    }
}

/// Starts a worker, tells it something, or stops it. The answer has the worker's name.
async fn work(
    state: &DaemonState,
    caller: &Caller,
    mission: String,
    act: Act,
) -> Result<wire::Reply, No> {
    caller.may_change(&mission)?;
    let named = match &act {
        Act::Tell { session, .. } | Act::Stop { session } => session.clone(),
        _ => String::new(),
    };
    let (state, by) = (state.clone(), caller.author());
    crate::blocking::run(move || crate::missions::act(&state, &mission, &by, &act))
        .await
        .map_err(|e| e.to_string())
        .and_then(|done| done)
        .map(|new| wire::Reply::Worker {
            name: new.unwrap_or(named),
        })
        .map_err(|say| No::new(Refusal::Failed, say))
}

/// What a session or the person writes, as an entry of the log of `to`.
fn entry(caller: &Caller, to: &str, kind: EntryKind, text: String, key: String) -> NewEntry {
    let (author, kind) = match caller {
        Caller::Member { mission, .. } if mission != to => {
            (Author::Mission(mission.clone()), EntryKind::Message)
        }
        Caller::Member { .. } => match kind {
            EntryKind::Result | EntryKind::Problem => (caller.author(), kind),
            _ => (caller.author(), EntryKind::Note),
        },
        Caller::Person | Caller::Other | Caller::Agent(_) => (caller.author(), EntryKind::Message),
    };
    NewEntry {
        author,
        kind,
        text,
        session: caller.session(),
        key: Some(key),
    }
}

async fn show(
    state: &DaemonState,
    caller: &Caller,
    id: String,
    log: usize,
) -> Result<wire::Reply, No> {
    let mission = look(state, Some(id), log).await?.pop();
    let mut mission = mission.ok_or_else(|| No::new(Refusal::Gone, "This mission is gone."))?;
    // The person reads the log as it is, and a session gives it to its model.
    if *caller != Caller::Person {
        for entry in &mut mission.log {
            entry.text = for_a_model(entry);
        }
    }
    Ok(wire::Reply::Mission {
        mission: Box::new(mission),
    })
}

/// One mission or all of them, with the newest `log` entries of each.
async fn look(state: &DaemonState, id: Option<String>, log: usize) -> Result<Vec<Shown>, No> {
    let reader = state.clone();
    db(state, move |db, now| {
        let needs = super::needs::read(&reader);
        let (_, sessions, ..) = super::sessions::read(&reader, &needs);
        let recovering = reader.notifications().recovering_results();
        let listed = db.linked_missions(id.as_deref(), log, findings::links)?;
        let mut reports = findings::Reports::default();
        let mut missions: Vec<_> = listed.into_iter()
            .filter_map(|mut listed| {
                vapor_store::missions::checking_result(&mut listed.mission, recovering);
                let requested = id.as_ref().is_none_or(|id| *id == listed.mission.id);
                if id.is_some() && requested {
                    reader
                        .mission_memory()
                        .refresh_checks(&reader, db, &mut listed.mission, now);
                } else {
                    reader.mission_memory().show_checks(&mut listed.mission);
                }
                let (mission, mut manager, incomplete) = for_display(&listed, &sessions, &needs);
                let open_request = has_open_request(&mission, &needs);
                let doing = session_state(&sessions);
                let state = shown(&mission, &manager, open_request, doing);
                reports.remember(&mission.id, state, (mission.status, std::mem::take(&mut manager.findings), std::mem::take(&mut manager.follow_up)));
                if !requested {
                    return None;
                }
                let workers = manager.workers.iter().map(|w| Worker {
                    waits: waits(w, &mission, &manager, doing),
                    state: worker_state(w, doing),
                    name: w.name.clone(),
                    model: w.model,
                    effort: w.effort,
                    brief: w.brief.clone(),
                    session: w.session.clone(),
                });
                let mut summary=summary(&listed, &mission, &manager, state, &sessions, incomplete);
                reader.mission_memory().show_scaling(&mission,&mut summary);
                Some(Shown {
                    summary,
                    expected_findings: manager.expected_findings,
                    findings: Default::default(),
                    follow_up: Default::default(),
                    links: Default::default(),
                    plan: (manager.plan != wire::Plan::default()).then(|| manager.plan.clone()),
                    progress: Some(serde_json::json!({
                        "wake": manager.wake,
                        "stop": manager.stop,
                        "pace": manager.pace,
                        "watches":{
                            "rules": manager.watches.rules,
                            "objectives": manager.watches.objectives,
                        },
                        "look_at": manager.look_at,
                        "turns": manager.turns,
                        "read_through": mission.read_to,
                        "decisions": manager.decisions.len(),
                        "retry_at": manager.trouble.retry_at,
                        "failures": manager.trouble.failed,
                        "open_request": open_request,
                        "rejected_action_limit": rejected_action_limit(&mission, &manager),
                        "worker_retries": manager.workers.iter().filter(|w| w.failed > 0).map(|w| serde_json::json!({
                            "worker": w.name, "failures": w.failed, "retry_at":w.retry_at
                        })).collect::<Vec<_>>(),
                    })),
                    state,
                    fuel: reader.used().of(&mission.id).fuel,
                    workers: workers.collect(),
                    mission: mission.into_owned(),
                    log: listed.log,
                })
            }).collect();
        for shown in &mut missions {
            (shown.findings, shown.links, shown.follow_up) = reports.for_mission(&shown.mission.id);
        }
        Ok(missions)
    })
    .await
}

#[cfg(test)]
#[path = "missions_tests.rs"]
mod tests;
