// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Looks at the missions, stores what `vapor_core::missions` decides, and carries it out.
//!
//! Everything here blocks, and nothing here reads the clock. So a test can run a whole week in
//! a moment. `super::keep` calls it from the daemon.

#[path = "desk_repairs.rs"]
mod repairs;

#[path = "desk_scaling.rs"]
mod scaling;

use super::git;
use super::hands::Hands;
use super::seen::{Clock, Eyes};
use crate::home::actions::{NewSession, Settled, conversation, ended, session_id};
use crate::home::{No, missions, models, usage};
use crate::state::DaemonState;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use vapor_core::missions::{
    Do, Doing, Folder, How, Line, Manager, Notice, Outcome, Pane, Question, Room, Seen,
    SeenSession, Stage, Step, Turn, View, Worker, available_worker, group, weaker_notice,
    worker_start,
};
use vapor_core::naming::title_from_intent;
use vapor_core::ranking::per_token;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Choices, Effort, ModelRow, Refusal, Role, Secs, Session};
use vapor_proto::missions::{Author, EntryKind, MissionRecord, Status};
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, TaskRecord, TaskState};
use vapor_providers::manager_turn::{Call, Facts, Job};
use vapor_providers::{mission_receipts, model_cache};
use vapor_store::VaporStore;
use vapor_store::locks::{Mutex, MutexGuard};
use vapor_store::missions::{Managed, MissionStep, NewEntry, NewNotice, NewQuestion};

/// How many entries of the log a turn reads at least.
const LOG: usize = 40;
/// How many managers think at the same time.
const THINKERS: usize = 3;
/// How often Vapor looks for expired start records and unused worktrees.
const TIDY: Duration = Duration::from_secs(600);
/// A program that still runs this long after its client ended won't end by itself.
const ENDING: Secs = 120;
/// How long the file stays that let a session's client start only once.
const STARTS: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A look goes on while something changes. More rounds than this mean a mistake in the rules.
const ROUNDS: usize = 32;

/// Something to do outside the store.
#[derive(Debug, Clone)]
pub(super) enum Task {
    Do {
        mission: String,
        what: Do,
        /// The folder and the decision that allowed this worker to start.
        folder: (String, Folder),
    },
    /// Read Field in a background task. A large worktree must not stall
    /// the scheduler when the screen needs a refresh.
    InspectChecks(String),
    Sample {
        mission: String,
        revision: u64,
        key: String,
    },
    PollRun {
        mission: String,
        revision: u64,
        run: String,
    },
    /// Runs a turn of the manager.
    Think {
        mission: String,
        turn: u64,
        stop: Arc<AtomicBool>,
    },
    /// Closes the pane of a session that has ended.
    Clear(String),
    /// Removes worktrees of workers that ended.
    Tidy,
}

/// What came of a task.
#[derive(Debug)]
pub(super) enum News {
    Sampled {
        mission: String,
        revision: u64,
        key: String,
        samples: BTreeMap<String, vapor_core::contracts::Sample>,
    },
    Observed {
        mission: String,
        revision: u64,
        run: String,
        result: vapor_core::monitors::GithubRunObservation,
    },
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

impl News {
    /// Asking again at once would give the same answer.
    pub(super) fn is_later(&self) -> bool {
        let waits = |pane: &Pane| matches!(pane, Pane::Later(_));
        matches!(self, Self::Again) || matches!(self, Self::Pane { pane, .. } if waits(pane))
    }
}

impl Task {
    /// Two tasks with the same key never run at the same time.
    pub(super) fn key(&self) -> String {
        match self {
            Self::PollRun { mission, .. } => format!("{mission}/github-run"),
            Self::Sample { mission, .. } => format!("{mission}/observations"),
            Self::InspectChecks(mission) => format!("{mission}/checks"),
            Self::Clear(session) => format!("close/{session}"),
            Self::Tidy => "tidy".into(),
            Self::Think { mission, turn, .. } => format!("{mission}/turn/{turn}"),
            Self::Do { what, .. } => match what {
                // Settlement must wait for checkout and the reply from Rex. Until
                // then a missing record doesn't mean that nothing will open.
                Do::Open { key, .. }
                | Do::OpenChat { key, .. }
                | Do::Settle { key, .. }
                | Do::Type { key, .. } => key.clone(),
                Do::Close { session } => format!("close/{session}"),
            },
        }
    }
}

/// A turn that runs, or waits for others to end.
struct Running {
    mission: String,
    turn: u64,
    stop: Arc<AtomicBool>,
    begun: bool,
}

pub(super) struct Desk {
    pub(super) state: DaemonState,
    hands: Arc<dyn Hands>,
    eyes: Mutex<Eyes>,
    /// One for each mission at most. Whoever comes first begins first.
    turns: Mutex<Vec<Running>>,
    /// When Vapor last looked for worktrees to remove.
    tidied: Mutex<Option<Duration>>,
    copying: Mutex<()>,
    /// The last shell cleanup attempted for each worker the manager remembers.
    cleared: Mutex<BTreeMap<String, String>>,
    /// The sessions of missions that were just archived. One whose client ended by itself left
    /// its pane.
    leavings: Mutex<Vec<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A mission as the rules want it.
struct Known {
    managed: Managed,
    manager: Manager,
    seen: Seen,
    fence: Option<vapor_store::verification::Fence>,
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

// Empty managers keep their place in the ordinary sweep, even if they
// couldn't be decoded. The final read reports corruption to the person.
fn snapshots(all: Vec<Managed>) -> Vec<(MissionRecord, Option<Manager>)> {
    all.into_iter()
        .map(|row| (row.mission, Manager::decode(&row.manager).ok()))
        .collect()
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
            tidied: Mutex::default(),
            copying: Mutex::default(),
            cleared: Mutex::default(),
            leavings: Mutex::default(),
        }
    }

    fn db(&self) -> Result<VaporStore, String> {
        self.state.vapor_store().map_err(|e| e.to_string())
    }

