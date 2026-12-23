// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a mission's sessions do, as its rules want to know it.

use super::git;
use crate::home::actions::{Ended, ended};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use vapor_core::missions::{Doing, How, SeenSession};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Secs};
use vapor_proto::{
    AccountRecord, AttentionKind, LandingPhase, NATIVE_SESSION_FACET, TaskRecord, TaskState,
};
use vapor_providers::completed_turn::read_completed_turn;
use vapor_providers::manager_turn::transcript;

/// How long to wait before looking again for a conversation that wasn't there.
const MISSING: Duration = Duration::from_secs(60);
/// After this much silence, a conversation may say that a turn is over and nobody heard it.
const UNHEARD: Duration = Duration::from_secs(120);
/// Agents in the background give a session another turn when they finish. After this much
/// silence it's more likely a server that never ends.
const BACKGROUND: Duration = Duration::from_secs(15 * 60);

/// The time, and a clock that stands still while the computer sleeps.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    pub(super) now: Secs,
    pub(super) awake: Duration,
}

impl Clock {
    pub(super) fn read() -> Self {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        Self {
            now: crate::DaemonState::now_secs(),
            awake: START.get_or_init(Instant::now).elapsed(),
        }
    }
}

/// How a file was when it was read last.
type Stamp = (u64, Option<SystemTime>);

/// What the program remembers of a session between two looks. After a restart it starts over,
/// so a silent session then has 20 minutes more.
struct Noted {
    state: (TaskState, bool),
    since: Secs,
    sign: (Secs, Option<Stamp>),
    alive: Duration,
    /// The conversation when it was read, and whether work in the background still counted.
    read: Option<(Stamp, bool)>,
    turn: Option<(String, String)>,
}

/// Where a conversation is, or when it wasn't found.
type Found = Result<PathBuf, Duration>;

#[derive(Default)]
pub(super) struct Eyes {
    sessions: HashMap<String, Noted>,
    files: HashMap<String, Found>,
    /// Once Git can make a copy, a later failure must never allow a shared start.
    folders: HashMap<PathBuf, (Duration, Option<bool>)>,
}

impl Eyes {
    pub(super) fn session(
        &mut self,
        task: &TaskRecord,
        home: &Path,
        login: impl Fn(&TaskRecord) -> Option<AccountRecord>,
        clock: Clock,
    ) -> SeenSession {
        let opencode = opencode(task);
        let file = if opencode {
            None
        } else {
            self.file(task, home, login, clock)
        };
        let stamp = file.as_ref().and_then(|file| {
            let meta = file.metadata().ok()?;
            Some((meta.len(), meta.modified().ok()))
        });
        let state = (task.state, task.attention.is_some());
        let sign = (task.updated_at_secs, stamp);
        let noted = self.sessions.entry(task.id.clone()).or_insert(Noted {
            state,
            since: task.updated_at_secs.min(clock.now),
            sign,
            alive: clock.awake,
            read: None,
            turn: None,
        });
        if noted.state != state {
            (noted.state, noted.since) = (state, clock.now);
        }
        if noted.sign != sign {
            (noted.sign, noted.alive) = (sign, clock.awake);
        }
        let silent = clock.awake.saturating_sub(noted.alive);
        let mut doing = doing(task, noted.since);
        let ended = matches!(doing, Doing::Closed(_));
        let over = ended || matches!(doing, Doing::Idle { .. });
        let unheard = doing == Doing::Working && silent >= UNHEARD;
        let waits = !ended && silent < BACKGROUND;
        if opencode {
            // An idle client can still fail. Without a transcript, only its own successful
            // exit shows that it finished. A reopened session starts without that result.
            let success =
                task.state == TaskState::Exited && matches!(doing, Doing::Closed(How::Quit));
            noted.turn = success.then(|| (format!("rest/{}", noted.since), String::new()));
        } else if (over || unheard)
            && let (Some(file), Some(stamp)) = (file, stamp)
        {
            if noted.read != Some((stamp, waits)) {
                noted.read = Some((stamp, waits));
                let turn = read_completed_turn(task.provider, &file);
                let turn = turn.filter(|turn| !(waits && turn.has_active_background));
                noted.turn = turn.map(|turn| (turn.id, turn.assistant_response));
            }
            // Its wrapper said so while no daemon ran.
            if unheard && noted.turn.is_some() {
                doing = Doing::Idle { since: noted.since };
            }
        }
        SeenSession {
            doing,
            turn: noted.turn.clone(),
            silent: silent.as_secs(),
            landing: landing(task),
        }
    }

