// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Looks at the missions, stores what `vapor_core::missions` decides, and carries it out.
//!
//! Everything here blocks, and nothing here reads the clock. So a test can run a whole week in
//! a moment. `super::keep` calls it from the daemon.

#![allow(dead_code)] // Nothing starts the loop so far.

use super::git;
use super::hands::Hands;
use super::seen::{Clock, Eyes};
use crate::home::No;
use crate::home::actions::{NewSession, Settled};
use crate::state::DaemonState;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use vapor_core::missions::{
    Do, Folder, Line, Manager, Outcome, Pane, Question, Room, Seen, SeenSession, Step, Turn, View,
    Worker, group,
};
use vapor_core::naming::title_from_intent;
use vapor_proto::TaskRecord;
use vapor_proto::home::{Effort, Refusal, Role, Secs, Session};
use vapor_proto::missions::{Act, MissionRecord, Status};
use vapor_providers::manager_turn::{Call, Facts, Job};
use vapor_providers::model_cache;
use vapor_store::VaporStore;
use vapor_store::missions::{Managed, MissionStep, NewEntry, NewQuestion};

/// How many entries of the log a turn reads at least.
const LOG: usize = 40;
/// A look goes on while something changes. More rounds than this mean a mistake in the rules.
const ROUNDS: usize = 32;

/// Something to do outside the store.
#[derive(Debug, Clone)]
pub(super) enum Task {
    Do {
        mission: String,
        what: Do,
    },
    /// Runs a turn of the manager.
    Think {
        mission: String,
        turn: u64,
        stop: Arc<AtomicBool>,
    },
}

/// What came of a task.
#[derive(Debug)]
pub(super) enum News {
    Pane {
        mission: String,
        key: String,
        pane: Pane,
    },
    Thought {
        mission: String,
        turn: u64,
        /// Absent when the turn was stopped.
        outcome: Option<Outcome>,
    },
    Nothing,
    /// It didn't work now, and has to be tried again after a while.
    Again,
}

impl Task {
    /// Two tasks with the same key never run at the same time.
    pub(super) fn key(&self) -> String {
        match self {
            Self::Think { mission, turn, .. } => format!("{mission}/turn/{turn}"),
            Self::Do { what, .. } => match what {
                Do::Open { key, .. } | Do::OpenChat { key, .. } => key.clone(),
                Do::Settle { key } => format!("settle/{key}"),
                Do::Close { session } => format!("close/{session}"),
                Do::Type { key, .. } => key.clone(),
            },
        }
    }
}

/// A turn that runs.
struct Running {
    turn: u64,
    stop: Arc<AtomicBool>,
    begun: bool,
}

pub(super) struct Desk {
    pub(super) state: DaemonState,
    hands: Arc<dyn Hands>,
    eyes: Mutex<Eyes>,
    /// By mission.
    turns: Mutex<HashMap<String, Running>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A mission as the rules want it.
struct Known {
    managed: Managed,
    manager: Manager,
    /// Vapor couldn't read what it had stored, and says so.
    lost: Option<Line>,
    seen: Seen,
}

impl Known {
    fn view(&self, clock: Clock) -> View<'_> {
        View {
            mission: &self.managed.mission,
            manager: &self.manager,
            unread: &self.managed.unread,
            seen: &self.seen,
            now: clock.now,
        }
    }
}

impl Desk {
    pub(super) fn new(state: DaemonState, hands: Arc<dyn Hands>) -> Self {
        // A daemon that stopped in the middle of a turn left its folder.
        let _ = std::fs::remove_dir_all(folder_of(&state).join("turns"));
        Self {
            state,
            hands,
            eyes: Mutex::default(),
            turns: Mutex::default(),
        }
    }

    fn db(&self) -> Result<VaporStore, String> {
        self.state.vapor_store().map_err(|e| e.to_string())
    }