    /// Looks at every mission until nothing changes, and returns what there is to do.
    pub(super) fn look(&self, clock: Clock) -> Result<Vec<Task>, String> {
        let db = self.db()?;
        if !super::keep::imported(&self.state, &db, clock)? {
            return Ok(Vec::new());
        }
        let disabled_shepherds: HashSet<String> =
            if crate::settings::is_disabled_by_env(vapor_proto::settings::Setting::Shepherd) {
                db.shepherd_missions()?.into_iter().map(|m| m.id).collect()
            } else {
                HashSet::new()
            };
        for id in &disabled_shepherds {
            self.follow(id, None);
        }
        let mut all = snapshots(usage::managed(&self.state, &db)?);
        let mut waiting = BTreeMap::new();
        for (mission, _) in &all {
            if !disabled_shepherds.contains(&mission.id)
                && mission.status == Status::Active
                && let Err(why) = super::unbound(&self.state, &mission.folder)
            {
                waiting.insert(mission.id.clone(), why);
            }
        }
        let held = |id: &str| disabled_shepherds.contains(id) || waiting.contains_key(id);
        self.follow_repairs(&db, &all, held, clock);
        // Whoever waits longest for usage goes first when some comes back.
        all.sort_by_key(|(_, m)| {
            m.as_ref()
                .and_then(|m| m.empty.as_ref())
                .map_or(u64::MAX, |e| e.since)
        });
        for (mission, _) in all {
            let id = &mission.id;
            if held(id) {
                continue;
            }
            let rests = |_| !self.changes(id, clock, false, |view| view.plan());
            if !(0..ROUNDS).any(rests) {
                eprintln!("vapord: mission {id} doesn't come to rest");
            }
        }
        self.group(&db, clock, &disabled_shepherds)?;
        let mut tasks = Vec::new();
        let mut sessions = Vec::new();
        let mut problems = BTreeMap::new();
        let mut offers = scaling::Offers::default();
        for managed in db.managed_with_problems(&mut problems)? {
            if disabled_shepherds.contains(&managed.mission.id) {
                // Disabling a job cannot return its outstanding quota.
                match Manager::decode(&managed.manager) {
                    Ok(manager) => offers.account(&manager, clock.now),
                    Err(why) => {
                        problems.insert(managed.mission.id, why.into());
                    }
                }
                continue;
            }
            let mut known = match self.try_know(managed, clock) {
                Ok(known) => known,
                Err((id, why)) => {
                    problems.insert(id, why.into());
                    continue;
                }
            };
            if self
                .state
                .mission_memory()
                .checks_due(&mut known.managed.mission, clock.now)
            {
                tasks.push(Task::InspectChecks(known.managed.mission.id.clone()));
            }
            let mission = &known.managed.mission.id;
            let held = waiting.contains_key(mission);
            offers.observe(known.view(clock), held);
            if !held {
                self.tell_chat(&known, clock);
            }
            sessions.extend(known.seen.sessions.keys().cloned());
            if !held && let Some(key) = known.view(clock).watch_due() {
                tasks.push(Task::Sample {
                    mission: mission.clone(),
                    revision: known.managed.mission.revision,
                    key,
                });
            }
            if let Some(run) = known.view(clock).poll_due() {
                tasks.push(Task::PollRun {
                    mission: mission.clone(),
                    revision: known.managed.mission.revision,
                    run: run.to_owned(),
                });
            }
            let mut todo = known.view(clock).todo();
            if held {
                todo.retain(|what| matches!(what, Do::Close { .. } | Do::Settle { .. }));
            }
            tasks.extend(todo.into_iter().map(|what| Task::Do {
                mission: mission.clone(),
                what,
                folder: (known.managed.mission.folder.clone(), known.seen.folder),
            }));
            tasks.extend(self.left(&known.manager));
        }
        for id in problems.keys() {
            self.follow(id, None);
        }
        // Explain a persistent wait without cancelling a turn already running.
        problems.extend(waiting);
        match db.mission_read_warnings_checked(
            &self.state.host_id().0,
            clock.now,
            &problems,
            Some(&crate::notifications_v2::pending_after_stop),
        ) {
            Ok(true) => crate::home::touch(&self.state),
            Ok(false) => {}
            Err(why) => eprintln!("vapord: can't update mission warnings: {why}"),
        }
        tasks.extend(lock(&self.leavings).drain(..).map(Task::Clear));
        lock(&self.eyes).keep(&sessions);
        lock(&self.cleared).retain(|session, _| sessions.contains(session));
        let mut turns = lock(&self.turns);
        let mut thinkers = turns.iter().filter(|r| r.begun).count();
        let most = if self.state.mission_memory().held() {
            0
        } else {
            THINKERS
        };
        for running in turns.iter_mut().filter(|r| !r.begun) {
            if problems.contains_key(&running.mission) {
                continue;
            }
            if thinkers >= most {
                break;
            }
            thinkers += 1;
            running.begun = true;
            tasks.push(Task::Think {
                mission: running.mission.clone(),
                turn: running.turn,
                stop: running.stop.clone(),
            });
        }
        usage::note_turns(&self.state, thinkers);
        drop(turns);
        // [missions.reserve] Ordinary sessions, workers, and manager turns
        // have first choice. The next look picks up any new opening.
        let quiet = thinkers == 0 && problems.is_empty() && tasks.is_empty() && most > 0;
        self.admit_extra(offers, clock, quiet);
        let mut tidied = lock(&self.tidied);
        if tidied.is_none_or(|at| clock.awake >= at + TIDY) {
            *tidied = Some(clock.awake);
            tasks.push(Task::Tidy);
        }
        Ok(tasks)
    }

    /// After a restart, Rex shows a shell where each session was. A worker that had finished
    /// doesn't come back, so its tab closes.
    fn left(&self, manager: &Manager) -> Vec<Task> {
        let mut cleared = lock(&self.cleared);
        let over = |w: &&Worker| matches!(w.stage, Stage::Ended { closing: false, .. });
        let over = manager.workers.iter().filter(over);
        over.filter_map(|worker| {
            let session = worker.session.clone()?;
            let pane = self.hands.left(&session)?;
            if cleared.get(&session) == Some(&pane) {
                return None;
            }
            cleared.insert(session.clone(), pane);
            Some(Task::Clear(session))
        })
        .collect()
    }