    /// The file with a session's conversation. Finding it can take a look into many folders,
    /// so its place is remembered.
    fn file(
        &mut self,
        task: &TaskRecord,
        home: &Path,
        login: impl Fn(&TaskRecord) -> Option<AccountRecord>,
        clock: Clock,
    ) -> Option<PathBuf> {
        let id = task.facets.get(NATIVE_SESSION_FACET)?["id"].as_str()?;
        match self.files.get(id) {
            Some(Ok(file)) => return Some(file.clone()),
            Some(Err(at)) if clock.awake < *at + MISSING => return None,
            _ => {}
        }
        let login = login(task).filter(|login| login.provider == task.provider);
        let found = login.and_then(|login| transcript(&login, home, &task.cwd, id));
        self.files
            .insert(id.to_owned(), found.clone().ok_or(clock.awake));
        found
    }

    /// Whether git can make worktrees of this folder. Asking git starts a program.
    pub(super) fn has_commit(&mut self, folder: &Path, clock: Clock) -> Option<bool> {
        if let Some(&(at, has)) = self.folders.get(folder)
            && (has == Some(true)
                || at == clock.awake
                || (has.is_none() && clock.awake < at + MISSING))
        {
            return has;
        }
        if git::dot_git(folder).ok()?.is_none() {
            return Some(false);
        }
        let has = git::has_commit(folder);
        self.folders.insert(folder.to_owned(), (clock.awake, has));
        has
    }

    /// Forgets everything but these sessions.
    pub(super) fn keep(&mut self, sessions: &[String]) {
        self.sessions.retain(|id, _| sessions.contains(id));
    }
}

fn opencode(task: &TaskRecord) -> bool {
    Started::of(task).is_some_and(|started| started.family.client() == Client::OpenCode)
}

fn doing(task: &TaskRecord, since: Secs) -> Doing {
    let reason = |fallback: &str| match task.headline.trim().trim_end_matches('.') {
        "" => fallback.to_owned(),
        why => why.to_owned(),
    };
    let how = match (ended(task), task.state) {
        (Some(Ended::Closed), _) => How::Person,
        (Some(Ended::GroupClosed), _) => How::Group,
        // A failed resume keeps the lost marker so the conversation can be reopened.
        (_, TaskState::Failed) if task.session_id.is_none() => {
            How::LaunchFailed(reason("its client didn't start"))
        }
        (Some(Ended::Lost), _) => How::Lost,
        (_, TaskState::Failed) => How::Crashed(reason("its client ended with an error")),
        (Some(Ended::Exited), _) | (None, TaskState::Exited) => How::Quit,
        (None, state) => {
            return match (task.attention.as_ref().map(|a| a.kind), state) {
                (Some(AttentionKind::Limit), _) => Doing::WaitingForUsage,
                // Nobody has to answer an error. It counts as silence, which wakes the manager.
                (Some(AttentionKind::Error), _) => Doing::Idle { since },
                (Some(_), _) | (None, TaskState::Waiting) => Doing::Asking,
                (None, TaskState::Launching) => Doing::Opening,
                (None, TaskState::Idle) => Doing::Idle { since },
                (None, _) => Doing::Working,
            };
        }
    };
    Doing::Closed(how)
}

/// A name for the newest failed check or merge of a session's pull request, and what to say.
fn landing(task: &TaskRecord) -> Option<(String, String)> {
    let landing = task.landing()?;
    let what = match landing.phase {
        LandingPhase::Failed => "a check failed on",
        LandingPhase::Abandoned => "Vapor stopped watching",
        _ if landing.merge_refused => "the merge was refused for",
        _ => return None,
    };
    let (pr, detail) = (&landing.url, landing.detail.trim());
    let phase = landing.phase.as_str();
    let mut text = format!("{what} {pr}");
    if !detail.is_empty() {
        text = format!("{text}: {detail}");
    }
    Some((format!("{pr}/{phase}/{detail}"), text))
}

#[test]
fn a_failed_start_or_resume_is_distinct_from_losing_a_running_session() {
    use vapor_proto::{LOST_FACET, RESUME_FACET, SessionId};

    let mut task = super::bench::task("m-1-w1");
    task.state = TaskState::Failed;
    task.headline = "No client started.".into();
    let failed = Doing::Closed(How::LaunchFailed("No client started".into()));
    assert_eq!(doing(&task, 0), failed);

    task.facets
        .insert(RESUME_FACET.into(), serde_json::json!({"id": "old"}));
    task.facets
        .insert(LOST_FACET.into(), serde_json::json!({"at": 1}));
    assert_eq!(ended(&task), Some(Ended::Lost));
    assert_eq!(doing(&task, 0), failed);

    task.session_id = Some(SessionId("attached".into()));
    assert_eq!(doing(&task, 0), Doing::Closed(How::Lost));
    task.facets.remove(LOST_FACET);
    assert!(matches!(doing(&task, 0), Doing::Closed(How::Crashed(_))));
}