    /// Looks at every mission until nothing changes, and returns what there is to do.
    pub(super) fn look(&self, clock: Clock) -> Result<Vec<Task>, String> {
        let db = self.db()?;
        let mut all = db.managed_missions()?;
        // Whoever waits longest for usage goes first when some comes back.
        all.sort_by_cached_key(|m| {
            let empty = Manager::read(&m.manager, 0).0.empty;
            empty.map_or(u64::MAX, |empty| empty.since)
        });
        for managed in all {
            let id = &managed.mission.id;
            let mut rounds = 0..ROUNDS;
            let settled = || rounds.any(|_| !self.changes(id, clock, View::look));
            if !std::iter::once_with(settled).all(|settled| settled) {
                eprintln!("vapord: mission {id} doesn't come to rest");
            }
        }
        self.group(&db, clock)?;
        let mut tasks = Vec::new();
        let (mut active, mut sessions) = (false, Vec::new());
        for managed in db.managed_missions()? {
            active |= managed.mission.status == Status::Active;
            let known = self.know(managed, clock);
            sessions.extend(known.seen.sessions.keys().cloned());
            let mission = &known.managed.mission.id;
            tasks.extend(known.view(clock).todo().into_iter().map(|what| Task::Do {
                mission: mission.clone(),
                what,
            }));
        }
        lock(&self.eyes).keep(&sessions);
        for (mission, running) in lock(&self.turns).iter_mut().filter(|(_, r)| !r.begun) {
            running.begun = true;
            tasks.push(Task::Think {
                mission: mission.clone(),
                turn: running.turn,
                stop: running.stop.clone(),
            });
        }
        self.state
            .mission_memory()
            .note(active, lock(&self.turns).len());
        Ok(tasks)
    }

    /// The person closed the whole group in Rex, or answered what follows from that.
    fn group(&self, db: &VaporStore, clock: Clock) -> Result<(), String> {
        for _ in 0..ROUNDS {
            let all = db.managed_missions()?.into_iter();
            let known: Vec<_> = all.map(|managed| self.know(managed, clock)).collect();
            let views: Vec<_> = known.iter().map(|known| known.view(clock)).collect();
            let steps = group(&views);
            if steps.is_empty() {
                return Ok(());
            }
            for (id, step) in steps {
                if let Some(known) = known.iter().find(|k| k.managed.mission.id == id) {
                    self.store(known, step, clock)?;
                }
            }
        }
        Err("The missions don't come to rest.".into())
    }