    /// The person closed the whole group in Rex, or answered what follows from that.
    fn group(
        &self,
        db: &VaporStore,
        clock: Clock,
        disabled_shepherds: &HashSet<String>,
    ) -> Result<(), String> {
        for _ in 0..ROUNDS {
            let all = db
                .managed_missions()?
                .into_iter()
                .filter(|m| !disabled_shepherds.contains(&m.mission.id));
            let known: Vec<_> = all
                .filter_map(|managed| self.know(managed, clock))
                .collect();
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

    /// The chat may have no wrapper yet. Keep the first notice until the
    /// inbox accepts it, using one durable key even across a lost reply.
    fn tell_chat(&self, known: &Known, clock: Clock) {
        use vapor_store::landings::Queued;
        let mission = &known.managed.mission;
        let chat = &known.manager.chat;
        if mission.status != Status::Active || chat.weaker_queued {
            return;
        }
        let (Some(id), Some(text)) = (&mission.chat, &chat.weaker) else {
            return;
        };
        let key = format!("mission/{}/weaker", mission.id);
        match self.state.queue_session_message(id, &key, text) {
            Ok(Queued::Queued | Queued::AlreadyQueued) => {
                let step = known.view(clock).weaker_queued();
                if let Err(why) = self.store(known, step, clock) {
                    eprintln!("vapord: mission {}: {why}", mission.id);
                }
            }
            Ok(Queued::NoSession) => {}
            Err(why) => eprintln!("vapord: mission {}: {why}", mission.id),
        }
    }

    /// Changes a mission by a rule. Says whether anything changed.
    fn changes(
        &self,
        id: &str,
        clock: Clock,
        claims_done: bool,
        rule: impl Fn(View<'_>) -> Option<Step>,
    ) -> bool {
        // Somebody else may change the mission between the read and the write.
        for _ in 0..ROUNDS {
            let managed = self.db().and_then(|db| db.managed_mission(id));
            let stored = managed.and_then(|managed| {
                let Some(managed) = managed else {
                    return Ok(None);
                };
                let Some(mut known) = self.know(managed, clock) else {
                    return Ok(None);
                };
                // [missions.turn] Re-evaluate on every write retry, on restart,
                // and when a worker leaves after the manager answered.
                let mission = &mut known.managed.mission;
                let completing = claims_done || (mission.done && mission.status == Status::Active);
                if completing && self.db()?.mission_has_open_work(id)? {
                    // [work.request] Use the same delayed retry as a missing
                    // Field result. The block applies to this step only. A
                    // change of owner advances the mission revision.
                    let checks =
                        mission
                            .checks
                            .get_or_insert_with(|| vapor_proto::missions::Checks {
                                required: Vec::new(),
                                problem: None,
                            });
                    checks.problem = Some("This mission has open work.".into());
                } else if completing && mission.checks.is_some() {
                    let memory = self.state.mission_memory();
                    if !claims_done {
                        // A quiet sweep can skip Git. A cached result may only
                        // skip a no-op, never authorize a step.
                        memory.show_checks(mission);
                        if rule(known.view(clock)).is_none() {
                            return Ok(None);
                        }
                    }
                    known.fence = memory.refresh_checks(
                        &self.state,
                        &self.db()?,
                        &mut known.managed.mission,
                        clock.now,
                    );
                }
                let mut step = rule(known.view(clock));
                // [missions.stop] A report can outlive the screen cache.
                // Sample Field once when the rule emits it, never on a pending poll.
                if !completing
                    && known.managed.mission.checks.is_some()
                    && step.as_ref().is_some_and(|s| {
                        s.notices
                            .iter()
                            .any(|n| n.key == vapor_proto::missions::PROGRESS_REPORT)
                    })
                {
                    self.state.mission_memory().refresh_checks(
                        &self.state,
                        &self.db()?,
                        &mut known.managed.mission,
                        clock.now,
                    );
                    step = rule(known.view(clock));
                }
                step.map(|next| self.store(&known, next, clock)).transpose()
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

    fn store(&self, known: &Known, step: Step, clock: Clock) -> Result<bool, String> {
        let mission = &known.managed.mission;
        let turn = step.manager.turn.as_ref().map(|turn| turn.id);
        let archives = step.manager.archived && !known.manager.archived;
        let host = &self.state.host_id().0;
        let step = stored(mission, step);
        let db = self.db()?;
        let write = || db.step_mission_with_checks(host, &step, clock.now, known.fence.as_ref());
        let saved = if step.status == mission.status {
            write()?
        } else {
            usage::change_activity(&self.state, &db, step.status == Status::Active, write)?
        };
        if !saved {
            return Ok(false);
        }
        // Only the writer that committed the transition can count it. Never
        // record the title, outcome text, work checks, or mission ID.
        if step.done
            && !mission.done
            && let Some(r) = vapor_telemetry::global()
        {
            r.record(vapor_telemetry::Event::FeatureUsed(
                vapor_telemetry::Feature::MissionCompleted,
                vapor_telemetry::ResultCode::Ok,
                None,
            ));
        }
        if archives {
            let workers = known.manager.workers.iter();
            let sessions = workers.filter_map(|worker| worker.session.clone());
            lock(&self.leavings).extend(sessions.chain(mission.chat.clone()));
        }
        self.follow(&mission.id, turn);
        crate::home::touch(&self.state);
        Ok(true)
    }

    /// Only the turn in the record may run. A new one is known here before the next look, or
    /// that would take it for one that a stopped daemon left.
    fn follow(&self, mission: &str, turn: Option<u64>) {
        let mut turns = lock(&self.turns);
        if turn_of(&turns, mission) == turn {
            return;
        }
        for old in turns.extract_if(.., |running| running.mission == mission) {
            old.stop.store(true, Ordering::Relaxed);
        }
        if let Some(turn) = turn {
            turns.push(Running {
                mission: mission.into(),
                turn,
                stop: Arc::default(),
                begun: false,
            });
        }
    }

    /// Reads a mission's manager, and sees what is around it.
    fn know(&self, managed: Managed, clock: Clock) -> Option<Known> {
        self.try_know(managed, clock)
            .inspect_err(|(id, _)| self.follow(id, None))
            .ok()
    }

    fn try_know(&self, managed: Managed, clock: Clock) -> Result<Known, (String, &'static str)> {
        let mission = &managed.mission;
        let mut manager = super::keep::manager(&self.state, &managed, clock.now)
            .map_err(|why| (mission.id.clone(), why))?;
        let active = mission.status == Status::Active;
        let mut sessions = self.sessions(mission.chat.as_deref(), &manager, clock);
        let folder = self.folders(mission, &mut sessions, clock);
        let seen = Seen {
            sessions,
            turn: turn_of(&lock(&self.turns), &mission.id),
            room: if active {
                let repairs = manager
                    .repairs_for(mission, &managed.unread)
                    .unwrap_or_default();
                self.hands.room(&manager, repairs, clock.now)
            } else {
                Room::Empty { until: None }
            },
            rex: self.hands.rex(),
            folder,
            usual: missions::mission_choice(&self.state, mission).family,
            week: self.state.used().of(&mission.id).week,
            count_fails: self.state.used().fails(),
        };
        // Settle a paused opening like a lost reply. Even after a restart,
        // a fence tells us it was cancelled and costs no worker retry.
        if mission.status == Status::Paused {
            for worker in &mut manager.workers {
                let Stage::Opening { asked, .. } = &mut worker.stage else {
                    continue;
                };
                let Some(id) = &worker.session else { continue };
                match seen.sessions.get(id).map(|session| &session.doing) {
                    None | Some(Doing::Opening) => *asked = false,
                    // Closing the pane or group is a decision, even if it was fenced.
                    Some(Doing::Closed(How::Person | How::Group)) => {}
                    Some(Doing::Closed(_))
                        if mission_receipts::fenced(&self.state.effective_home_dir(), id) =>
                    {
                        *asked = false;
                    }
                    _ => {}
                }
            }
        }
        Ok(Known {
            managed,
            manager,
            seen,
            fence: None,
        })
    }

    fn sessions(
        &self,
        chat: Option<&str>,
        manager: &Manager,
        clock: Clock,
    ) -> BTreeMap<String, SeenSession> {
        let home = self.state.effective_home_dir();
        let login = |id: &AccountId| {
            self.hands
                .logins()
                .into_iter()
                .find(|login| &login.id == id)
        };
        let workers = manager.workers.iter().filter_map(Worker::observed_session);
        let mut eyes = lock(&self.eyes);
        workers
            .chain(chat)
            .filter_map(|id| self.state.get_task(id))
            .filter(|task| !task.uses_connection())
            .map(|task| {
                let seen = eyes.session(&task, &home, login, clock);
                (task.id, seen)
            })
            .collect()
    }

    /// Git gives every worker a folder of its own. Without git, workers take turns, also with
    /// those of other missions in the same folder.
    fn folder(&self, mission: &MissionRecord, clock: Clock) -> Folder {
        self.folders(mission, &mut BTreeMap::new(), clock)
    }

    fn folders(
        &self,
        mission: &MissionRecord,
        sessions: &mut BTreeMap<String, SeenSession>,
        clock: Clock,
    ) -> Folder {
        let home = real(&mission.folder);
        // Read other managers at most once for all the directories in this snapshot.
        let occupied = std::cell::OnceCell::new();
        let taken = |path: &Path| {
            occupied
                .get_or_init(|| self.occupied(mission, clock).ok())
                .as_ref()
                .is_none_or(|paths| paths.contains(path))
        };
        for (id, session) in sessions {
            if Some(id) != mission.chat.as_ref()
                && let Some(task) = self.state.get_task(id)
            {
                let cwd = real(&task.cwd);
                if cwd != home {
                    let busy = taken(&cwd);
                    session.elsewhere = Some((cwd, busy));
                }
            }
        }
        // While Git fails, nobody knows which of the two it is. Making the worker's copy fails,
        // too, and the log says why.
        if lock(&self.eyes).has_commit(Path::new(&mission.folder), clock) != Some(false) {
            return Folder::Own;
        }
        Folder::Shared {
            taken: taken(&home),
        }
    }

    /// A folder edit moves future starts. Existing sessions, including those
    /// being reopened, still use the directory recorded for that session.
    fn occupied(&self, mission: &MissionRecord, clock: Clock) -> Result<HashSet<PathBuf>, String> {
        let db = self.db()?;
        let mut occupied = HashSet::new();
        for other in db.other_mission_managers(mission)? {
            let Ok(mut manager) = Manager::decode(&other.manager) else {
                // Keep the configured folder and any workers we can still find.
                occupied.insert(real(&other.folder));
                for task in db.mission_sessions(&other.id)? {
                    if matches!(
                        vapor_proto::missions::mission_of(&task),
                        Some((_, Role::Worker))
                    ) {
                        occupied.insert(real(&task.cwd));
                    }
                }
                continue;
            };
            manager.workers.retain(Worker::holds_place);
            let sessions = self.sessions(None, &manager, clock);
            for worker in manager.workers.iter().filter(|w| w.uses_folder(&sessions)) {
                // Rex may already have opened a pane whose reply was lost.
                let task = match &worker.session {
                    Some(id) => self.state.get_task(id),
                    None => self.state.get_task(&session_id(&worker.key)),
                };
                let at = task.as_ref().map_or(&other.folder, |task| &task.cwd);
                occupied.insert(real(at));
            }
        }
        Ok(occupied)
    }

    // ---- Carrying out ----

    pub(super) fn carry_out(&self, task: &Task, clock: Clock) -> News {
        match task {
            Task::Sample {
                mission,
                revision,
                key,
            } => {
                let Ok(db) = self.db() else {
                    return News::Again;
                };
                let Ok(Some(latest)) = db.managed_mission(mission) else {
                    return News::Again;
                };
                if latest.mission.status != Status::Active || latest.mission.revision != *revision {
                    return News::Nothing;
                }
                let Ok(manager) = Manager::decode(&latest.manager) else {
                    return News::Nothing;
                };
                if manager.watches.approved_folder.as_deref()
                    != Some(latest.mission.folder.as_str())
                {
                    return News::Nothing;
                }
                let (Some(watches), Some(rule)) =
                    (manager.plan.watches.as_deref(), manager.watches.rule(key))
                else {
                    return News::Nothing;
                };
                let mut samples = BTreeMap::new();
                // [missions.stop] A rule can have several remote inputs. Recheck
                // scope and time before each read, and revision again at commit.
                for name in rule.names() {
                    let Some(source) = watches.resolve(name) else {
                        return News::Nothing;
                    };
                    if matches!(
                        source.kind,
                        vapor_proto::watches::Kind::Capacity | vapor_proto::watches::Kind::Signal
                    ) {
                        continue;
                    }
                    let now = self.hands.now();
                    if manager.blocks_assignments(now)
                        || !manager.watches.accepts_sample(key, now)
                        || super::unbound(&self.state, &latest.mission.folder).is_err()
                        || latest
                            .mission
                            .auto_stop
                            .and_then(|p| p.until)
                            .is_some_and(|at| now >= at)
                        || !db.mission_record(mission).is_ok_and(|m| {
                            m.is_some_and(|m| m.status == Status::Active && m.revision == *revision)
                        })
                    {
                        return News::Nothing;
                    }
                    let sample = super::observe::sample(
                        &self.state,
                        &db,
                        &latest.mission,
                        &source,
                        manager.watches.cursor(key, name),
                        now,
                    );
                    samples.insert(name.into(), sample);
                }
                News::Sampled {
                    mission: mission.clone(),
                    revision: *revision,
                    key: key.clone(),
                    samples,
                }
            }
            Task::PollRun {
                mission,
                revision,
                run,
            } => {
                let Ok(Some(latest)) = self.db().and_then(|db| db.managed_mission(mission)) else {
                    return News::Again;
                };
                if latest.mission.status != Status::Active
                    || latest.mission.revision != *revision
                    || !Manager::decode(&latest.manager).is_ok_and(|m| !m.expired(self.hands.now()))
                {
                    return News::Nothing;
                }
                let result = match vapor_core::monitors::parse_github_run_target(run) {
                    Ok(vapor_proto::monitors::MonitorTarget::GithubRun {
                        host,
                        repo,
                        run_id,
                        ..
                    }) if host.is_empty() => self.hands.poll_run(&repo, run_id),
                    _ => vapor_core::monitors::GithubRunObservation::Error(
                        "Invalid workflow run.".into(),
                    ),
                };
                News::Observed {
                    mission: mission.clone(),
                    revision: *revision,
                    run: run.clone(),
                    result,
                }
            }
            Task::InspectChecks(id) => {
                let Ok(db) = self.db() else {
                    return News::Again;
                };
                if let Ok(Some(mut mission)) = db.mission_record(id) {
                    self.state.mission_memory().refresh_checks(
                        &self.state,
                        &db,
                        &mut mission,
                        clock.now,
                    );
                }
                News::Nothing
            }
            Task::Clear(session) => {
                self.hands.clear(session);
                News::Nothing
            }
            Task::Tidy => {
                let _ = mission_receipts::sweep(&self.state.effective_home_dir(), STARTS);
                self.tidy(clock.now);
                News::Nothing
            }
            Task::Do {
                mission,
                what,
                folder,
            } => self.act(mission, what, folder, clock),
            Task::Think {
                mission,
                turn,
                stop,
            } => News::Thought {
                mission: mission.clone(),
                turn: *turn,
                outcome: self.think(mission, *turn, stop, clock),
            },
        }
    }

    fn act(&self, mission: &str, what: &Do, folder: &(String, Folder), clock: Clock) -> News {
        let news = |key: &str, pane| News::Pane {
            mission: mission.into(),
            key: key.into(),
            pane,
        };
        // Even a close must still belong to a readable manager. Worker
        // openings have their own check below, repeated after checkout.
        if !matches!(what, Do::Open { .. }) {
            let managed = match self.db().and_then(|db| db.managed_mission(mission)) {
                Ok(Some(managed)) => managed,
                Ok(None) => return News::Nothing,
                Err(_) => return News::Again,
            };
            let Some(known) = self.know(managed, clock) else {
                return News::Nothing;
            };
            if !known.view(clock).todo().contains(what) {
                return News::Nothing;
            }
            if matches!(what, Do::OpenChat { .. } | Do::Type { .. })
                && super::unbound(&self.state, &known.managed.mission.folder).is_err()
            {
                return News::Nothing;
            }
            if let Do::OpenChat { session, key } = what {
                let previous = session.as_deref().and_then(|id| self.state.get_task(id));
                let folder = Path::new(&known.managed.mission.folder);
                if let Some(stuck) = missing_folder(previous.as_ref(), folder) {
                    return news(key, stuck);
                }
            }
        }
        if let Do::Open { key, session, .. } | Do::OpenChat { key, session } = what {
            if session.as_ref().is_some_and(|id| self.ends(id, clock)) {
                return News::Again;
            }
            let home = self.state.effective_home_dir();
            let id = session.clone().unwrap_or_else(|| session_id(key));
            if let Err(error) = mission_receipts::prepare(&home, &id) {
                return news(key, Pane::Stuck(mission_receipts::start_error(&error)));
            }
        }
        let asked = |key: &str, asked: Result<String, No>| match asked {
            Ok(session) => news(key, Pane::Asked(session)),
            // Nothing is wrong with this pane. Rex went away, and may come back.
            Err(No(Refusal::Rex, _)) if !self.hands.rex() => News::Again,
            // The worker hasn't run. An update or a restart can make the wrapper available.
            Err(No(Refusal::Failed, why)) if crate::rex_client::program_unavailable(&why) => {
                news(key, Pane::Stuck(why))
            }
            Err(No(Refusal::UsedUp | Refusal::SignedOut, why)) => news(key, Pane::Later(why)),
            Err(No(_, why)) => news(key, Pane::Never(why)),
        };
        match what {
            Do::Open {
                key,
                worker,
                session,
            } => match self.worker(mission, worker, clock) {
                Ok(Some((mission, worker, extra)))
                    if worker.key == *key && worker.session == *session =>
                {
                    if mission.folder != folder.0 {
                        return News::Again;
                    }
                    let previous = session.as_deref().and_then(|id| self.state.get_task(id));
                    let elsewhere = previous
                        .as_ref()
                        .map(|task| real(&task.cwd))
                        .filter(|cwd| *cwd != real(&mission.folder));
                    if let Some(cwd) = &elsewhere
                        && self
                            .occupied(&mission, clock)
                            .ok()
                            .is_none_or(|paths| paths.contains(cwd))
                    {
                        return News::Again;
                    }
                    let at = Path::new(&mission.folder);
                    // Keep an existing directory after a folder edit. A merged
                    // worktree that cleanup removed needs a fresh checkout.
                    let keep = elsewhere
                        .as_ref()
                        .is_some_and(|cwd| cwd.is_dir() && !git::can_read(at, cwd));
                    let copy = if !keep && folder.1 == Folder::Own {
                        let state = folder_of(&self.state);
                        let _copying = lock(&self.copying);
                        // Serialize the estimate and the checkout. The next worker
                        // measures the volume after this one has written its files.
                        let check = |destination: &Path, commit: &str| {
                            crate::home::disk::check_worktree(&self.state, destination, || {
                                git::checkout_bytes(at, commit)
                            })
                        };
                        match git::copy_with_check(&state, at, &mission.id, &worker.name, check) {
                            Ok(copy) => Some(copy),
                            Err(why) => return news(key, Pane::Stuck(why)),
                        }
                    } else {
                        None
                    };
                    // A checkout can take minutes. The person may have stopped
                    // this worker or queued a different opening meanwhile.
                    if copy.is_some() {
                        match self.worker(&mission.id, &worker.name, clock) {
                            Ok(Some((m, w, current)))
                                if current == extra
                                    && m.folder == mission.folder
                                    && w.key == *key
                                    && w.session == *session => {}
                            Ok(_) => return News::Nothing,
                            Err(_) => return News::Again,
                        }
                    }
                    let destination = copy.as_ref().map_or(at, |copy| copy.folder.as_path());
                    if let Some(stuck) = missing_folder(previous.as_ref(), destination) {
                        return news(key, stuck);
                    }
                    // An opening can survive a restart. Recheck the shared
                    // folder before letting a worker use it.
                    if !keep
                        && let Folder::Shared { taken } = folder.1
                        && (taken || self.folder(&mission, clock) != folder.1)
                    {
                        return News::Again;
                    }
                    let launch = if extra { Some(clock) } else { None };
                    asked(
                        key,
                        self.open(&mission, &worker, session.as_deref(), copy, launch),
                    )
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
            Do::Settle { key, session } => {
                let task = session.as_ref().and_then(|id| self.state.get_task(id));
                let settled = if task.is_some_and(|task| ended(&task).is_some()) {
                    // Its last pane is gone, and nobody asked Rex for this one.
                    Settled::Never
                } else {
                    self.hands.settle(session.as_ref().unwrap_or(key))
                };
                news(
                    key,
                    match settled {
                        Settled::Started(session) => Pane::Started(session),
                        Settled::Never => Pane::Never("its pane didn't open in two minutes".into()),
                    },
                )
            }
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

    /// The client of this session has ended, and the program around it hasn't. It needs a few
    /// seconds, or a minute when the person closed its pane.
    fn ends(&self, session: &str, clock: Clock) -> bool {
        let ended = self.state.get_task(session).filter(|t| ended(t).is_some());
        ended.is_some_and(|task| clock.now < task.updated_at_secs + ENDING)
            && mission_receipts::runs(&self.state.effective_home_dir(), session)
    }

    fn worker(
        &self,
        mission: &str,
        name: &str,
        clock: Clock,
    ) -> Result<Option<(MissionRecord, Worker, bool)>, String> {
        let Some(managed) = self.db()?.managed_mission(mission)? else {
            return Ok(None);
        };
        if managed.mission.status != Status::Active
            || super::unbound(&self.state, &managed.mission.folder).is_err()
        {
            return Ok(None);
        }
        let manager = Manager::decode(&managed.manager)?;
        let Some(worker) = manager.workers.iter().find(|worker| {
            worker.name == name && matches!(worker.stage, Stage::Opening { asked: false, .. })
        }) else {
            return Ok(None);
        };
        // [missions.limit] Count receipts again after checkout. Rex can have
        // started this pane before the daemon saved its reply. Recover the
        // same key in that case, even while new openings have to wait.
        if manager.blocks_assignments(clock.now) {
            return Ok(None);
        }
        if manager.fuel_held(
            managed.mission.limit,
            self.state.used().of(mission).week,
            clock.now,
        ) {
            let current = worker
                .observed_session()
                .and_then(|id| self.state.get_task(id));
            if current.is_none_or(|task| ended(&task).is_some()) {
                return Ok(None);
            }
        }
        Ok(Some((
            managed.mission,
            worker.clone(),
            manager.optional_start(worker),
        )))
    }

    fn open(
        &self,
        mission: &MissionRecord,
        worker: &Worker,
        session: Option<&str>,
        copy: Option<git::Copy>,
        extra: Option<Clock>,
    ) -> Result<String, No> {
        let mut prompt = super::keep::prompt(mission, worker, copy.as_ref());
        if let Some(say) = worker.say.as_ref().filter(|_| worker.ran) {
            let task = session.and_then(|id| self.state.get_task(id));
            prompt = if task.is_some_and(|task| conversation(&task).is_some()) {
                say.clone()
            } else {
                // OpenCode begins a new conversation in each pane.
                format!(
                    "{prompt}\n\nYou began this before, and Vapor can't bring that conversation \
                     back. This came after it:\n\n{say}"
                )
            };
        }
        if let Some(session) = session {
            if extra.is_some() {
                return Err(No::new(Refusal::UsedUp, "Check the original extra start."));
            }
            return self.hands.reopen(session, &worker.key, Some(prompt));
        }
        let choices = models::choices(&self.state);
        let wish = self.wish(mission, &choices);
        let wanted = worker_start(&wish, choices.quality, worker.model, worker.effort);
        let rows = self.hands.worker_models(&mission.models);
        let start = if extra.is_some() {
            wanted
        } else {
            available_worker(&wish, choices.quality, &wanted, &rows, &mission.models)
        };
        if worker.scheduled
            && let Some(level) = mission.effort
            && (start.effort != Some(level)
                || !rows
                    .iter()
                    .flat_map(|row| &row.models)
                    .any(|model| model.family == start.family && model.efforts.contains(&level)))
        {
            let why = format!(
                "No login offers {} at {} effort.",
                start.family.name(),
                level.name()
            );
            return Err(No::new(Refusal::UsedUp, why));
        }
        // Missing limits also keep a subscription out of the worker
        // order. A failed native refresh is not evidence of exhaustion.
        // Never copy a client's error into the mission log.
        let explain = |no: No| {
            if no.0 != Refusal::UsedUp || extra.is_some() {
                return no;
            }
            let client = start.family.client();
            if self.worker_refresh_failed(client, &self.hands.logins()) {
                let name = client.product_name();
                return No::new(
                    Refusal::UsedUp,
                    format!("Vapor couldn't refresh usage for {name}. Check the login in Usage."),
                );
            }
            no
        };
        let (login, pass) = if let Some(clock) = extra {
            let grant = self.confirm_extra(mission, worker, &start, &rows, clock);
            let pass = grant.ok_or_else(|| No::new(Refusal::UsedUp, "Spare usage changed."))?;
            prompt = format!(
                "This is one optional pass. Finish with a report after one bounded task. \
                Use existing materials only. Do not make external reads or writes, spend money, \
                start other agents, schedule work, or change mission settings. Stop if the task \
                overlaps other work or these limits leave nothing useful to do.\n\n{prompt}"
            );
            (Some(pass.login.0.clone()), Some(pass))
        } else {
            (self.named_login(&rows, &start).map_err(explain)?, None)
        };
        let title = title_from_intent(&worker.brief).unwrap_or_default();
        let (folder, mission_folder) = match copy {
            Some(copy) => (
                copy.folder.to_string_lossy().into_owned(),
                Some(mission.folder.clone()),
            ),
            None => (mission.folder.clone(), None),
        };
        self.hands
            .begin(
                NewSession {
                    openrouter_model: None,
                    key: worker.key.clone(),
                    prompt,
                    title: Some(format!("{}: {title}", worker.name)),
                    family: start.family,
                    effort: start.effort,
                    ultra: start.ultra == Some(true),
                    folder,
                    mission_folder,
                    login,
                    mission: Some((mission.id.clone(), Role::Worker)),
                },
                pass,
            )
            .map_err(explain)
    }

    /// Match the model picker's local logins and rules for new work.
    fn worker_refresh_failed(
        &self,
        client: vapor_proto::home::Client,
        rows: &[vapor_proto::AccountRecord],
    ) -> bool {
        let host = self.state.host_id();
        let local = model_cache::local_catalogs(rows, Some(host), &crate::state::local_hostname());
        let failed = self.state.usage_trouble().refresh_failures(host);
        vapor_core::ranking::for_new_work(local)
            .into_iter()
            .any(|row| Some(row.provider) == client.provider() && failed(row))
    }

    /// A worker goes to a login that is billed per token only by its name. Such a login has room
    /// in these rows only while no other one could run the mission.
    fn named_login(&self, rows: &[ModelRow], start: &Started) -> Result<Option<String>, No> {
        let mut paid = self.hands.logins();
        paid.retain(per_token);
        let mut models = rows.iter().flat_map(|row| &row.models);
        let model = models.find(|model| model.family == start.family);
        let Some(model) = model.filter(|_| !paid.is_empty()) else {
            return Ok(None);
        };
        if matches!(model.room, vapor_proto::home::Room::UsedUp { .. }) {
            let model = start.family.name();
            let say = format!("No login that a worker may use has room for {model}.");
            return Err(No::new(Refusal::UsedUp, say));
        }
        let order = model.order_for(start.effort, start.ultra == Some(true));
        let first = order
            .first()
            .filter(|id| paid.iter().any(|l| l.id.0 == **id));
        Ok(first.cloned())
    }

    /// The mission chat keeps the person's choice even when the client has moved.
    fn wish(&self, mission: &MissionRecord, choices: &Choices) -> Started {
        let mut wish = missions::mission_choice(&self.state, mission);
        if wish.effort.is_none() {
            wish.effort =
                vapor_core::choice::saved_level(choices, wish.family).filter(|e| e.is_step());
        }
        wish
    }

    /// Runs one turn of the manager, and returns what came of it.
    fn think(&self, mission: &str, turn: u64, stop: &AtomicBool, clock: Clock) -> Option<Outcome> {
        let stopped = || stop.load(Ordering::Relaxed);
        let managed = self.db().and_then(|db| db.managed_mission(mission));
        let managed = match managed {
            Ok(managed) => managed?,
            Err(why) => return Some(Outcome::Failed(why)),
        };
        if managed.mission.status != Status::Active
            || stopped()
            || super::unbound(&self.state, &managed.mission.folder).is_err()
        {
            return None;
        }
        let mut known = self.know(managed, clock)?;
        let turn = known.manager.turn.clone().filter(|t| t.id == turn)?;
        let dir = folder_of(&self.state).join("turns");
        let dir = dir.join(format!("{mission}-{}", turn.id));
        let call = self.ready(&mut known, &turn, &dir, clock, stop);
        let outcome = call.map(|call| {
            let call = call?;
            super::unbound(&self.state, &known.managed.mission.folder).ok()?;
            // [missions.stop] Waiting for the writer can take the rest of
            // the mission's time. This check applies only before launch.
            let now = self.hands.now();
            if stopped()
                || known.manager.expired(now)
                || known
                    .managed
                    .mission
                    .auto_stop
                    .is_some_and(|p| p.expired(now))
            {
                return None;
            }
            let client = call.provider;
            let ran = {
                let _manager = crate::home::usage::manager_agent(&self.state, &turn.login);
                call.run(Duration::from_secs(vapor_core::missions::TURN), &stopped)
            };
            let when = (mission, turn.id, clock.now);
            crate::home::used::add_turn(&self.state, when, client, ran.used.as_deref());
            ran.outcome
        });
        let _ = std::fs::remove_dir_all(&dir);
        match outcome {
            Ok(outcome) => outcome,
            Err(why) => Some(Outcome::Failed(why)),
        }
    }

    /// Writes down what a turn has to know, and gets a client ready to read it.
    fn ready(
        &self,
        known: &mut Known,
        turn: &Turn,
        dir: &Path,
        clock: Clock,
        stop: &AtomicBool,
    ) -> Result<Option<Call>, String> {
        let db = self.db()?;
        self.state.mission_memory().refresh_checks(
            &self.state,
            &db,
            &mut known.managed.mission,
            clock.now,
        );
        // [missions.turn] Only a successful begin stores this import. A
        // concurrent edit invalidates the whole turn, including its history.
        if !known.manager.history_loaded {
            let mission = &known.managed.mission;
            if known.manager.decisions.is_empty() && turn.read > 1 {
                let prior = db.mission_prior_answers(&mission.id, turn.read)?;
                known.manager.decisions = prior
                    .iter()
                    .filter_map(|(q, answer)| {
                        vapor_core::missions::recovery::Decision::restore(
                            mission,
                            &q.key,
                            &q.question,
                            &q.choices,
                            answer,
                        )
                    })
                    .collect();
            }
            known.manager.history_loaded = true;
        }
        let (mission, manager) = (&known.managed.mission, &known.manager);
        let home = self.state.effective_home_dir();

        let folder = Path::new(&mission.folder);
        let tasks: Vec<_> = manager
            .workers
            .iter()
            .filter_map(|w| Some((w, self.state.get_task(w.session.as_ref()?)?)))
            .filter(|(_, task)| !task.uses_connection())
            .collect();
        let place =
            |(worker, task): &(&Worker, TaskRecord)| (worker.name.clone(), task.cwd.clone());
        let places: BTreeMap<_, _> = tasks.iter().map(place).collect();
        let tasks: Vec<_> = tasks.into_iter().map(|(_, task)| task).collect();
        let ours = git::repository(folder);
        let shown = crate::home::read(&self.state);
        let near = |session: &Session| {
            // Home omits the login on private sessions. Only the source task
            // can authorize sharing the title and summary with a manager.
            if self
                .state
                .with_approval_task(&session.id, TaskRecord::uses_connection)
                != Some(false)
            {
                return false;
            }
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
                expires: question.expires,
            })
            .collect();
        let facts = Facts {
            mission,
            manager,
            receipts: &repairs::receipts(&db, mission, manager),
            seen: &known.seen,
            log: &db.mission_turn_log(&known.managed, turn.read, LOG)?,
            open: &open,
            chapters: &crate::home::sessions::chapters_of(&self.state, &tasks),
            repository: &git::describe(folder, &places),
            places: &places,
            work: &shown.work,
            missions: &shown.missions,
            sessions: &shown.sessions.into_iter().filter(near).collect::<Vec<_>>(),
            models: &shown.models,
            logins: &shown.usage.logins,
            now: clock.now,
            clock: local_time,
        };
        let failed = |e: std::io::Error| format!("Vapor couldn't write the turn's folder: {e}");
        vapor_os::private_file::create_dir(dir, true).map_err(failed)?;
        let prompt = facts.write(dir).map_err(failed)?;
        let shape = facts.shape();
        let copies = places
            .values()
            .map(Path::new)
            .filter(|place| *place != folder && git::can_read(folder, place));
        let folders: Vec<_> = std::iter::once(folder).chain(copies).collect();
        let wish = self.wish(mission, &shown.choices);
        let repairs = if turn.repair { manager.repairs } else { 0 };
        let available = |now| {
            let login = self.hands.logins().into_iter().find(|l| l.id == turn.login);
            login.filter(|l| {
                crate::trail::local_ready(l, self.state.host_id(), now)
                    && model_cache::room(l, turn.model, now) == vapor_proto::home::Room::Ready
            })
        };
        let Some(login) = available(self.hands.now()) else {
            return Ok(None);
        };
        let offer = model_cache::offer(&home, &turn.login, turn.model);
        let offer = offer.ok_or_else(|| format!("This login has no {}.", turn.model.name()))?;
        let start = if manager.wake.judging {
            Started::new(
                turn.model,
                Some(manager.plan.judge_effort.unwrap_or(Effort::Low)),
            )
        } else {
            manager_start(&wish, shown.choices.quality, &offer, repairs)
        };
        // Preparation can probe the client. Check permission before those probes,
        // without charging the turn or holding a writer while they run.
        let current = || Clock {
            now: self.hands.now(),
            ..clock
        };
        if super::unbound(&self.state, &mission.folder).is_err()
            || db
                .mission_record(&mission.id)?
                .is_none_or(|m| m.revision != mission.revision)
            || known.view(current()).begin(turn.id).is_none()
            || stop.load(Ordering::Relaxed)
        {
            return Ok(None);
        }
        let call = self.hands.client(&Job {
            login: &login,
            model: &offer.args(&start),
            dir,
            folders: &folders,
            prompt: &prompt,
            shape: &shape,
            home: &home,
        });
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // [missions.turn] Another turn can use the login during preparation.
        // Charge even a preparation error only if the same turn may start.
        // The store compares the prompt's revision, including a pause followed
        // by a resume between two looks.
        known.seen.room = self.hands.room(manager, repairs, self.hands.now());
        known.seen.turn = turn_of(&lock(&self.turns), &mission.id);
        if !available(self.hands.now()).is_some_and(|current| {
            current.provider == login.provider && current.config_dir == login.config_dir
        }) || super::unbound(&self.state, &mission.folder).is_err()
        {
            return Ok(None);
        }
        let clock = current();
        let Some(step) = known.view(clock).begin(turn.id) else {
            return Ok(None);
        };
        if stop.load(Ordering::Relaxed) || !self.store(known, step, clock)? {
            return Ok(None);
        }
        call.map(Some)
    }

    // ---- What came of it ----

    pub(super) fn hear(&self, news: News, clock: Clock) {
        match news {
            News::Nothing | News::Again => {}
            News::Sampled {
                mission,
                revision,
                key,
                samples,
            } => {
                self.changes(&mission, clock, false, |view| {
                    super::unbound(&self.state, &view.mission.folder).ok()?;
                    view.sampled(revision, &key, &samples)
                });
            }
            News::Observed {
                mission,
                revision,
                run,
                result,
            } => {
                self.changes(&mission, clock, false, |view| {
                    view.observed(revision, &run, &result)
                });
            }
            News::Pane { mission, key, pane } => {
                self.changes(&mission, clock, false, |view| {
                    let mut step = view.opened(&key, pane.clone())?;
                    // The list and the next turn should see the effort the worker
                    // got, even if its instructions left the level open.
                    if let Some(worker) = step.manager.workers.iter_mut().find(|w| w.key == key)
                        && let Some(id) = worker.session.as_deref()
                        && let Some(task) = self.state.get_task(id)
                        && let Some(start) = Started::of(&task)
                    {
                        if worker.weaker.is_none() {
                            let choices = models::choices(&self.state);
                            let wish = self.wish(view.mission, &choices);
                            if let Some(why) =
                                weaker_notice(&wish, choices.quality, &start, &view.mission.models)
                            {
                                let line = format!("{} {why}", worker.name);
                                step.manager.chat.weaker.get_or_insert_with(|| line.clone());
                                worker.weaker = Some(line);
                            }
                        }
                        worker.model = start.family;
                        worker.effort = start.effort;
                    }
                    Some(step)
                });
            }
            News::Thought {
                mission,
                turn,
                outcome,
            } => {
                if let Some(outcome) = outcome {
                    if outcome == Outcome::Limit {
                        self.limit(&mission, turn);
                    }
                    let claims_done = matches!(&outcome, Outcome::Answer(answer, _) if answer.done);
                    let saved = self.changes(&mission, clock, claims_done, |view| {
                        checked(view, turn, outcome.clone())
                    });
                    if !saved {
                        // A rejected step rolls back every action. Count the
                        // attempt without reusing anything from that answer.
                        // ended checks that this is still the same turn.
                        self.changes(&mission, clock, false, |view| {
                            let why = "Vapor couldn't save the manager's turn.";
                            view.ended(turn, Outcome::Failed(why.into()))
                        });
                    }
                }
                // If the record still has it, the next look takes it out and starts another.
                lock(&self.turns).retain(|r| r.mission != mission || r.turn != turn);
            }
        }
    }

    fn limit(&self, mission: &str, turn: u64) {
        let managed = self.db().and_then(|db| db.managed_mission(mission));
        let manager = managed
            .ok()
            .flatten()
            .and_then(|m| Manager::decode(&m.manager).ok());
        let its = manager.and_then(|manager| manager.turn);
        if let Some(turn) = its.filter(|its| its.id == turn) {
            self.hands.empty(&turn.login, turn.model);
        }
    }

    /// Stops every turn. Nothing of them has happened, so the next daemon runs them again.
    pub(super) fn stop(&self) {
        for running in lock(&self.turns).iter() {
            running.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Removes the worktrees of workers that ended, once all they made is merged.
    fn tidy(&self, now: Secs) {
        let Ok(db) = self.db() else { return };
        for kept in git::kept(&folder_of(&self.state)) {
            // No worker starts in a worktree while it goes away.
            let _copying = lock(&self.copying);
            let managed = db.managed_mission(&kept.mission);
            let Ok(Some(managed)) = managed else { continue };
            let Ok(manager) = Manager::decode(&managed.manager) else {
                continue;
            };
            let worker = manager.workers.iter().find(|w| w.name == kept.worker);
            let needed = |w: &Worker| !matches!(w.stage, Stage::Ended { closing: false, .. });
            let inside = |task: &TaskRecord| {
                let over = matches!(task.state, TaskState::Exited | TaskState::Failed);
                !over && Path::new(&task.cwd).starts_with(&kept.at)
            };
            if worker.is_some_and(needed) || self.state.count_tasks(inside) > 0 {
                continue;
            }
            let known = worker.and_then(|w| w.session.as_deref());
            let task = match worker {
                Some(_) => known.and_then(|id| self.state.get_task(id)),
                None => self.retired_worker(&managed.mission, manager.hired, &kept),
            };
            let session = known.or_else(|| task.as_ref().map(|t| t.id.as_str()));
            let source = task.as_ref().and_then(|t| self.merge_source(&db, t));
            let folder = Path::new(&managed.mission.folder);
            let result = source
                .as_ref()
                .ok_or(git::Keep::Unverified)
                .and_then(|source| {
                    git::tidy_if_idle(folder, &kept, source, || self.copy_is_idle(&kept.at))
                });
            let Err(why) = result else { continue };
            let mut key = format!("kept/{}/{}", kept.worker, session.unwrap_or_default());
            let reason = match (why, source) {
                (git::Keep::Ignored(path), _) => {
                    // The same worker may already have a note about an unmerged branch.
                    key.push_str(&format!("/ignored/{path}"));
                    format!("Git ignores {path:?}. It may contain work you need.")
                }
                (_, None) => "Vapor couldn't verify the worker's landing.".into(),
                (_, Some(git::Merge::Local)) => {
                    "Vapor couldn't verify a clean worktree and a local merge into the mission branch.".into()
                }
                (_, Some(git::Merge::GitHub(_))) => {
                    "Git couldn't confirm a clean, unlocked worktree at the commit GitHub merged.".into()
                }
            };
            let entry = NewEntry {
                author: Author::Vapor,
                kind: EntryKind::Note,
                text: format!(
                    "Vapor kept the worktree and branch for {}. {reason} The worktree is at {:?}.",
                    kept.worker, kept.at
                ),
                session: session.map(str::to_owned),
                key: Some(key),
            };
            let _ = db.add_to_mission(&kept.mission, &entry, now);
        }
    }

    /// A session can enter the checkout through a link. Resolve its folder
    /// outside the task table lock, and leave the copy alone on a failed read.
    fn copy_is_idle(&self, at: &Path) -> bool {
        let Ok(root) = at.canonicalize() else {
            return false;
        };
        let active = self.state.with_tasks(|tasks| {
            tasks
                .records()
                .filter(|t| !matches!(t.state, TaskState::Exited | TaskState::Failed))
                .map(|t| PathBuf::from(&t.cwd))
                .collect::<HashSet<_>>()
        });
        active.is_some_and(|folders| {
            folders.iter().all(|folder| {
                folder.is_absolute()
                    && !folder.starts_with(at)
                    && folder.canonicalize().is_ok_and(|p| !p.starts_with(&root))
            })
        })
    }

    /// The manager forgets older ended workers. Recover the original session
    /// only when one local record identifies this worker and its exact copy.
    fn retired_worker(
        &self,
        mission: &MissionRecord,
        hired: u32,
        kept: &git::Kept,
    ) -> Option<TaskRecord> {
        use vapor_proto::missions::{FACET, facet_in, short_name};

        let n = kept.worker.strip_prefix('w')?.parse::<u32>().ok()?;
        if n == 0 || n > hired || kept.worker != format!("w{n}") {
            return None;
        }
        let task = self.state.with_tasks(|tasks| {
            // A worker can have another session after a retry. Never pick
            // one of several possible landing histories.
            let mut records = tasks
                .records()
                .filter(|t| short_name(&mission.id, &t.id) == Some(kept.worker.as_str()));
            let task = records.next()?;
            (records.next().is_none()
                && task.id == format!("{}-{}", mission.id, kept.worker)
                && task.host_id.as_ref() == Some(self.state.host_id())
                && matches!(task.state, TaskState::Exited | TaskState::Failed)
                && task.facets.get(FACET)
                    == Some(&facet_in(&mission.id, Role::Worker, Some(&mission.folder))))
            .then(|| task.clone())
        })??;
        let at = Path::new(&task.cwd);
        // The main checkout and every worker share a repository. Resolve
        // the nearest .git as well, so a link or ".." cannot name a sibling.
        let root = kept.at.canonicalize().ok()?;
        (at.starts_with(&kept.at)
            && git::dot_git(at).ok()?? == root.join(".git")
            && git::can_read(Path::new(&mission.folder), at))
        .then_some(task)
    }

    /// An unreadable landing must never look like a session without one.
    fn merge_source(&self, db: &VaporStore, task: &TaskRecord) -> Option<git::Merge> {
        if !task.facets.contains_key(vapor_proto::LANDING_FACET) {
            return Some(git::Merge::Local);
        }
        let landing = task.landing()?;
        let host = &self.state.host_id().0;
        let row = db.landing_for_pr(host, &landing.repo, landing.pr).ok()??;
        crate::landing::merged_head(&row, &task.id, &landing).map(git::Merge::GitHub)
    }
}

/// Only the level travels to the manager. It never asks for helpers or an open turn.
fn manager_start(
    wish: &Started,
    quality: Quality,
    offer: &model_cache::Offer,
    repairs: u32,
) -> Started {
    let family = offer.family;
    let effort = if repairs >= 2 {
        Some(Effort::Max)
    } else {
        vapor_core::strength::counterpart(wish, family.client(), quality, |model| {
            (model == family).then(|| offer.efforts.clone())
        })
        .and_then(|choice| choice.runs.effort)
    };
    Started::new(family, effort)
}

/// The turn of a mission that runs, or waits to run.
fn turn_of(turns: &[Running], mission: &str) -> Option<u64> {
    let its = turns.iter().find(|running| running.mission == mission)?;
    Some(its.turn)
}

/// A step as the store takes it.
pub(crate) fn stored(mission: &MissionRecord, step: Step) -> MissionStep {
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
        notices: step.notices.into_iter().map(new_notice).collect(),
        clear_notices: step.clear_notices,
        limit: step.limit,
        auto_stop: step.auto_stop,
    }
}

fn new_question(question: Question) -> NewQuestion {
    NewQuestion {
        key: question.key,
        question: question.question,
        choices: question.choices,
        expires: question.expires,
    }
}

fn new_notice(notice: Notice) -> NewNotice {
    NewNotice {
        key: notice.key,
        title: notice.title,
        body: notice.body,
        failed: notice.failed,
        choices: notice.choices,
    }
}

/// Check the questions that will actually reach the store, after withdrawals
/// and cleanup. Give the manager a reason it can fix on its next turn.
fn checked(view: View<'_>, turn: u64, outcome: Outcome) -> Option<Step> {
    let step = view.ended(turn, outcome)?;
    for question in &step.asks {
        if let Err(why) = new_question(question.clone()).check() {
            let why = format!("The question {} can't be asked: {why}", question.key);
            return view.ended(turn, Outcome::Failed(why));
        }
    }
    Some(step)
}

/// Rex reopens a session in its saved directory. A fresh checkout can
/// still lack that directory, for example when Git didn't track it.
fn missing_folder(previous: Option<&TaskRecord>, folder: &Path) -> Option<Pane> {
    let cwd = previous.map_or(folder, |task| Path::new(&task.cwd));
    (!cwd.is_dir()).then(|| Pane::Stuck(format!("There is no folder {cwd:?}.")))
}

fn real(folder: &str) -> PathBuf {
    Path::new(folder)
        .canonicalize()
        .unwrap_or_else(|_| folder.into())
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

#[cfg(test)]
#[path = "desk_tests.rs"]
mod tests;