    /// Changes a mission by a rule. Says whether anything changed.
    fn changes(&self, id: &str, clock: Clock, rule: impl Fn(View<'_>) -> Option<Step>) -> bool {
        // Somebody else may change the mission between the read and the write.
        for _ in 0..ROUNDS {
            let managed = self.db().and_then(|db| db.managed_mission(id));
            let stored = managed.and_then(|managed| {
                let Some(managed) = managed else {
                    return Ok(None);
                };
                let known = self.know(managed, clock);
                let Some(step) = rule(known.view(clock)) else {
                    return Ok(None);
                };
                self.store(&known, step, clock).map(Some)
            });
            match stored {
                Ok(None) => return false,
                Ok(Some(true)) => return true,
                Ok(Some(false)) => {}
                Err(why) => {
                    eprintln!("vapord: mission {id}: {why}");
                    return false;
                }
            }
        }
        false
    }

    fn store(&self, known: &Known, mut step: Step, clock: Clock) -> Result<bool, String> {
        let mission = &known.managed.mission;
        step.lines.splice(0..0, known.lost.clone());
        let turn = step.manager.turn.as_ref().map(|turn| turn.id);
        let host = &self.state.host_id().0;
        let step = stored(mission, step);
        if !self.db()?.step_mission(host, &step, clock.now)? {
            return Ok(false);
        }
        self.follow(&mission.id, turn);
        crate::home::touch(&self.state);
        Ok(true)
    }

    /// Only the turn in the record may run. A new one is known here before the next look, or
    /// that would take it for one that a stopped daemon left.
    fn follow(&self, mission: &str, turn: Option<u64>) {
        let mut turns = lock(&self.turns);
        if turns.get(mission).map(|running| running.turn) == turn {
            return;
        }
        if let Some(old) = turns.remove(mission) {
            old.stop.store(true, Ordering::Relaxed);
        }
        if let Some(turn) = turn {
            let new = Running {
                turn,
                stop: Arc::default(),
                begun: false,
            };
            turns.insert(mission.into(), new);
        }
    }

    /// Reads a mission's manager, and sees what is around it.
    fn know(&self, managed: Managed, clock: Clock) -> Known {
        let mission = &managed.mission;
        let (mut manager, mut lost) = Manager::read(&managed.manager, 0);
        if lost.is_some() {
            let sessions = self.db().and_then(|db| db.mission_sessions(&mission.id));
            let sessions = sessions.map_or(100, |s| u32::try_from(s.len()).unwrap_or(100));
            (manager, lost) = Manager::read(&managed.manager, sessions);
        }
        let active = mission.status == Status::Active;
        let seen = Seen {
            sessions: self.sessions(mission, &manager, clock),
            turn: lock(&self.turns).get(&mission.id).map(|r| r.turn),
            room: if active {
                self.hands.room(&manager, clock.now)
            } else {
                Room::Empty { until: None }
            },
            rex: self.hands.rex(),
            folder: self.folder(mission, clock),
            usual: self.hands.usual(),
        };
        Known {
            managed,
            manager,
            lost,
            seen,
        }
    }

    fn sessions(
        &self,
        mission: &MissionRecord,
        manager: &Manager,
        clock: Clock,
    ) -> BTreeMap<String, SeenSession> {
        let home = self.state.effective_home_dir();
        let login = |task: &TaskRecord| {
            let id = task.conversation_account()?;
            self.hands.logins().into_iter().find(|login| login.id == id)
        };
        let workers = manager.workers.iter().filter_map(|w| w.session.as_ref());
        let mut eyes = lock(&self.eyes);
        workers
            .chain(&mission.chat)
            .filter_map(|id| self.state.get_task(id))
            .map(|task| {
                let seen = eyes.session(&task, &home, login, clock);
                (task.id, seen)
            })
            .collect()
    }

    /// Git gives every worker a folder of its own. Without git, workers take turns, also with
    /// those of other missions in the same folder.
    fn folder(&self, mission: &MissionRecord, clock: Clock) -> Folder {
        let folder = Path::new(&mission.folder);
        if lock(&self.eyes).has_commit(folder, clock) {
            return Folder::Own;
        }
        let all = self.db().and_then(|db| db.managed_missions());
        let same = |m: &Managed| m.mission.id != mission.id && m.mission.folder == mission.folder;
        let works = |m: Managed| {
            let manager = Manager::read(&m.manager, 0).0;
            let sessions = self.sessions(&m.mission, &manager, clock);
            manager.works(&sessions)
        };
        let mut others = all.unwrap_or_default().into_iter().filter(same);
        Folder::Shared {
            taken: others.any(works),
        }
    }

    // ---- Carrying out ----

    pub(super) fn carry_out(&self, task: &Task) -> News {
        match task {
            Task::Do { mission, what } => self.act(mission, what),
            Task::Think {
                mission,
                turn,
                stop,
            } => News::Thought {
                mission: mission.clone(),
                turn: *turn,
                outcome: self.think(mission, *turn, stop),
            },
        }
    }

    fn act(&self, mission: &str, what: &Do) -> News {
        let news = |key: &str, pane| News::Pane {
            mission: mission.into(),
            key: key.into(),
            pane,
        };
        let asked = |key: &str, asked: Result<String, No>| match asked {
            Ok(session) => news(key, Pane::Asked(session)),
            // Nothing is wrong with this pane. Rex went away, and may come back.
            Err(No(Refusal::Rex, _)) if !self.hands.rex() => News::Again,
            Err(No(_, why)) => news(key, Pane::Never(why)),
        };
        match what {
            Do::Open {
                key,
                worker,
                session,
            } => match self.worker(mission, worker) {
                Ok(Some((mission, worker))) if worker.key == *key => {
                    asked(key, self.open(&mission, &worker, session.as_deref()))
                }
                Ok(_) => News::Nothing,
                Err(why) => {
                    eprintln!("vapord: mission {mission}: {why}");
                    News::Again
                }
            },
            Do::OpenChat { key, session } => asked(
                key,
                match session {
                    Some(session) => self.hands.reopen(session, key, None),
                    None => self.hands.begin_chat(mission, key),
                },
            ),
            Do::Settle { key } => news(
                key,
                match self.hands.settle(key) {
                    Settled::Started(session) => Pane::Started(session),
                    Settled::Never => Pane::Never("its pane didn't open in two minutes".into()),
                },
            ),
            Do::Close { session } => match self.hands.close(session) {
                Ok(()) => News::Nothing,
                Err(_) => News::Again,
            },
            Do::Type { session, key, text } => match self.hands.say(session, key, text) {
                Ok(()) => News::Nothing,
                Err(why) => {
                    eprintln!("vapord: mission {mission}: {why}");
                    News::Again
                }
            },
        }
    }

    fn worker(&self, mission: &str, name: &str) -> Result<Option<(MissionRecord, Worker)>, String> {
        let Some(managed) = self.db()?.managed_mission(mission)? else {
            return Ok(None);
        };
        let workers = Manager::read(&managed.manager, 0).0.workers;
        let worker = workers.into_iter().find(|worker| worker.name == name);
        Ok(worker.map(|worker| (managed.mission, worker)))
    }

    fn open(
        &self,
        mission: &MissionRecord,
        worker: &Worker,
        session: Option<&str>,
    ) -> Result<String, No> {
        let failed = |why| No::new(Refusal::Failed, why);
        let folder = Path::new(&mission.folder);
        let copy = if git::repository(folder).is_some() && git::has_commit(folder) {
            let state = folder_of(&self.state);
            Some(git::copy(&state, folder, &mission.id, &worker.name).map_err(failed)?)
        } else {
            None
        };
        let prompt = match (&worker.say, worker.ran) {
            (Some(say), true) => say.clone(),
            _ => super::keep::prompt(mission, worker, copy.as_ref()),
        };
        if let Some(session) = session {
            return self.hands.reopen(session, &worker.key, Some(prompt));
        }
        let title = title_from_intent(&worker.brief).unwrap_or_default();
        self.hands.begin(NewSession {
            key: worker.key.clone(),
            prompt,
            title: Some(format!("{}: {title}", worker.name)),
            family: worker.model,
            effort: worker.effort,
            folder: copy.map_or(mission.folder.clone(), |copy| {
                copy.folder.to_string_lossy().into_owned()
            }),
            mission: Some((mission.id.clone(), Role::Worker)),
        })
    }

    /// Runs one turn of the manager, and returns what came of it.
    fn think(&self, mission: &str, turn: u64, stop: &AtomicBool) -> Option<Outcome> {
        let stopped = || stop.load(Ordering::Relaxed);
        let managed = self.db().and_then(|db| db.managed_mission(mission));
        let managed = match managed {
            Ok(managed) => managed?,
            Err(why) => return Some(Outcome::Failed(why)),
        };
        let known = self.know(managed, Clock::read());
        let turn = known.manager.turn.clone().filter(|t| t.id == turn)?;
        let dir = folder_of(&self.state).join("turns");
        let dir = dir.join(format!("{mission}-{}", turn.id));
        let outcome = self
            .ready(&known, &turn, &dir)
            .map(|call| call.run(Duration::from_secs(vapor_core::missions::TURN), &stopped));
        let _ = std::fs::remove_dir_all(&dir);
        match outcome {
            Ok(outcome) => outcome,
            Err(why) => Some(Outcome::Failed(why)),
        }
    }

    /// Writes down what a turn has to know, and gets a client ready to read it.
    fn ready(&self, known: &Known, turn: &Turn, dir: &Path) -> Result<Call, String> {
        let (mission, manager) = (&known.managed.mission, &known.manager);
        let db = self.db()?;
        let login = self.hands.logins().into_iter().find(|l| l.id == turn.login);
        let login = login.ok_or("Its login is gone.")?;
        let home = self.state.effective_home_dir();
        let offer = model_cache::offer(&home, &turn.login, turn.model);
        let offer = offer.ok_or_else(|| format!("This login has no {}.", turn.model.name()))?;

        let folder = Path::new(&mission.folder);
        let tasks: Vec<_> = manager
            .workers
            .iter()
            .filter_map(|w| Some((w, self.state.get_task(w.session.as_ref()?)?)))
            .collect();
        let place =
            |(worker, task): &(&Worker, TaskRecord)| (worker.name.clone(), task.cwd.clone());
        let places: BTreeMap<_, _> = tasks.iter().map(place).collect();
        let tasks: Vec<_> = tasks.into_iter().map(|(_, task)| task).collect();
        let ours = git::repository(folder);
        let shown = crate::home::read(&self.state);
        let near = |session: &Session| {
            let there = Path::new(&session.folder);
            let same = match &ours {
                Some(ours) => git::repository(there).as_ref() == Some(ours),
                None => there.starts_with(folder) || folder.starts_with(there),
            };
            same && session.mission.as_ref() != Some(&mission.id)
        };
        let open = db.mission_questions(&mission.id)?.into_iter();
        let open: Vec<_> = open
            .map(|question| Question {
                key: question.key,
                question: question.question,
                choices: question.choices,
            })
            .collect();
        let facts = Facts {
            mission,
            manager,
            seen: &known.seen,
            log: &db.mission_log(&mission.id, LOG.max(known.managed.unread.len()))?,
            open: &open,
            chapters: &crate::home::sessions::chapters_of(&self.state, &tasks),
            repository: &git::describe(folder, &places),
            places: &places,
            missions: &shown.missions,
            sessions: &shown.sessions.into_iter().filter(near).collect::<Vec<_>>(),
            models: &shown.models,
            logins: &shown.usage.logins,
            now: DaemonState::now_secs(),
            clock: local_time,
        };
        let failed = |e: std::io::Error| format!("Vapor couldn't write the turn's folder: {e}");
        vapor_os::private_file::create_dir(dir, true).map_err(failed)?;
        let prompt = facts.write(dir).map_err(failed)?;
        self.hands.client(&Job {
            login: &login,
            model: &offer.args(Some(Effort::High)),
            dir,
            folder,
            prompt: &prompt,
            shape: &facts.shape(),
            home: &home,
        })
    }

    // ---- What came of it ----

    pub(super) fn hear(&self, news: News, clock: Clock) {
        match news {
            News::Nothing | News::Again => {}
            News::Pane { mission, key, pane } => {
                self.changes(&mission, clock, |view| view.opened(&key, pane.clone()));
            }
            News::Thought {
                mission,
                turn,
                outcome,
            } => {
                if let Some(outcome) = outcome.map(checked) {
                    if outcome == Outcome::Limit {
                        self.limit(&mission, turn);
                    }
                    self.changes(&mission, clock, |view| view.ended(turn, outcome.clone()));
                }
                // If the record still has it, the next look takes it out and starts another.
                let mut turns = lock(&self.turns);
                if turns.get(&mission).is_some_and(|r| r.turn == turn) {
                    turns.remove(&mission);
                }
            }
        }
    }

    fn limit(&self, mission: &str, turn: u64) {
        let managed = self.db().and_then(|db| db.managed_mission(mission));
        let manager = managed
            .ok()
            .flatten()
            .map(|m| Manager::read(&m.manager, 0).0);
        let its = manager.and_then(|manager| manager.turn);
        if let Some(turn) = its.filter(|its| its.id == turn) {
            self.hands.empty(&turn.login);
        }
    }

    /// Stops every turn. Nothing of them has happened, so the next daemon runs them again.
    pub(super) fn stop(&self) {
        for running in lock(&self.turns).values() {
            running.stop.store(true, Ordering::Relaxed);
        }
    }
}

/// A step as the store takes it.
pub(super) fn stored(mission: &MissionRecord, step: Step) -> MissionStep {
    let line = |line: Line| NewEntry {
        author: line.author,
        kind: line.kind,
        text: line.text,
        session: line.session,
        key: line.key,
    };
    MissionStep {
        id: mission.id.clone(),
        revision: mission.revision,
        manager: step.manager.json(),
        busy: step.busy(),
        status: step.status,
        status_line: step.status_line,
        done: step.done,
        check_at: step.check_at,
        run_at: step.run_at,
        read_to: step.read_to,
        lines: step.lines.into_iter().map(line).collect(),
        messages: step.messages,
        asks: step.asks.into_iter().map(new_question).collect(),
        withdraw: step.withdraw,
    }
}

fn new_question(question: Question) -> NewQuestion {
    NewQuestion {
        key: question.key,
        question: question.question,
        choices: question.choices,
    }
}

/// An answer with a question that can't be asked doesn't count, or the store would refuse all
/// of it.
fn checked(outcome: Outcome) -> Outcome {
    let Outcome::Answer(answer, _) = &outcome else {
        return outcome;
    };
    for act in &answer.actions {
        if let Act::Ask {
            key,
            question,
            choices,
        } = act
        {
            let question = NewQuestion {
                key: key.clone(),
                question: question.clone(),
                choices: choices.clone(),
            };
            if let Err(why) = question.check() {
                return Outcome::Failed(format!("The question {key} can't be asked: {why}"));
            }
        }
    }
    outcome
}

/// Where Vapor keeps what it can make again.
fn folder_of(state: &DaemonState) -> PathBuf {
    state.effective_home_dir().join(".local/state/vapor")
}

/// The time on the wall here, such as `2026-12-22T19:06:00-04:00`.
fn local_time(at: Secs) -> String {
    let utc = vapor_telemetry::time::rfc3339;
    let Some(offset) = vapor_os::terminal::utc_offset(at) else {
        return utc(at);
    };
    let time = utc(at.saturating_add_signed(offset.into()));
    let (sign, off) = (
        if offset < 0 { '-' } else { '+' },
        offset.unsigned_abs() / 60,
    );
    let time = time.trim_end_matches('Z');
    format!("{time}{sign}{:02}:{:02}", off / 60, off % 60)
}
