// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Whole missions, with stand-ins for Rex, the logins, and the clients. The database, the
//! daemon's records, and the programs that the clients are, are real. The clock moves by hand.

use super::*;

#[path = "desk_repairs_tests.rs"]
mod repair_routing;
use crate::home::actions::lost_pane;
use crate::missions::bench::{git, task};
use crate::missions::closed_to;
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::process::Command;
use std::sync::mpsc;
use tokio::runtime::Runtime;
use vapor_core::missions::Login;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Family, MissionAct, MissionState, ModelRow};
use vapor_proto::missions::{Act, Author, EntryKind, FACET, facet};
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, FIRST_LOGIN, LOST_FACET,
    NATIVE_SESSION_FACET, ProviderKind, QuotaWindow, SessionId, UsageSnapshot,
};
use vapor_providers::connections::{Edit as ConnectionEdit, edit as edit_connections};
use vapor_providers::rex_recovery::{Checkpoint, Options, eligible};
use vapor_store::missions::NewMission;
use vapor_telemetry::time::rfc3339;

const T0: Secs = 1_800_000_000;
const DAY: Secs = 24 * 60 * 60;

#[path = "desk_scaling_tests.rs"]
mod extra_work;

/// What the stand-ins have done, and what they do next.
#[derive(Default)]
struct World {
    spare: Option<vapor_proto::home::Usage>,
    meter: Option<UsageSnapshot>,
    /// The key of every pane that Rex opened, the oldest first.
    panes: Vec<String>,
    /// The sessions whose client runs.
    running: HashSet<String>,
    /// What each session was given, in order.
    said: Vec<(String, String)>,
    /// Rex takes the next request, and its pane never opens.
    stuck: bool,
    /// No login has room for a new session.
    used_up: bool,
    /// The program of a new session is checked first, as the daemon does.
    checks_program: bool,
    /// The logins, and when an empty one resets.
    logins: Vec<(&'static str, Option<Secs>)>,
    /// A change since the last choice of login.
    readiness: Option<AccountReadiness>,
    /// The login of every turn whose command Vapor tried to prepare.
    turns: Vec<String>,
    /// Simulate a deadline crossing while the manager client is prepared.
    prepare_seconds: Secs,
    during_prepare: Option<Box<dyn FnOnce() -> Result<(), String> + Send>>,
    manager_args: Vec<String>,
    models: Vec<ModelRow>,
    refused: Vec<(AccountId, Family)>,
    /// The sessions whose pane Vapor cleared.
    cleared: Vec<String>,
    /// The folders that the newest turn may read.
    open: Vec<PathBuf>,
    /// A real login, whose own client takes every turn that comes.
    real: Option<AccountRecord>,
    /// What the client of each coming turn does, as a shell script. After the last one, every
    /// client says that all is well.
    clients: VecDeque<String>,
}

struct Stand {
    state: DaemonState,
    tokio: Arc<Runtime>,
    world: Arc<Mutex<World>>,
    /// Hears of every client of a turn that starts.
    begins: mpsc::Sender<()>,
    now: Arc<Mutex<Secs>>,
}

impl Stand {
    fn world(&self) -> MutexGuard<'_, World> {
        lock(&self.world)
    }

    fn change(&self, session: &str, change: impl FnOnce(&mut TaskRecord)) {
        let now = *lock(&self.now);
        self.tokio.block_on(self.state.change_session(session, |t| {
            t.updated_at_secs = now;
            change(t);
        }));
    }

    /// A pane opens under `key`, and the client in it starts to work.
    fn pane(&self, key: &str, session: &str) {
        let mut world = self.world();
        if std::mem::take(&mut world.stuck) {
            return;
        }
        assert!(
            !world.panes.iter().any(|k| k == key),
            "{key} opened two panes"
        );
        assert!(
            world.running.insert(session.into()),
            "two clients run in {session}"
        );
        world.panes.push(key.into());
        drop(world);
        self.change(session, |task| task.state = TaskState::Working);
    }
}

fn login(id: &str) -> Login {
    Login {
        id: AccountId(id.into()),
        client: match id.starts_with("codex") {
            true => Client::Codex,
            false => Client::Claude,
        },
    }
}

impl Hands for Stand {
    fn now(&self) -> Secs {
        *lock(&self.now)
    }
    fn poll_run(&self, repo: &str, run: u64) -> vapor_core::monitors::GithubRunObservation {
        assert_eq!((repo, run), ("sample/project", 42));
        vapor_core::monitors::GithubRunObservation::Poll {
            status: "completed".into(),
            conclusion: Some("success".into()),
        }
    }
    fn rex(&self) -> bool {
        true
    }

    fn spare_usage(&self) -> Option<vapor_proto::home::Usage> {
        self.world().spare.clone()
    }

    fn logins(&self) -> Vec<AccountRecord> {
        let world = self.world();
        let record = |(id, _): &(&str, _)| AccountRecord {
            facets: Default::default(),
            id: AccountId((*id).into()),
            label: (*id).into(),
            provider: match login(id).client {
                Client::Codex => ProviderKind::Codex,
                _ => ProviderKind::Claude,
            },
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: world.readiness.clone().unwrap_or(AccountReadiness::Ready),
            usage: world.meter.clone(),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        };
        let known = world.logins.iter().map(record);
        known.chain(world.real.clone()).collect()
    }

    fn worker_models(&self, _: &[Family]) -> Vec<ModelRow> {
        self.world().models.clone()
    }

    fn room(&self, manager: &Manager, _: u32, now: Secs) -> Room {
        let mut world = self.world();
        if let Some(real) = &world.real {
            let client = Client::subscription(real.provider);
            let id = real.id.clone();
            return Room::Free(Login { id, client });
        }
        for (_, until) in &mut world.logins {
            *until = until.filter(|at| *at > now);
        }
        let avoid = manager.avoid();
        let free = |fresh: bool| {
            let fits = |id: &str| avoid.iter().any(|a| a.0 == id) != fresh;
            let mut logins = world.logins.iter();
            let free = logins.find(|(id, until)| until.is_none() && fits(id));
            free.map(|(id, _)| Room::Free(login(id)))
        };
        let until = world.logins.iter().filter_map(|(_, until)| *until).min();
        free(true)
            .or_else(|| free(false))
            .unwrap_or(Room::Empty { until })
    }

    fn empty(&self, login: &AccountId, model: Family) {
        let until = *lock(&self.now) + 5 * 60 * 60;
        let mut world = self.world();
        world.refused.push((login.clone(), model));
        let mut logins = world.logins.iter_mut();
        logins.find(|(id, _)| *id == login.0).unwrap().1 = Some(until);
    }

    fn begin(&self, new: NewSession, pass: Option<crate::missions::Spare>) -> Result<String, No> {
        let id = new.key;
        if self.world().checks_program {
            let program = crate::rex_client::session_program(&self.state);
            let program = self.tokio.block_on(program);
            program.map_err(|why| No::new(Refusal::Failed, why))?;
        }
        if self.world().used_up {
            return Err(No::new(Refusal::UsedUp, "No login has room for Opus."));
        }
        if self.state.get_task(&id).is_none() {
            let (mission, role) = new.mission.unwrap();
            let mut task = task(&id);
            if let Some(pass) = pass {
                pass.pin(&mut task);
            }
            task.host_id = Some(self.state.host_id().clone());
            task.cwd = new.folder;
            task.state = TaskState::Launching;
            task.facets.insert(
                FACET.into(),
                vapor_proto::missions::facet_in(&mission, role, new.mission_folder.as_deref()),
            );
            let mut started = Started::new(new.family, new.effort);
            started.ultra = started.ultra.or(new.ultra.then_some(true));
            task.facets.insert(Started::FACET.into(), json!(started));
            if let Some(login) = new.login {
                task.facets.insert(FIRST_LOGIN.into(), login.into());
            }
            if new.family.client() != Client::OpenCode {
                // Its conversation, with the login that has it.
                let number = self.world().said.len();
                let conversation = format!("00000000-0000-4000-8000-{number:012x}");
                let conversation = json!({"id": conversation, "account_id": "claude:a"});
                task.facets
                    .insert(NATIVE_SESSION_FACET.into(), conversation);
            }
            self.tokio.block_on(self.state.add_session(task)).unwrap();
            self.world().said.push((id.clone(), new.prompt));
            self.pane(&id, &id);
        }
        Ok(id)
    }

    fn begin_chat(&self, mission: &str, key: &str) -> Result<String, No> {
        self.begin(chat(mission, key), None)
    }

    fn reopen(&self, session: &str, key: &str, prompt: Option<String>) -> Result<String, No> {
        let task = self.state.get_task(session).unwrap();
        if ended(&task).is_some() {
            let home = self.state.effective_home_dir();
            if !mission_receipts::allow(&home, session, key).unwrap() {
                return Err(No::new(Refusal::Failed, "This session is still closing."));
            }
            self.change(session, |task| {
                task.facets.remove("vapor.ended");
                task.state = TaskState::Launching;
            });
            let said = prompt.unwrap_or_default();
            self.world().said.push((session.into(), said));
            self.pane(key, session);
        }
        Ok(session.into())
    }

    fn settle(&self, session: &str) -> Settled {
        if self.world().running.contains(session) {
            return Settled::Started(session.into());
        }
        mission_receipts::fence(&self.state.effective_home_dir(), session);
        self.change(session, |task| task.state = TaskState::Failed);
        Settled::Never
    }

    fn close(&self, session: &str) -> Result<(), No> {
        self.world().running.remove(session);
        self.change(session, closed);
        Ok(())
    }

    fn left(&self, session: &str) -> Option<String> {
        let task = self.state.get_task(session)?;
        lost_pane(&task).map(str::to_owned)
    }

    fn clear(&self, session: &str) {
        self.world().cleared.push(session.into());
    }

    fn say(&self, session: &str, _: &str, text: &str) -> Result<(), String> {
        self.world().said.push((session.into(), text.into()));
        Ok(())
    }

    fn client(&self, job: &Job<'_>) -> Result<Call, String> {
        assert!(job.dir.join("brief.md").is_file(), "it has nothing to read");
        let change = self.world().during_prepare.take();
        let prepared = change.map_or(Ok(()), |change| change());
        let mut world = self.world();
        world.turns.push(job.login.id.0.clone());
        *lock(&self.now) += world.prepare_seconds;
        prepared?;
        world.manager_args = job.model.to_vec();
        world.open = job.folders.iter().map(|at| at.to_path_buf()).collect();
        if world.real.is_some() {
            return job.call();
        }
        let next = world.clients.pop_front();
        let next = next.unwrap_or_else(|| {
            let day = *lock(&self.now) + DAY;
            says("All is well.", day, json!([]))
        });
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &next]).current_dir(job.dir);
        let _ = self.begins.send(());
        Ok(Call {
            command,
            input: job.prompt.into(),
            provider: ProviderKind::Claude,
            forget: None,
        })
    }
}

fn closed(task: &mut TaskRecord) {
    task.state = TaskState::Exited;
    task.facets.insert("vapor.ended".into(), json!("closed"));
}

fn chat(mission: &str, key: &str) -> NewSession {
    NewSession {
        openrouter_model: None,
        key: key.into(),
        prompt: "Hello.".into(),
        title: None,
        family: Family::Opus,
        effort: None,
        ultra: false,
        folder: "/".into(),
        mission_folder: None,
        login: None,
        mission: Some((mission.into(), Role::Chat)),
    }
}

/// A client that ends its turn with these words.
fn ends_with(answer: &Value) -> String {
    let frame = json!({"type": "result", "subtype": "success", "result": answer});
    format!("cat <<'END'\n{frame}\nEND")
}

/// A client at its limit. It says so in the place of its answer, and calls that an error.
fn at_its_limit() -> String {
    ends_with(&json!("You've hit your weekly limit · resets 5pm")).replace(
        "\"type\":\"result\"",
        "\"type\":\"result\",\"is_error\":true",
    )
}

/// A client whose answer fits.
fn says(status: &str, next: Secs, actions: Value) -> String {
    let answer = json!({"status": status, "next_check": rfc3339(next), "actions": actions});
    ends_with(&answer.to_string().into())
}

fn hire() -> Value {
    let brief = "Fix the upload test.";
    json!([{"do": "start", "client": "claude", "model": "opus", "brief": brief}])
}

/// A daemon on the database in this folder.
fn daemon(home: &Path) -> DaemonState {
    let pool = Some(home.join("pool.json"));
    let state = DaemonState::load_or_new(Default::default(), pool, None).unwrap();
    let state = state.with_home_dir(home.into());
    state.mission_memory().set_extra_slots(64);
    state
}

struct Bed {
    home: tempfile::TempDir,
    desk: Desk,
    stand: Arc<Stand>,
    begun: mpsc::Receiver<()>,
}

impl Bed {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let state = daemon(home.path());
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (begins, begun) = mpsc::channel();
        let world = World {
            logins: vec![("claude:a", None), ("claude:b", None)],
            ..World::default()
        };
        let stand = Arc::new(Stand {
            state: state.clone(),
            tokio: Arc::new(tokio),
            world: Arc::new(Mutex::new(world)),
            begins,
            now: Arc::new(Mutex::new(T0)),
        });
        Self {
            desk: Desk::new(state, stand.clone()),
            stand,
            begun,
            home,
        }
    }

    /// The daemon stops, and another one opens the same database.
    fn restart(&mut self) {
        self.desk.stop();
        let state = daemon(self.home.path());
        let (begins, begun) = mpsc::channel();
        let stand = Arc::new(Stand {
            state: state.clone(),
            tokio: self.stand.tokio.clone(),
            world: self.stand.world.clone(),
            begins,
            now: self.stand.now.clone(),
        });
        self.desk = Desk::new(state, stand.clone());
        (self.stand, self.begun) = (stand, begun);
    }

    fn db(&self) -> VaporStore {
        self.desk.db().unwrap()
    }

    fn now(&self) -> Secs {
        *lock(&self.stand.now)
    }

    fn clock(&self) -> Clock {
        Clock {
            now: self.now(),
            awake: Duration::from_secs(self.now()),
        }
    }

    /// The person starts a mission, and its chat has nothing to add to the brief.
    fn start(&self, title: &str) -> String {
        self.start_with(title, format!("{title}: keep it right."))
    }

    fn start_with(&self, title: &str, brief: String) -> String {
        let folder = self.home.path().join("work");
        std::fs::create_dir_all(&folder).unwrap();
        let new = NewMission {
            key: title.into(),
            title: title.into(),
            brief,
            folder: folder.to_string_lossy().into(),
            by: Author::Person,
            auto_stop: None,
        };
        let id = self.db().create_mission(&new, self.now()).unwrap().0.id;
        let chat = chat(&id, &format!("{id}-chat"));
        let chat = self.stand.begin(chat, None).unwrap();
        self.stand
            .change(&chat, |task| task.state = TaskState::Idle);
        id
    }

    fn mission(&self, id: &str) -> (MissionRecord, Manager) {
        let managed = self.db().managed_mission(id).unwrap().unwrap();
        (managed.mission, Manager::read(&managed.manager, 0).0)
    }

    fn worker(&self, id: &str) -> Worker {
        self.mission(id).1.workers.pop().expect("a worker")
    }

    fn log(&self, id: &str, kind: EntryKind) -> Vec<String> {
        let log = self.db().mission_log(id, 1000).unwrap().into_iter();
        log.filter(|e| e.kind == kind).map(|e| e.text).collect()
    }

    /// The next clients do this, in this order.
    fn clients(&self, next: impl IntoIterator<Item = String>) {
        self.stand.world().clients.extend(next);
    }

    fn turns(&self) -> Vec<String> {
        self.stand.world().turns.clone()
    }

    /// Every pane that opened for work.
    fn panes(&self) -> Vec<String> {
        let world = self.stand.world();
        let work = world.panes.iter().filter(|key| !key.contains("-chat"));
        work.cloned().collect()
    }

    /// Does everything that there is to do at this moment, as the daemon does.
    fn run(&self) {
        let mut done = HashSet::new();
        let mut changes = self.desk.state.home_signal().subscribe();
        loop {
            changes.mark_unchanged();
            let mut tasks = self.desk.look(self.clock()).unwrap();
            tasks.retain(|task| done.insert(task.key()));
            // Like keep(), look again after a change even without a task.
            // A later mission can free a folder that an earlier one needs.
            if tasks.is_empty() && !changes.has_changed().unwrap() {
                break;
            }
            for task in tasks {
                let news = self.desk.carry_out(&task, self.clock());
                self.desk.hear(news, self.clock());
            }
        }
        for managed in self.db().managed_missions().unwrap() {
            let next = managed.mission.check_at.is_some_and(|at| at > self.now());
            let active = managed.mission.status == Status::Active;
            assert!(next || !active, "{} stands still", managed.mission.title);
        }
    }

    fn wait(&self, secs: Secs) {
        *lock(&self.stand.now) += secs;
        self.run();
    }

    /// Stop after the scheduler approves a worker, before it asks Rex.
    fn pending_start(&self) -> Task {
        self.clients([says("w1 has it.", self.now() + DAY, hire())]);
        *lock(&self.stand.now) += 120;
        let turn = self
            .desk
            .look(self.clock())
            .unwrap()
            .into_iter()
            .find(|task| matches!(task, Task::Think { .. }))
            .expect("the manager's turn");
        let answer = self.desk.carry_out(&turn, self.clock());
        self.desk.hear(answer, self.clock());
        self.desk
            .look(self.clock())
            .unwrap()
            .into_iter()
            .find(|task| {
                matches!(
                    task,
                    Task::Do {
                        what: Do::Open { .. },
                        ..
                    }
                )
            })
            .expect("the start")
    }

    /// A mission whose manager started a worker, which is at work.
    fn works(&self, title: &str) -> String {
        let id = self.start(title);
        self.clients([says("w1 has it.", self.now() + DAY, hire())]);
        self.wait(120);
        self.wait(30);
        let worker = self.worker(&id);
        assert_eq!((worker.name.as_str(), &worker.stage), ("w1", &Stage::Open));
        id
    }

    /// The mission used so much today, and nothing before.
    fn uses(&self, id: &str, fuel: u32) {
        let midnight = (self.now() / DAY + 1) * DAY;
        let mut days = [0, 1, 2, 3, 4, 5, 6].map(|ago| (0, midnight + (6 - ago) * DAY));
        days[0].0 = u128::from(fuel) * vapor_core::missions::FUEL;
        let week = vapor_core::missions::Week {
            days,
            at_least: false,
            unsure: false,
            utc_offset: 0,
        };
        self.desk.state.used().set(id, week);
    }

    /// The person's only item, as the screen shows it.
    fn asks(&self) -> Option<vapor_proto::home::Need> {
        let mut needs = crate::home::needs::read(&self.desk.state);
        assert!(needs.len() < 2, "{needs:?}");
        needs.pop()
    }

    /// The person chooses this answer to that item.
    fn chooses(&self, choice: &str) {
        use vapor_store::notifications::{Step, Write};
        let need = self.asks().expect("an item");
        let given = vapor_notify::Given {
            action: "choose".into(),
            value: Some(choice.into()),
            text: None,
        };
        let person = Write {
            host: &self.desk.state.host_id().0,
            request_id: None,
            writer: "user",
            trust: vapor_events::Trust::Internal,
            now: vapor_events::Timestamp::from_millis(self.now() * 1_000),
        };
        let answer = Step::Answer { given, seen: None };
        let done = self.db().notification_step(person, &need.id, &answer);
        done.unwrap().unwrap();
    }

    /// The client of a session stops in the middle of its turn.
    fn crash(&self, session: &str) {
        assert!(self.stand.world().running.remove(session));
        self.stand.change(session, |task| {
            task.state = TaskState::Failed;
            task.headline = "The client stopped with signal 9.".into();
        });
    }

    /// A session ends its turn with an answer.
    fn finish(&self, session: &str, answer: &str) {
        self.writes(session, &[], answer);
        self.stand
            .change(session, |task| task.state = TaskState::Idle);
        self.run();
    }

    /// The conversation of a session that ended its turn, as Claude Code keeps it.
    fn writes(&self, session: &str, before: &[Value], answer: &str) {
        let task = self.stand.state.get_task(session).unwrap();
        let conversation = &task.facets[NATIVE_SESSION_FACET]["id"];
        let folder = vapor_providers::claude::slug_for_cwd(&task.cwd);
        let folder = self.home.path().join(".claude/projects").join(folder);
        std::fs::create_dir_all(&folder).unwrap();
        let at = folder.join(format!("{}.jsonl", conversation.as_str().unwrap()));
        let last = json!({
            "type": "assistant",
            "timestamp": rfc3339(self.now()),
            "message": {
                "id": format!("msg_{}", self.now()),
                "role": "assistant",
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": answer}],
            },
        });
        let rows = before.iter().chain([&last]);
        std::fs::write(at, rows.map(|row| format!("{row}\n")).collect::<String>()).unwrap();
    }

    /// Rex goes away with a session that ran. After that it shows a shell in the session's pane.
    fn lose(&self, session: &str) {
        self.stand.world().running.remove(session);
        self.stand.change(session, |task| {
            task.session_id = Some(SessionId(session.into()));
            task.rex_block = Some(format!("the pane of {session}"));
            task.state = TaskState::Failed;
            task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
        });
    }

    /// The person closes a pane.
    fn close(&self, session: &str) {
        self.stand.world().running.remove(session);
        self.stand.change(session, closed);
    }
}

// ---- The five failures ----

// [missions.recover]
#[test]
fn a_codex_workspace_timeout_preserves_the_unread_assignment_and_explains_the_retry() {
    use vapor_proto::RESUME_FACET;

    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.finish(&worker, "First page.");
    bed.wait(30);
    assert!(bed.stand.world().running.remove(&worker));
    bed.stand
        .change(&worker, |task| task.state = TaskState::Exited);
    bed.run();
    let assignment = "Check the second page.";
    let tell = Act::Tell {
        session: "w1".into(),
        text: assignment.into(),
    };
    crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell).unwrap();
    bed.run();
    assert_eq!(bed.stand.world().said.last().unwrap().1, assignment);
    assert!(bed.worker(&id).say.is_none(), "the wrapper registered");

    for attempt in 1..=2 {
        let session = SessionId(format!("wrapper-{attempt}"));
        let pid = std::process::id();
        bed.stand.change(&worker, |task| {
            task.provider = ProviderKind::Codex;
            task.session_id = Some(session.clone());
            task.pid = Some(pid);
            let mut resume = task.facets[NATIVE_SESSION_FACET].clone();
            resume["prompt"] = json!(assignment);
            task.facets.insert(RESUME_FACET.into(), resume);
        });
        mission_receipts::record_workspace_timeout(bed.home.path(), &session, pid).unwrap();
        bed.desk
            .state
            .hold_tasks()
            .session_ended(&worker, 1, bed.now())
            .unwrap();
        assert!(bed.stand.world().running.remove(&worker));
        bed.run();
        if attempt == 1 {
            let before_retry = bed.panes().len();
            bed.wait(30);
            assert_eq!(bed.stand.world().said.last().unwrap().1, assignment);
            assert_eq!(before_retry, 2, "wait before retrying");
            let retry = bed.worker(&id);
            assert_eq!((retry.failed, retry.retry_at), (1, bed.now()));
            assert!(bed.stand.world().running.contains(&worker));
        }
    }
    assert_eq!(bed.panes().len(), 3);
    assert!(bed.db().mission_questions(&id).unwrap().is_empty());
    let problems = bed.log(&id, EntryKind::Problem);
    let why = problems.last().expect("the manager gets the cause");
    assert!(why.contains("Codex") && why.contains("workspace"), "{why}");
    assert!(!why.contains(assignment));
}

// [missions.recover]
#[test]
fn a_worker_that_crashes_goes_on_with_its_conversation() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.crash(&worker);
    bed.run();
    let first = format!("{id}-w1");
    assert_eq!(bed.panes(), [first.clone(), format!("{first}-2")]);
    let (said_to, said) = bed.stand.world().said.last().unwrap().clone();
    assert_eq!(said_to, worker);
    assert!(said.contains("then carry on"), "{said}");
    assert_eq!(bed.turns().len(), 1, "that needs no manager");

    bed.finish(&worker, "The test passes.");
    bed.clients([says(
        "The upload test is fixed.",
        bed.now() + DAY,
        json!([]),
    )]);
    bed.wait(60);
    assert_eq!(bed.log(&id, EntryKind::Result), ["The test passes."]);
    assert_eq!(bed.mission(&id).0.status_line, "The upload test is fixed.");
}

/// Second look at start-fixes. While an update waits for the daemon's restart, the daemon
/// refuses every start. That says nothing about the worker.
#[test]
fn second_look_a_worker_waits_for_the_daemons_restart_after_an_update() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let program = bed.home.path().join("vapor");
    let install = |version: &str| {
        let script = format!("#!/bin/sh\necho vapor {version}\n");
        vapor_test_support::write_ready_script(&program, &script, 0o755);
    };
    install("0.0.1");
    bed.stand.world().checks_program = true;
    bed.clients([says("w1 has it.", T0 + DAY, hire())]);
    bed.wait(120);
    bed.wait(30);
    let worker = bed.worker(&id);
    assert_eq!(worker.stage, Stage::Queued);
    assert_eq!(worker.failed, 0);
    assert!(!worker.no_usage);
    // The daemon restarts, and the two fit again.
    install(env!("CARGO_PKG_VERSION"));
    bed.wait(60);
    let problems = bed.log(&id, EntryKind::Problem);
    assert_eq!(bed.worker(&id).stage, Stage::Open, "{problems:?}");
}

// [missions.wait] The wrapper is missing, but both logins have room.
#[test]
fn second_look_a_worker_without_a_program_does_not_wait_for_usage() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    bed.stand.world().checks_program = true;
    bed.clients([says("w1 has it.", T0 + DAY, hire())]);
    bed.wait(120);
    bed.wait(30);
    let (mission, manager) = bed.mission(&id);
    let state = vapor_core::missions::shown(&mission, &manager, false, |_| None);
    let problems = bed.log(&id, EntryKind::Problem);
    assert!(
        problems.iter().any(|line| line.contains("vapor update")),
        "{problems:?}"
    );
    assert!(
        !matches!(state, MissionState::WaitingForUsage { .. }),
        "{state:?}"
    );
}

// [missions.recover] [missions.any-client]
#[test]
fn opencode_retries_after_a_crash_and_reports_only_a_successful_exit() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let edit = vapor_proto::missions::Edit {
        models: Some(vec![Family::Local]),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    let hire = json!([{
        "do": "start", "client": "opencode", "model": "local", "brief": "Fix uploads."
    }]);
    bed.clients([says("w1 has it.", T0 + DAY, hire)]);
    bed.wait(120);
    bed.wait(30);
    let worker = bed.worker(&id).session.unwrap();
    bed.stand
        .change(&worker, |task| task.state = TaskState::Idle);
    bed.run();
    bed.wait(60);
    assert!(bed.worker(&id).owes);

    bed.crash(&worker);
    bed.run();
    assert!(bed.log(&id, EntryKind::Result).is_empty());
    assert_eq!(bed.panes().len(), 2);
    assert_eq!(bed.worker(&id).failed, 1);
    // The new client remembers nothing, so it hears what its work is too.
    let again = bed.stand.world().said.last().unwrap().1.clone();
    assert!(again.contains("Fix uploads."), "{again}");
    assert!(again.ends_with("then carry on."), "{again}");

    assert!(bed.stand.world().running.remove(&worker));
    bed.stand
        .change(&worker, |task| task.state = TaskState::Exited);
    bed.run();
    assert!(!bed.worker(&id).owes);
    assert_eq!(bed.worker(&id).failed, 0);
    assert_eq!(bed.log(&id, EntryKind::Result).len(), 1);
}

// [missions.start-once] A restart must keep the choice even if the chat
// has not opened yet. A successful run needs no extra manager turn.
#[test]
fn shepherd_mission_starts_once_at_low_effort_and_keeps_time_over_a_restart() {
    let mut bed = Bed::new();
    let plan = vapor_proto::missions::Shepherd::default();
    let new = NewMission {
        key: "shepherd/one".into(),
        title: "Shepherd".into(),
        brief: "Check this project.".into(),
        folder: bed.home.path().to_string_lossy().into(),
        by: Author::Person,
        auto_stop: None,
    };
    let id = bed
        .db()
        .create_mission_with_schedule(&new, T0, Some(plan))
        .unwrap()
        .0
        .id;
    bed.restart();
    bed.stand.world().models = vec![ready(Family::Sol, Effort::Low)];
    bed.run();
    let first = bed.worker(&id);
    assert!(first.scheduled);
    assert_eq!(first.model, Family::Sol);
    assert_eq!(first.effort, Some(Effort::Low));
    assert_eq!(bed.panes().len(), 1);
    assert!(bed.turns().is_empty());
    let session = first.session.unwrap();
    let start = Started::of(&bed.stand.state.get_task(&session).unwrap()).unwrap();
    assert_eq!(start, Started::new(plan.model, Some(Effort::Low)));
    bed.finish(&session, "No problems.");
    bed.wait(60);
    assert_eq!(bed.log(&id, EntryKind::Result).len(), 1);
    assert!(bed.turns().is_empty());
    bed.restart();
    bed.stand.world().models = vec![ready(Family::Sol, Effort::High)];
    bed.wait(3 * plan.every_secs);
    assert_eq!(bed.mission(&id).1.hired, 2);
    assert_eq!(bed.mission(&id).0.run_at, Some(T0 + 4 * plan.every_secs));
    assert!(
        bed.worker(&id).session.is_none(),
        "wait instead of raising effort"
    );
    bed.stand.world().models = vec![ready(Family::Sol, Effort::Low)];
    bed.wait(60);
    assert_eq!(bed.worker(&id).effort, Some(Effort::Low));
    assert!(bed.worker(&id).session.is_some());
    bed.wait(plan.every_secs);
    assert_eq!(bed.mission(&id).1.hired, 2, "skip while busy");
}

fn bind_project(bed: &Bed, folder: &Path) {
    let home = bed.home.path();
    let connection = serde_json::from_value(json!({
        "id":"team", "source":"codex-api", "payer":"Team",
        "model":"sample", "credential_env":"TEAM_KEY"
    }))
    .unwrap();
    edit_connections(home, ConnectionEdit::Add(connection)).unwrap();
    edit_connections(
        home,
        ConnectionEdit::Bind {
            id: "team".into(),
            path: folder.into(),
        },
    )
    .unwrap();
}

// [missions.wait] [prompt.choice]
#[test]
fn a_binding_after_setup_stops_scheduled_workers_and_queued_manager_turns() {
    queued_work_waits(false);
}

// [missions.wait] [prompt.choice]
#[test]
fn connections_only_stops_scheduled_workers_and_queued_manager_turns() {
    queued_work_waits(true);
}

fn queued_work_waits(machine: bool) {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let folder = bed.home.path().join("work");
    *lock(&bed.stand.now) += 120;
    let pending = bed
        .desk
        .look(bed.clock())
        .unwrap()
        .into_iter()
        .find(|task| matches!(task, Task::Think { .. }))
        .unwrap();
    let new = NewMission {
        key: "shepherd/one".into(),
        title: "Shepherd".into(),
        brief: "Check this project.".into(),
        folder: folder.to_string_lossy().into(),
        by: Author::Person,
        auto_stop: None,
    };
    let scheduled = bed
        .db()
        .create_mission_with_schedule(&new, bed.now(), Some(Default::default()))
        .unwrap()
        .0
        .id;
    bed.stand.world().models = vec![ready(Family::Sol, Effort::Low)];
    if machine {
        bed.desk.state.connections_only_for_test(true);
    } else {
        bind_project(&bed, &folder);
    }
    let news = bed.desk.carry_out(&pending, bed.clock());
    bed.desk.hear(news, bed.clock());
    let tasks = bed.desk.look(bed.clock()).unwrap();
    assert!(!tasks.iter().any(|task| matches!(
        task,
        Task::Think { .. }
            | Task::Do {
                what: Do::Open { .. } | Do::OpenChat { .. } | Do::Type { .. },
                ..
            }
    )));
    assert!(bed.mission(&id).1.began.is_empty());
    assert!(bed.turns().is_empty() && bed.panes().is_empty());
    if machine {
        bed.desk.state.connections_only_for_test(false);
    } else {
        edit_connections(bed.home.path(), ConnectionEdit::Unbind(folder)).unwrap();
    }
    bed.wait(5);
    assert_eq!(bed.turns(), ["claude:a"]);
    assert_eq!(bed.panes(), [format!("{scheduled}-w1")]);
}

// [missions.reads-only]
#[test]
fn connection_sessions_stay_out_of_the_manager_prompt_and_files() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let state = &bed.desk.state;
    for name in ["ordinary", "private", "partial"] {
        let mut row = task(name);
        row.cwd = bed.mission(&id).0.folder;
        row.title = format!("{name} cedar plan");
        row.headline = format!("{name} sparrow result");
        if name == "private" {
            row.facets.insert(vapor_proto::connection::CONNECTION_FACET.into(), json!({
                "id":"team","source":"codex-api","model":"sample","payer":"Team","revision":"one"
            }));
        } else if name == "partial" {
            row.facets
                .insert(vapor_proto::connection::SPACE_FACET.into(), json!("sample"));
        }
        bed.stand.tokio.block_on(state.add_session(row)).unwrap();
    }
    let shown = crate::home::read(state);
    assert!(
        shown
            .sessions
            .iter()
            .any(|s| s.title == "private cedar plan" && s.summary == "private sparrow result")
    );
    *lock(&bed.stand.now) += 120;
    bed.desk.look(bed.clock()).unwrap();
    let managed = bed.db().managed_mission(&id).unwrap().unwrap();
    let mut known = bed.desk.know(managed, bed.clock()).unwrap();
    let turn = known.manager.turn.clone().unwrap();
    let dir = bed.home.path().join("turn");
    let call = bed
        .desk
        .ready(
            &mut known,
            &turn,
            &dir,
            bed.clock(),
            &AtomicBool::new(false),
        )
        .unwrap()
        .unwrap();
    for text in [
        call.input,
        std::fs::read_to_string(dir.join("others.md")).unwrap(),
    ] {
        assert!(text.contains("ordinary cedar plan") && text.contains("ordinary sparrow result"));
        for name in ["private", "partial"] {
            assert!(!text.contains(&format!("{name} cedar plan")));
            assert!(!text.contains(&format!("{name} sparrow result")));
        }
    }
}

#[test]
fn a_manager_uses_the_level_of_the_mission_chat_before_the_default() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    bed.stand.change(&format!("{id}-chat"), |task| {
        let start = Started::new(Family::Opus, Some(Effort::Medium));
        task.facets.insert(Started::FACET.into(), json!(start));
    });
    bed.wait(120);
    let world = bed.stand.world();
    assert_eq!(
        world.manager_args,
        ["--model", "opus", "--effort", "medium"]
    );
}

#[test]
fn a_manager_raises_only_the_level_after_two_repairs() {
    let offer = |family| model_cache::Offer {
        login: AccountId("one".into()),
        family,
        release: String::new(),
        efforts: Effort::ALL.to_vec(),
    };
    for family in [Family::Opus, Family::Astra] {
        let wish = Started::new(family, Some(Effort::Medium));
        for (repairs, want) in [(0, Effort::Medium), (1, Effort::Medium), (2, Effort::Max)] {
            let start = manager_start(&wish, Quality::Best, &offer(family), repairs);
            assert_eq!(start, Started::new(family, Some(want)));
        }
        for (quality, level) in [
            (Quality::Best, Effort::Max),
            (Quality::Balanced, Effort::Medium),
        ] {
            let start = manager_start(&Started::new(family, None), quality, &offer(family), 0);
            assert_eq!(start.effort, Some(level));
        }
    }
    let mut wish = Started::new(Family::Opus, Some(Effort::Low));
    wish.ultra = Some(true);
    let start = manager_start(&wish, Quality::Best, &offer(Family::Astra), 0);
    assert_eq!(start, Started::new(Family::Astra, Some(Effort::Medium)));
    let neon = Started::new(Family::Neon, Some(Effort::Xhigh));
    assert_eq!(
        manager_start(&neon, Quality::Best, &offer(Family::Opus), 0).effort,
        Some(Effort::Max)
    );
}

// [missions.wait] The last readings of all three logins of Claude Code still showed room. Three
// failures would stop the manager for an hour.
#[test]
fn a_mission_goes_on_with_codex_once_every_login_of_claude_code_is_full() {
    let bed = Bed::new();
    let more = [("claude:c", None), ("codex:a", None)];
    bed.stand.world().logins.extend(more);
    let id = bed.start("Uploads");
    let looked = says("Looked at it.", T0 + DAY, json!([]));
    bed.clients([at_its_limit(), at_its_limit(), at_its_limit(), looked]);
    bed.wait(120);
    assert_eq!(bed.turns(), ["claude:a", "claude:b", "claude:c", "codex:a"]);
    let model = bed.stand.world().manager_args[1].clone();
    assert!(model.contains("astra"), "{model}");
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status_line, "Looked at it.");
    assert_eq!((manager.trouble.failed, manager.turn), (0, None));
}

// [missions.stop]
#[test]
fn a_queued_manager_rechecks_until_before_running_the_client() {
    use vapor_proto::missions::{AutoStop, Edit, StopPolicy};
    for delay in [0, 1] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        let edit = Edit {
            auto_stop: Some(AutoStop::when_done(StopPolicy {
                until: Some(bed.now() + 121),
                max_checks: None,
            })),
            ..Edit::default()
        };
        bed.db()
            .edit_mission(&id, &edit, Author::Person, None, bed.now())
            .unwrap();
        *lock(&bed.stand.now) += 120;
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let think = tasks
            .iter()
            .find(|t| matches!(t, Task::Think { .. }))
            .unwrap();
        bed.stand.world().prepare_seconds = delay;
        let news = bed.desk.carry_out(think, bed.clock());
        assert_eq!(bed.turns().len(), 1);
        assert_eq!(bed.now(), T0 + 120 + delay);
        assert_eq!(bed.mission(&id).1.began.len(), usize::from(delay == 0));
        assert_eq!(
            matches!(news, News::Thought { outcome: None, .. }),
            delay == 1
        );
    }
}

// [missions.stop] The person can change the mission while Vapor prepares the command.
#[test]
fn a_queued_manager_rechecks_permission_after_preparing_the_client() {
    use vapor_proto::missions::{AutoStop, Edit, StopPolicy};
    let until = |at| Edit {
        auto_stop: Some(AutoStop::when_done(StopPolicy {
            until: Some(at),
            max_checks: None,
        })),
        ..Edit::default()
    };
    let mut launched = Vec::new();
    for change in [
        Some(MissionAct::Pause),
        Some(MissionAct::Archive),
        Some(MissionAct::Resume),
        None,
    ] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        let db = bed.db();
        db.edit_mission(&id, &until(T0 + DAY), Author::Person, None, bed.now())
            .unwrap();
        *lock(&bed.stand.now) += 120;
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let think = tasks
            .iter()
            .find(|t| matches!(t, Task::Think { .. }))
            .unwrap();
        let now = bed.now();
        let host = bed.desk.state.host_id().0.clone();
        bed.stand.world().during_prepare = Some(Box::new(move || {
            if let Some(act) = change {
                if act == MissionAct::Resume {
                    db.set_mission(&host, &id, MissionAct::Pause, now).unwrap();
                }
                db.set_mission(&host, &id, act, now).unwrap();
            } else {
                db.edit_mission(&id, &until(now + 1), Author::Person, None, now)
                    .unwrap();
            }
            Ok(())
        }));
        bed.stand.world().prepare_seconds = 1;
        let news = bed.desk.carry_out(think, bed.clock());
        assert_eq!(bed.turns().len(), 1);
        if !matches!(news, News::Thought { outcome: None, .. }) {
            launched.push(change);
        }
    }
    assert!(launched.is_empty(), "ran after {launched:?}");
}

// [missions.turn] An authorized preparation failure counts. A revoked login does not.
#[test]
fn a_queued_manager_charges_a_preparation_error_only_with_permission() {
    for revoked in [false, true] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        *lock(&bed.stand.now) += 120;
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let think = tasks
            .iter()
            .find(|t| matches!(t, Task::Think { .. }))
            .unwrap();
        let world = bed.stand.world.clone();
        bed.stand.world().during_prepare = Some(Box::new(move || {
            if revoked {
                lock(&world).readiness = Some(AccountReadiness::SignedOut);
            }
            Err("The client is unavailable.".into())
        }));
        let news = bed.desk.carry_out(think, bed.clock());
        assert_eq!(bed.turns().len(), 1);
        assert_eq!(matches!(news, News::Thought { outcome: None, .. }), revoked);
        bed.desk.hear(news, bed.clock());
        let manager = bed.mission(&id).1;
        assert_eq!(manager.began.len(), usize::from(!revoked));
        assert_eq!(manager.trouble.failed, u32::from(!revoked));
    }
}

#[test]
fn a_queued_manager_chooses_again_without_spending_a_turn() {
    for removed in [false, true] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        *lock(&bed.stand.now) += 120;
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let think = tasks
            .iter()
            .find(|t| matches!(t, Task::Think { .. }))
            .unwrap();
        let queued = bed.mission(&id).1.turn.unwrap();
        assert_eq!(queued.login.0, "claude:a");

        // Another turn used the rest of this login, or the person removed it.
        if removed {
            bed.stand.world().logins.remove(0);
        } else {
            bed.stand.empty(&queued.login, queued.model);
        }
        let news = bed.desk.carry_out(think, bed.clock());
        bed.desk.hear(news, bed.clock());
        assert!(bed.turns().is_empty());
        let manager = bed.mission(&id).1;
        assert!(manager.began.is_empty());
        assert_eq!(manager.started_through, 0);
        assert_eq!(manager.trouble.failed, 0);

        bed.wait(5);
        assert_eq!(bed.turns(), ["claude:b"]);
        let manager = bed.mission(&id).1;
        assert_eq!(manager.began, [bed.now()]);
        assert_eq!(manager.started_through, queued.read);
    }
}

#[test]
fn a_hold_or_sign_out_after_login_selection_stops_the_client() {
    for readiness in [
        AccountReadiness::Held {
            reason: "On hold.".into(),
        },
        AccountReadiness::SignedOut,
    ] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        *lock(&bed.stand.now) += 120;
        let tasks = bed.desk.look(bed.clock()).unwrap();
        bed.stand.world().readiness = Some(readiness);
        let think = tasks
            .iter()
            .find(|t| matches!(t, Task::Think { .. }))
            .unwrap();
        let news = bed.desk.carry_out(think, bed.clock());
        bed.desk.hear(news, bed.clock());
        assert!(bed.turns().is_empty());
        assert!(bed.mission(&id).1.began.is_empty());
        bed.stand.world().readiness = None;
        bed.wait(5);
        assert_eq!(bed.turns(), ["claude:a"]);
    }
}

#[test]
fn a_turn_that_reaches_a_limit_runs_again_on_the_other_login() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    bed.clients([at_its_limit(), says("Looked at it.", T0 + DAY, json!([]))]);
    bed.wait(120);
    assert_eq!(bed.turns(), ["claude:a", "claude:b"]);
    assert_eq!(
        bed.stand.world().refused,
        [(AccountId("claude:a".into()), Family::Opus)]
    );
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status_line, "Looked at it.");
    assert_eq!((manager.trouble.failed, manager.turn), (0, None));
}

#[test]
fn what_every_turn_of_the_manager_used_counts_for_the_mission() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let sums = |bed: &Bed| {
        let days = bed.db().used_days(&id).unwrap();
        assert!(days.iter().all(|day| day.client == "claude"));
        let tokens = days.iter().fold([0; 5], |mut all, day| {
            all.iter_mut()
                .zip(day.tokens)
                .for_each(|(all, n)| *all += n);
            all
        });
        (tokens, days.iter().map(|day| day.unknown).sum::<u64>())
    };
    let looked = |next| says("Looked at it.", next, json!([]));
    let told = |next| {
        let usage =
            json!({"input_tokens": 900, "cache_read_input_tokens": 70, "output_tokens": 40});
        let end = "\"type\":\"result\"";
        looked(next).replace(end, &format!("\"usage\":{usage},{end}"))
    };
    // The first login is at its limit, so that run used nothing.
    bed.clients([at_its_limit(), told(T0 + DAY)]);
    bed.wait(120);
    assert_eq!(sums(&bed), ([900, 70, 0, 0, 40], 0));
    bed.clients([told(T0 + 2 * DAY)]);
    bed.wait(DAY);
    assert_eq!(sums(&bed), ([1_800, 140, 0, 0, 80], 0));
    // This one doesn't say what it used, so nobody knows.
    bed.clients([looked(T0 + 3 * DAY)]);
    bed.wait(DAY);
    assert_eq!(sums(&bed), ([1_800, 140, 0, 0, 80], 1));
    assert_eq!(bed.turns().len(), 4);
}

// [missions.turn]
#[test]
fn an_edit_before_the_answer_is_saved_requires_a_new_turn() {
    use vapor_proto::missions::{Edit, ManagerAnswer, Schedule};

    let other = tempfile::tempdir().unwrap();
    let edits = [
        Edit {
            folder: Some(other.path().to_string_lossy().into()),
            ..Edit::default()
        },
        Edit {
            title: Some("Downloads".into()),
            ..Edit::default()
        },
        Edit {
            brief: Some("Check the docs.".into()),
            ..Edit::default()
        },
        Edit {
            max_workers: Some(1),
            ..Edit::default()
        },
        Edit {
            models: Some(vec![Family::Opus]),
            ..Edit::default()
        },
        Edit {
            schedule: Some(Schedule::Every {
                secs: DAY,
                next: T0 + DAY,
            }),
            ..Edit::default()
        },
    ];
    for edit in edits.iter().map(Some).chain([None]) {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        *lock(&bed.stand.now) += 120;
        bed.desk.look(bed.clock()).unwrap();
        let turn = bed.mission(&id).1.turn.unwrap().id;
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: "Finished.".into(),
            next_check: String::new(),
            done: true,
            actions: Vec::new(),
        };
        let db = bed.db();
        if let Some(edit) = edit {
            let chat = format!("{id}-chat");
            db.edit_mission(&id, edit, Author::Chat, Some(&chat), bed.now())
                .unwrap();
        } else {
            // Pause and resume between two looks, leaving the same status as before.
            for act in [MissionAct::Pause, MissionAct::Resume] {
                db.set_mission(&bed.desk.state.host_id().0, &id, act, bed.now())
                    .unwrap();
            }
        }
        let news = News::Thought {
            mission: id.clone(),
            turn,
            outcome: Some(Outcome::Answer(answer, T0 + DAY)),
        };
        bed.desk.hear(news, bed.clock());
        let (mission, manager) = bed.mission(&id);
        assert!(!mission.done && manager.turn.is_none(), "{edit:?}");
        assert_eq!(mission.read_to, 0);
        *lock(&bed.stand.now) += 30;
        bed.desk.look(bed.clock()).unwrap();
        assert!(
            bed.mission(&id).1.turn.is_some_and(|t| t.id > turn),
            "{edit:?}"
        );
    }
}

#[test]
fn a_turn_that_the_daemon_left_behind_runs_again_from_the_start() {
    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    *lock(&bed.stand.now) += 120;
    bed.clients(["exec sleep 60".into()]);
    let tasks = bed.desk.look(bed.clock()).unwrap();
    let think = tasks.iter().find(|t| matches!(t, Task::Think { .. }));
    let (think, desk, clock) = (think.expect("a turn"), &bed.desk, bed.clock());
    let stopped = std::thread::scope(|threads| {
        let runs = threads.spawn(|| desk.carry_out(think, clock));
        bed.begun.recv().unwrap();
        // The daemon tells every turn to stop. Nobody hears what came of it.
        bed.desk.stop();
        runs.join().unwrap()
    });
    assert!(matches!(stopped, News::Thought { outcome: None, .. }));
    let before = bed.mission(&id);
    assert!(before.1.turn.is_some());

    bed.restart();
    let left = folder_of(&bed.desk.state).join("turns");
    assert!(!left.exists());
    bed.clients([says("w1 has it.", T0 + DAY, hire())]);
    bed.wait(1);
    assert_eq!(bed.turns().len(), 2);
    assert_eq!(bed.panes(), [format!("{id}-w1")]);
    assert_eq!(bed.mission(&id).0.status_line, "w1 has it.");
}

// [missions.recover]
#[test]
fn only_the_workers_own_delivery_survives_a_restart_as_proof() {
    use vapor_store::landings::InboxPut;

    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.finish(&worker, "First page.");
    bed.wait(30);
    let tell = Act::Tell {
        session: "w1".into(),
        text: "Check the download.".into(),
    };
    crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell).unwrap();
    // Stop between the decision and the inbox insert.
    bed.desk.look(bed.clock()).unwrap();
    let pending = bed.worker(&id).tell.unwrap();
    let db = bed.db();
    let put = InboxPut {
        id: &pending.key,
        session: &worker,
        wrapper_session: "wrapper",
        text: &pending.text,
        source: "mission",
    };
    assert!(
        db.inbox_put(
            &InboxPut {
                id: "msg/other",
                source: "msg",
                ..put
            },
            bed.now()
        )
        .unwrap()
    );
    assert!(
        db.inbox_settle("wrapper", "msg/other", "sent", bed.now())
            .unwrap()
    );
    drop(db);
    bed.stand
        .change(&worker, |task| task.state = TaskState::Working);
    bed.restart();
    bed.run();
    bed.finish(&worker, "The person's other request.");
    bed.wait(30);
    assert_eq!(bed.worker(&id).tell.unwrap().key, pending.key);

    let db = bed.db();
    assert!(db.inbox_put(&put, bed.now()).unwrap());
    assert_eq!(
        db.inbox_claim("wrapper", bed.now()).unwrap().unwrap().0,
        pending.key
    );
    assert!(
        db.inbox_settle("wrapper", &pending.key, "sent", bed.now())
            .unwrap()
    );
    drop(db);
    // Both the answer and the wrapper's disappearance fall between observations.
    bed.writes(&worker, &[], "The download works.");
    bed.lose(&worker);
    bed.restart();
    bed.run();
    let done = bed.worker(&id);
    assert!(!done.owes && done.tell.is_none());
    assert_eq!(bed.panes(), [worker]);
    assert_eq!(
        bed.log(&id, EntryKind::Result).last().unwrap(),
        "The download works."
    );
}

// [missions.recover] The client can accept Enter and answer after a stale frame.
#[test]
fn an_uncertain_enter_survives_restart_and_the_next_instruction() {
    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.finish(&worker, "First page.");
    bed.wait(30);
    let tell = |text: &str| Act::Tell {
        session: "w1".into(),
        text: text.into(),
    };
    crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell("Publish once.")).unwrap();
    bed.desk.look(bed.clock()).unwrap();
    let pending = bed.worker(&id).tell.unwrap();
    let put = vapor_store::landings::InboxPut {
        id: &pending.key,
        session: &worker,
        wrapper_session: "wrapper",
        text: &pending.text,
        source: "mission",
    };
    let db = bed.db();
    assert!(db.inbox_put(&put, bed.now()).unwrap());
    assert_eq!(
        db.inbox_claim("wrapper", bed.now()).unwrap().unwrap().0,
        pending.key
    );
    assert!(
        db.inbox_settle("wrapper", &pending.key, "unconfirmed", bed.now())
            .unwrap()
    );
    drop(db);
    bed.writes(&worker, &[], "Published once.");
    bed.lose(&worker);
    bed.restart();
    bed.clients([says("Check the receipt.", bed.now() + DAY, json!([]))]);
    bed.wait(180);
    assert_eq!(bed.panes(), [worker]);
    assert!(bed.worker(&id).tell.is_none());
    assert_eq!(
        bed.log(&id, EntryKind::Result).last().unwrap(),
        "Published once."
    );
    assert_eq!(
        bed.log(&id, EntryKind::Problem)
            .iter()
            .filter(|s| s.contains("confirm"))
            .count(),
        1
    );
    crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell("Read the log.")).unwrap();
    assert_eq!(bed.worker(&id).say.as_deref(), Some("Read the log."));
}

// [missions.stop]
#[test]
fn a_saved_message_is_checked_again_before_it_leaves_the_daemon() {
    for act in [MissionAct::Pause, MissionAct::Archive] {
        let mut bed = Bed::new();
        let id = bed.works("Uploads");
        let worker = bed.worker(&id).session.unwrap();
        bed.stand
            .change(&worker, |task| task.state = TaskState::Idle);
        let tell = Act::Tell {
            session: "w1".into(),
            text: "Check the download.".into(),
        };
        crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell).unwrap();
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let typing = |task: &&Task| {
            matches!(
                task,
                Task::Do {
                    what: Do::Type { .. },
                    ..
                }
            )
        };
        let pending = tasks.iter().find(typing).expect("a saved instruction");
        let before = bed.stand.world().said.len();
        let host = bed.desk.state.host_id().0.clone();
        bed.db().set_mission(&host, &id, act, bed.now()).unwrap();
        bed.desk.carry_out(pending, bed.clock());
        bed.restart();
        bed.run();
        assert_eq!(bed.stand.world().said.len(), before);
        if act == MissionAct::Pause {
            bed.db()
                .set_mission(&host, &id, MissionAct::Resume, bed.now())
                .unwrap();
            let tasks = bed.desk.look(bed.clock()).unwrap();
            let again = tasks.iter().find(typing).expect("resume the instruction");
            assert_eq!(again.key(), pending.key());
            bed.desk.carry_out(again, bed.clock());
            let world = bed.stand.world();
            assert_eq!(
                world.said[before..],
                [(worker, "Check the download.".into())]
            );
        }
    }
}

// [missions.limit]
#[test]
fn a_mission_at_its_limit_waits_until_the_person_raises_it() {
    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let limit = vapor_proto::missions::Edit {
        limit: Some(vapor_proto::missions::Limit::Fuel(500)),
        ..Default::default()
    };
    let limited = bed
        .db()
        .edit_mission(&id, &limit, Author::Person, None, bed.now());
    assert_eq!(limited.unwrap().limit, Some(500));
    bed.uses(&id, 499);
    bed.wait(30);
    assert_eq!(bed.asks(), None);

    bed.uses(&id, 512);
    bed.clients([says("Two tests are left.", bed.now() + DAY, hire())]);
    bed.run();
    let asked = bed.asks().expect("an item");
    assert_eq!(asked.mission.as_deref(), Some(id.as_str()));
    assert!(asked.text.contains("used 512 of its 500 fuel"), "{asked:?}");
    // `10,5` could mean two numbers.
    let typed = vapor_proto::home::Given::Text("10,5".into());
    let (item, seen) = (asked.id.clone(), asked.seen.clone());
    let refused = crate::home::needs::answer(&bed.desk.state, item, seen, typed);
    let refused = bed.stand.tokio.block_on(refused).unwrap_err();
    assert!(refused.1.contains("a whole number of fuel"), "{refused:?}");
    let vapor_proto::home::Reply::One { answers } = asked.reply else {
        panic!("{asked:?}");
    };
    let answers: Vec<_> = answers.into_iter().map(|answer| answer.label).collect();
    // With the last one, the person types another number.
    let [raise, wait, pause, other] = ["Raise it to 1,000", "Wait", "Pause the mission", "Other…"];
    assert_eq!(answers, [raise, wait, pause, other]);
    // The manager says what is left to do, and what it starts waits.
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status_line, "Two tests are left.");
    assert_eq!(manager.workers.len(), 2);
    bed.finish(manager.workers[0].session.as_ref().unwrap(), "One passes.");
    bed.wait(60);
    assert_eq!(bed.log(&id, EntryKind::Result), ["One passes."]);
    assert_eq!(bed.panes().len(), 1);

    // Another daemon hasn't counted yet, and knows that the mission is at its limit.
    bed.restart();
    bed.wait(60);
    assert_eq!((bed.panes().len(), bed.asks().is_some()), (1, true));
    bed.chooses(raise);
    bed.uses(&id, 512);
    bed.run();
    assert_eq!(bed.mission(&id).0.limit, Some(1_000));
    assert_eq!(bed.panes(), [format!("{id}-w1"), format!("{id}-w2")]);
    assert_eq!(bed.asks(), None);
}

// [missions.limit]
#[test]
fn a_mission_whose_fuel_nobody_can_count_asks_whether_to_go_on() {
    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let limit = vapor_proto::missions::Edit {
        limit: Some(vapor_proto::missions::Limit::Fuel(500)),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &limit, Author::Person, None, bed.now())
        .unwrap();
    bed.uses(&id, 1);
    bed.wait(30);
    // Another daemon starts, and what it tries to count comes to nothing.
    bed.restart();
    bed.clients([says("Two tests are left.", bed.now() + DAY, hire())]);
    bed.finish(&bed.worker(&id).session.unwrap(), "One passes.");
    bed.wait(60);
    assert_eq!((bed.asks(), bed.panes().len()), (None, 1));
    let row = |bed: &Bed| {
        let all = crate::home::missions::read(&bed.desk.state, &[], &[]);
        let its = all.into_iter().find(|m| m.id == id).unwrap();
        (its.status, its.waiting)
    };
    assert_eq!(row(&bed).0, "Two tests are left.");
    bed.desk.state.used().fail();
    bed.wait(30);
    let asked = bed.asks().expect("an item");
    assert!(asked.text.contains("can't count"), "{asked:?}");
    let (status, waiting) = row(&bed);
    assert_eq!(
        status,
        "Vapor can't count its fuel, so nothing new starts. Two tests are left."
    );
    assert!(
        waiting[0].starts_with("w2 waits for the count: "),
        "{waiting:?}"
    );
    // An answer in words would leave the mission where it is.
    let typed = vapor_proto::home::Given::Text("go on".into());
    let refused = crate::home::needs::answer(&bed.desk.state, asked.id, asked.seen, typed);
    let refused = bed.stand.tokio.block_on(refused).unwrap_err();
    assert!(refused.1.contains("one of the"), "{refused:?}");

    bed.chooses("Go on without the count");
    bed.run();
    bed.wait(30);
    assert_eq!((bed.asks(), bed.panes().len()), (None, 2));
    assert_eq!(
        row(&bed).0,
        "Goes on without a count of its fuel. Two tests are left."
    );
    bed.uses(&id, 2);
    bed.wait(30);
    assert_eq!(row(&bed).0, "Two tests are left.");
}

// [missions.limit] The mission may have reached its limit right before the daemon stopped.
#[test]
fn text_that_waits_for_a_wrapper_waits_for_the_first_count() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    let wrapper = Some(SessionId("wrapper".into()));
    bed.stand.change(&session, |t| t.session_id = wrapper);
    let limit = vapor_proto::missions::Edit {
        limit: Some(vapor_proto::missions::Limit::Fuel(500)),
        ..Default::default()
    };
    let db = bed.db();
    db.edit_mission(&id, &limit, Author::Person, None, bed.now())
        .unwrap();
    let state = &bed.desk.state;
    let save = |change: &dyn Fn(&mut Value)| {
        let (mission, manager) = bed.mission(&id);
        let mut manager = serde_json::to_value(&manager).unwrap();
        change(&mut manager);
        let step = MissionStep {
            id: id.clone(),
            revision: mission.revision,
            manager: manager.to_string(),
            busy: true,
            status: mission.status,
            status_line: mission.status_line,
            done: false,
            check_at: mission.check_at,
            run_at: None,
            read_to: mission.last_line,
            lines: Vec::new(),
            messages: Vec::new(),
            asks: Vec::new(),
            withdraw: Vec::new(),
            notices: Vec::new(),
            clear_notices: Vec::new(),
            limit: None,
            auto_stop: None,
        };
        let host = &state.host_id().0;
        assert!(db.step_mission(host, &step, bed.now()).unwrap());
    };
    let (key, text) = (format!("mission/{id}/9"), "Check the download.");
    save(&|manager: &mut Value| {
        let worker = &mut manager["workers"][0];
        worker["owes"] = true.into();
        worker["tell"] = json!({"key": key, "at": bed.now(), "text": text});
    });
    let put = vapor_store::landings::InboxPut {
        id: &key,
        session: &session,
        wrapper_session: "wrapper",
        text,
        source: "mission",
    };
    assert!(db.inbox_put(&put, bed.now()).unwrap());
    let merged = vapor_store::landings::InboxPut {
        id: "landing/l-1/merged",
        text: "Pull request merged.",
        source: "landing",
        ..put
    };
    let review = vapor_store::landings::InboxPut {
        id: "landing-recall/l-1/review-1",
        text: "Review the new commit.",
        source: "landing-recall",
        ..put
    };
    assert!(db.inbox_put(&review, bed.now()).unwrap());
    assert!(db.inbox_put(&merged, bed.now()).unwrap());
    let claims = || {
        let idle = vapor_proto::SessionDeliveryState::IdlePrompt;
        let claimed = state.claim_session_message("wrapper", idle, true).unwrap();
        claimed.map(|message| {
            let now = DaemonState::now_secs();
            assert!(
                db.inbox_settle("wrapper", &message.id, "sent", now)
                    .unwrap()
            );
            message.text
        })
    };
    let warning = || {
        db.inbox(&session)
            .unwrap()
            .into_iter()
            .find(|r| r.id == review.id)
            .unwrap()
    };
    assert_eq!(claims(), None);
    // The review and the merge must reach the planner together, even if the
    // watch is gone by the time the count arrives.
    assert_eq!(warning().state, "queued");
    bed.uses(&id, 499);
    assert_eq!(claims().as_deref(), Some(text));
    assert_eq!(claims().as_deref(), Some(merged.text));
    assert_eq!(warning().outcome.as_deref(), Some("stale"));

    // The person can let the mission go on without a count.
    let news = |n: u32| {
        let put = vapor_store::landings::InboxPut {
            id: &format!("landing/l-{n}/merged"),
            ..merged
        };
        assert!(db.inbox_put(&put, bed.now()).unwrap());
    };
    state.used().fail();
    news(2);
    assert_eq!(claims(), None);
    save(&|manager: &mut Value| manager["limit"]["count"] = "waived".into());
    assert!(claims().is_some());

    // A session that the mission is done with never waits for one.
    save(&|manager: &mut Value| manager["limit"]["count"] = "fails".into());
    news(3);
    assert_eq!(claims(), None);
    let ended = json!({"ended": {"why": "stopped", "closing": false}});
    save(&|manager: &mut Value| manager["workers"][0]["stage"] = ended.clone());
    assert!(claims().is_some());
}

// [missions.limit]
#[test]
fn paced_worker_checks_the_live_count_between_planning_and_opening() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let edit = vapor_proto::missions::Edit {
        plan: Some(vapor_proto::missions::Plan {
            target: Some(500),
            ..Default::default()
        }),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    // A new plan and a fresh receipt can arrive before the next scheduler look.
    for used in [None, Some(500)] {
        if let Some(used) = used {
            bed.uses(&id, used);
        }
        bed.desk.carry_out(&start, bed.clock());
        assert!(bed.panes().is_empty());
    }
    bed.uses(&id, 499);
    bed.desk.carry_out(&start, bed.clock());
    assert_eq!(bed.panes(), [format!("{id}-w1")]);
}

// [missions.limit]
#[test]
fn paced_worker_holds_a_queued_notice_until_the_meter_recovers() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    bed.stand.change(&session, |t| {
        t.session_id = Some(SessionId("wrapper".into()));
    });
    let edit = vapor_proto::missions::Edit {
        plan: Some(vapor_proto::missions::Plan {
            target: Some(500),
            ..Default::default()
        }),
        ..Default::default()
    };
    let db = bed.db();
    db.edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    let put = vapor_store::landings::InboxPut {
        id: "landing/l-1/merged",
        session: &session,
        wrapper_session: "wrapper",
        text: "Pull request merged.",
        source: "landing",
    };
    assert!(db.inbox_put(&put, bed.now()).unwrap());
    let state = &bed.desk.state;
    let claim = || {
        let idle = vapor_proto::SessionDeliveryState::IdlePrompt;
        state.claim_session_message("wrapper", idle, true).unwrap()
    };
    assert!(claim().is_none());
    bed.uses(&id, 500);
    assert!(claim().is_none());
    bed.uses(&id, 499);
    let folder = bed.home.path().join("work");
    bind_project(&bed, &folder);
    let tell = Act::Tell {
        session: "w1".into(),
        text: "Check the second page.".into(),
    };
    let error = crate::missions::act(state, &id, &Author::Chat, &tell).unwrap_err();
    assert!(error.contains("connection"), "{error}");
    assert!(claim().is_none());
    assert!(bed.stand.world().running.contains(&session));
    edit_connections(bed.home.path(), ConnectionEdit::Unbind(folder)).unwrap();
    assert_eq!(claim().unwrap().text, put.text);
}

// [missions.limit]
#[test]
fn the_limit_cancels_a_start_that_is_already_planned() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let limit = vapor_proto::missions::Edit {
        limit: Some(vapor_proto::missions::Limit::Fuel(1)),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &limit, Author::Person, None, bed.now())
        .unwrap();
    bed.uses(&id, 1);
    bed.desk.look(bed.clock()).unwrap();
    let news = bed.desk.carry_out(&start, bed.clock());
    bed.desk.hear(news, bed.clock());
    bed.run();
    assert!(bed.panes().is_empty());
    // On the eighth day, it starts with nobody's help.
    *lock(&bed.stand.now) += 7 * DAY;
    bed.uses(&id, 0);
    bed.run();
    assert_eq!(bed.panes(), [format!("{id}-w1")]);
}

// [missions.stop]
#[test]
fn a_pause_stops_a_chat_retry_and_manager_turn_already_planned() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    bed.crash(&bed.mission(&id).0.chat.unwrap());
    *lock(&bed.stand.now) += 120;
    let tasks = bed.desk.look(bed.clock()).unwrap();
    assert!(tasks.iter().any(|t| matches!(t, Task::Think { .. })));
    assert!(tasks.iter().any(|t| matches!(
        t,
        Task::Do {
            what: Do::OpenChat { .. },
            ..
        }
    )));
    bed.db()
        .set_mission(
            &bed.desk.state.host_id().0,
            &id,
            MissionAct::Pause,
            bed.now(),
        )
        .unwrap();
    let before = bed.stand.world().panes.len();
    for task in tasks {
        bed.desk.carry_out(&task, bed.clock());
    }
    assert_eq!(bed.stand.world().panes.len(), before);
    assert!(bed.turns().is_empty());
}

// [missions.stop]
#[test]
fn a_pause_archive_or_stop_cancels_a_pending_worker() {
    for decision in [Some(MissionAct::Pause), Some(MissionAct::Archive), None] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        let start = bed.pending_start();
        if let Some(act) = decision {
            bed.db()
                .set_mission(&bed.desk.state.host_id().0, &id, act, bed.now())
                .unwrap();
        } else {
            let stop = Act::Stop {
                session: "w1".into(),
            };
            crate::missions::act(&bed.desk.state, &id, &Author::Person, &stop).unwrap();
        }
        let news = bed.desk.carry_out(&start, bed.clock());
        bed.desk.hear(news, bed.clock());
        assert!(bed.panes().is_empty());
    }
}

// [missions.stop]
#[test]
fn archiving_waits_for_the_opening_before_settling_it_and_closes_a_late_pane() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    bed.db()
        .set_mission(
            &bed.desk.state.host_id().0,
            &id,
            MissionAct::Archive,
            bed.now(),
        )
        .unwrap();

    // Checkout is still running. There is no session to settle yet.
    let tasks = bed.desk.look(bed.clock()).unwrap();
    let settle = tasks
        .iter()
        .find(|task| {
            matches!(
                task,
                Task::Do {
                    what: Do::Settle { .. },
                    ..
                }
            )
        })
        .unwrap();
    assert_eq!(
        settle.key(),
        start.key(),
        "the scheduler must keep settlement waiting"
    );

    // A request that was already on its way comes back after the archive.
    let session = bed
        .stand
        .begin(
            NewSession {
                mission: Some((id.clone(), Role::Worker)),
                ..chat(&id, &start.key())
            },
            None,
        )
        .unwrap();
    let late = News::Pane {
        mission: id.clone(),
        key: start.key(),
        pane: Pane::Asked(session.clone()),
    };
    bed.desk.hear(late, bed.clock());
    bed.run();
    assert!(!bed.stand.world().running.contains(&session));
    assert!(matches!(
        bed.worker(&id).stage,
        Stage::Ended { closing: false, .. }
    ));
}

// [missions.chat]
#[tokio::test]
async fn a_paused_mission_can_open_and_reopen_its_chat() {
    use crate::home::{actions, missions};
    use crate::rex_link::tests::{FakeRex, groups, until, willing};
    use vapor_proto::home::Rex;

    let fake = FakeRex::new();
    let state = actions::tests::daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let db = state.vapor_store().unwrap();
    let new = NewMission {
        key: "uploads".into(),
        title: "Uploads".into(),
        brief: "Fix uploads.".into(),
        folder: "/".into(),
        by: Author::Person,
        auto_stop: None,
    };
    let id = db.create_mission(&new, T0).unwrap().0.id;
    // A worker can hold this lock for as long as Rex takes to reply.
    let turn = state.session_turn().lock().await;
    let pause = missions::act(&state, id.clone(), MissionAct::Pause);
    tokio::time::timeout(Duration::from_secs(10), pause)
        .await
        .expect("pausing waited for Rex")
        .unwrap();
    drop(turn);
    let session = missions::chat(&state, id.clone()).await.unwrap();
    state
        .change_session(&session, |task| {
            closed(task);
            task.rex_block = None;
        })
        .await;
    let key = format!("{id}-chat-2");
    actions::reopen(&state, &session, &key, None).await.unwrap();
    assert_eq!(
        db.mission_record(&id).unwrap().unwrap().status,
        Status::Paused
    );
    let asked = rex.lock().unwrap();
    let opened = actions::tests::opens(&asked);
    assert_eq!(opened.len(), 2);
    assert_eq!(opened[1]["key"], key);
}

#[test]
fn only_the_current_opening_can_send_while_mission_writes_wait() {
    use crate::missions::hands::{dispatch, send_if_wanted};
    use vapor_store::sqlite_ffi::SqliteConn;

    let bed = Bed::new();
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let path = bed.desk.state.database_path().unwrap();
    let db = SqliteConn::open_file(&path).unwrap();
    let writer = SqliteConn::open_file(&path).unwrap();
    let send = |key: &str| {
        let mut checks = 0;
        let allowed = send_if_wanted(
            |attempt, send| {
                checks += 1;
                dispatch(
                    &bed.desk.state,
                    &db,
                    &id,
                    key,
                    attempt,
                    || (bed.now(), None),
                    send,
                )
            },
            &mut || {
                assert!(
                    writer.try_immediate().is_err(),
                    "a pause could slip through"
                );
            },
        )
        .unwrap();
        assert_eq!(checks, 1);
        allowed
    };
    assert_eq!(send("stale"), None);
    assert_eq!(send(&start.key()), Some(()));
    let folder = bed.home.path().join("work");
    bind_project(&bed, &folder);
    assert_eq!(send(&start.key()), None);
    bed.desk.carry_out(&start, bed.clock());
    assert!(bed.panes().is_empty());
    edit_connections(bed.home.path(), ConnectionEdit::Unbind(folder)).unwrap();
    assert_eq!(send(&start.key()), Some(()));
    db.execute_cached(
        "UPDATE missions SET manager=json_set(manager,'$.plan.report_at',?2) WHERE id=?1",
        &[id.as_str().into(), bed.now().into()],
    )
    .unwrap();
    assert_eq!(send(&start.key()), None);
    db.execute_cached(
        "UPDATE missions SET manager=json_remove(manager,'$.plan.report_at') WHERE id=?1",
        &[id.as_str().into()],
    )
    .unwrap();
    assert_eq!(send(&start.key()), Some(()));
    bed.db()
        .set_mission(
            &bed.desk.state.host_id().0,
            &id,
            MissionAct::Pause,
            bed.now(),
        )
        .unwrap();
    assert_eq!(send(&start.key()), None);
}

// [missions.recover] Release the writer between checks. A pause in the gap wins.
#[test]
fn a_busy_mission_check_can_recover_before_sending_one_open_request() {
    use crate::missions::hands::{dispatch, send_if_wanted};
    use vapor_store::sqlite_ffi::SqliteConn;

    let bed = Bed::new();
    let id = bed.start("Uploads");
    let key = bed.pending_start().key();
    let path = bed.desk.state.database_path().unwrap();
    let db = SqliteConn::open_file(&path).unwrap();
    db.set_busy_timeout(std::time::Duration::ZERO).unwrap();
    let writer = SqliteConn::open_file(&path).unwrap();

    for pause in [false, true] {
        let mut held = Some(writer.try_immediate().unwrap());
        let (mut checks, mut requests) = (0, 0);
        let admitted = send_if_wanted(
            |attempt, send| {
                checks += 1;
                let result = dispatch(
                    &bed.desk.state,
                    &db,
                    &id,
                    &key,
                    attempt,
                    || (bed.now(), None),
                    send,
                );
                if let Some(lock) = held.take() {
                    assert!(result.is_err());
                    drop(lock);
                    if pause {
                        bed.db()
                            .set_mission(
                                &bed.desk.state.host_id().0,
                                &id,
                                MissionAct::Pause,
                                bed.now(),
                            )
                            .unwrap();
                    }
                }
                result
            },
            &mut || {
                assert!(writer.try_immediate().is_err());
                requests += 1;
            },
        )
        .unwrap();
        assert_eq!(admitted, (!pause).then_some(()));
        assert_eq!((checks, requests), (2, usize::from(!pause)));
    }
}

#[test]
fn a_failed_mission_check_stops_after_one_retry_and_omits_private_details() {
    use crate::missions::hands::send_if_wanted;

    let mut checks = 0;
    let why = send_if_wanted(
        |_, _| {
            checks += 1;
            Err("private details".to_owned())
        },
        &mut || panic!("no check succeeded"),
    )
    .unwrap_err();
    assert_eq!(checks, 2);
    assert!(why.contains("before"));
    assert!(!why.contains("private details"));
}

// [missions.stop] Rex can become ready before the scheduler sees --until.
#[test]
fn a_worker_opening_obeys_until_on_retry_and_after_resume() {
    use crate::missions::hands::{Attempt, dispatch, send_if_wanted};
    use vapor_proto::missions::{AutoStop, Bound, Edit};
    use vapor_store::sqlite_ffi::SqliteConn;

    let bed = Bed::new();
    let id = bed.start("Uploads");
    let key = bed.pending_start().key();
    let state = &bed.desk.state;
    let path = state.database_path().unwrap();
    let db = SqliteConn::open_file(&path).unwrap();
    db.set_busy_timeout(std::time::Duration::ZERO).unwrap();
    let set_until = |until| {
        let edit = Edit {
            auto_stop: Some(AutoStop::WhenDone {
                max_checks: None,
                until: Some(Bound::Set(until)),
            }),
            ..Default::default()
        };
        bed.db()
            .edit_mission(&id, &edit, Author::Person, None, bed.now())
            .unwrap();
    };
    let check = |attempt, send: &mut dyn FnMut()| {
        dispatch(state, &db, &id, &key, attempt, || (bed.now(), None), send)
    };
    let allowed = || check(Attempt::First, &mut || ()).unwrap().is_some();
    let until = bed.now() + 1;
    set_until(until);
    assert!(bed.mission(&id).1.plan.report_at.is_none());
    assert!(allowed());

    let writer = SqliteConn::open_file(&path).unwrap();
    let mut held = Some(writer.try_immediate().unwrap());
    let (mut checks, mut sends) = (0, 0);
    let retry = send_if_wanted(
        |attempt, send| {
            checks += 1;
            let result = check(attempt, send);
            if let Some(lock_held) = held.take() {
                assert!(result.is_err());
                drop(lock_held);
                *lock(&bed.stand.now) = until;
            }
            result
        },
        &mut || sends += 1,
    )
    .unwrap();
    let at = allowed();

    // Resume clears the pause while the separate deadline remains in force.
    let change = |act| {
        bed.db()
            .set_mission(&state.host_id().0, &id, act, bed.now())
            .unwrap()
    };
    change(MissionAct::Pause);
    *lock(&bed.stand.now) += 1;
    let resumed = change(MissionAct::Resume);
    assert_eq!(resumed.status, Status::Active);
    assert_eq!(resumed.auto_stop.unwrap().until, Some(until));
    let after = allowed();
    set_until(until + 60);
    assert!(allowed());
    assert_eq!(
        (at, after, retry, checks, sends),
        (false, false, None, 2, 0)
    );
}

// [missions.start-once] SQLite can fail the commit after the request left Vapor.
#[test]
fn a_failed_mission_commit_never_repeats_a_worker_request() {
    use crate::missions::hands::{dispatch, send_if_wanted};
    use vapor_store::sqlite_ffi::SqliteConn;

    let bed = Bed::new();
    let id = bed.start("Uploads");
    let key = bed.pending_start().key();
    let db = SqliteConn::open_file(&bed.desk.state.database_path().unwrap()).unwrap();
    let (mut checks, mut requests) = (0, 0);
    let why = send_if_wanted(
        |attempt, send| {
            checks += 1;
            dispatch(
                &bed.desk.state,
                &db,
                &id,
                &key,
                attempt,
                || (bed.now(), None),
                send,
            )
        },
        &mut || {
            requests += 1;
            db.exec_batch("ROLLBACK").unwrap();
        },
    )
    .unwrap_err();
    assert_eq!((checks, requests), (1, 1));
    assert!(why.contains("after"));
}

#[test]
fn tidy_collects_old_start_receipts_without_restarting_the_daemon() {
    let bed = Bed::new();
    let home = bed.home.path();
    let old = |id: &str| {
        let file = mission_receipts::hold(home, id, id, 11).unwrap().unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        file
    };
    let running = old("running");
    old("ended").unlock().unwrap();
    mission_receipts::prepare(home, "fresh").unwrap();
    let starts = home.join(".local/state/vapor/starts");
    bed.desk.carry_out(&Task::Tidy, bed.clock());
    assert!(!starts.join("ended").exists());
    assert!(starts.join("fresh").exists());
    assert!(starts.join("running").exists());
    running.unlock().unwrap();
    bed.desk.carry_out(&Task::Tidy, bed.clock());
    assert!(!starts.join("running").exists());
}

#[tokio::test]
async fn settling_a_mission_closes_the_unclaimed_pane_only() {
    use crate::home::actions::settle;
    use crate::rex_link::tests::{FakeRex, groups, until, willing};
    use vapor_proto::home::Rex;

    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    for (id, block) in [("late", "b-1"), ("claimed", "b-2")] {
        let mut worker = task(id);
        worker.state = TaskState::Launching;
        worker.rex_block = Some(block.into());
        worker.facets.insert(FACET.into(), facet("m", Role::Worker));
        worker.facets.insert("vapor.opening".into(), id.into());
        state.add_session(worker).await.unwrap();
    }
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "claimed", 1));
    assert_eq!(
        settle(&state, "claimed").await,
        Settled::Started("claimed".into())
    );
    assert_eq!(settle(&state, "late").await, Settled::Never);
    assert!(!mission_receipts::claim(&home, "late", 1));
    let asked = rex.lock().unwrap();
    let closed: Vec<_> = asked
        .iter()
        .filter(|ask| ask["run"] == "close")
        .map(|ask| &ask["block"])
        .collect();
    assert_eq!(closed, [&json!("b-1")]);
}

#[tokio::test]
async fn a_pane_that_opens_into_a_pause_starts_nothing_and_closes() {
    use crate::home::actions::{self, tests::with_logins};
    use crate::rex_link::tests::{FakeRex, groups, tab, until, willing};
    use vapor_proto::home::Rex;
    use vapor_store::sqlite_ffi::SqliteConn;

    let (fake, data) = (FakeRex::new(), tempfile::tempdir().unwrap());
    let state = with_logins(fake.give(daemon(data.path()))).await;
    let db = state.vapor_store().unwrap();
    let new = NewMission {
        key: "uploads".into(),
        title: "Uploads".into(),
        brief: "Fix uploads.".into(),
        folder: "/".into(),
        by: Author::Person,
        auto_stop: None,
    };
    let id = db.create_mission(&new, T0).unwrap().0.id;
    let key = format!("{id}-w1");
    let opening = json!({"opening": {"since": T0, "asked": false}});
    let worker = json!({"name": "w1", "model": "fable", "brief": "", "key": key, "stage": opening});
    let manager = json!({ "workers": [worker] }).to_string();
    let sql = SqliteConn::open_file(&state.database_path().unwrap()).unwrap();
    let change = "UPDATE missions SET manager=?1 WHERE id=?2";
    let changed = sql.execute(change, &[manager.as_str().into(), id.as_str().into()]);
    assert_eq!(changed, Ok(1));

    let (host, mission) = (state.host_id().0.clone(), id.clone());
    let rex = fake.serve(groups(), move |ask| {
        let mut reply = willing(ask)?;
        if ask["run"] == "open" {
            // The person pauses while Rex opens the pane.
            let pause = MissionAct::Pause;
            db.set_mission(&host, &mission, pause, T0).unwrap();
            let group =
                json!({"id": "made-Missions", "name": "Missions", "tabs": [tab("w-9", "b-new")]});
            reply["layout"] = json!({ "groups": [group] });
        }
        Some(reply)
    });
    until(&state, Rex::Connected).await;
    let new = NewSession {
        family: Family::Fable,
        mission: Some((id.clone(), Role::Worker)),
        ..chat(&id, &key)
    };
    actions::begin(&state, new).await.unwrap();
    let block = state.get_task(&key).unwrap().rex_block;
    assert_eq!(block.as_deref(), Some("b-new"));
    let home = state.effective_home_dir();
    assert!(
        !mission_receipts::claim(&home, &key, 1),
        "it works in a paused mission"
    );
    assert_eq!(actions::settle(&state, &key).await, Settled::Never);
    let asked = rex.lock().unwrap();
    let closed = asked.iter().filter(|ask| ask["run"] == "close");
    let closed: Vec<_> = closed.map(|ask| &ask["block"]).collect();
    assert_eq!(closed, [&json!("b-new")]);
}

#[test]
fn a_pause_on_either_side_of_the_reply_settles_only_an_unstarted_pane() {
    for (started, early) in [(false, true), (true, true), (false, false), (true, false)] {
        let mut bed = Bed::new();
        let id = bed.start("Uploads");
        let start = bed.pending_start();
        bed.stand.world().stuck = !started;
        let reply = bed.desk.carry_out(&start, bed.clock());
        let pause = || {
            bed.db()
                .set_mission(
                    &bed.desk.state.host_id().0,
                    &id,
                    MissionAct::Pause,
                    bed.now(),
                )
                .unwrap()
        };
        if early {
            pause();
        }
        bed.desk.hear(reply, bed.clock());
        if !early {
            pause();
        }
        if !early && !started {
            let settle = bed
                .desk
                .look(bed.clock())
                .unwrap()
                .into_iter()
                .find(|task| {
                    matches!(
                        task,
                        Task::Do {
                            what: Do::Settle { .. },
                            ..
                        }
                    )
                })
                .expect("settle the paused opening");
            let _lost = bed.desk.carry_out(&settle, bed.clock());
            bed.restart();
        }
        bed.run();
        assert_eq!(bed.stand.world().running.contains(&start.key()), started);
        let stage = if started { Stage::Open } else { Stage::Queued };
        assert_eq!(bed.worker(&id).stage, stage);
        assert_eq!(bed.worker(&id).failed, 0, "a pause isn't a failed start");
        bed.db()
            .set_mission(
                &bed.desk.state.host_id().0,
                &id,
                MissionAct::Resume,
                bed.now(),
            )
            .unwrap();
        bed.run();
        assert_eq!(bed.worker(&id).stage, Stage::Open);
        assert_eq!(bed.panes().len(), 1);
    }
}

// [missions.start-once]
#[test]
fn a_start_that_nobody_heard_of_happens_once() {
    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    let left = bed.pending_start();
    // The first daemon stops before it asks Rex, the second one before it hears the answer.
    bed.restart();
    let again = bed.desk.look(bed.clock()).unwrap();
    let again = again
        .iter()
        .find(|task| task.key() == left.key())
        .expect("the same start");
    let _unheard = bed.desk.carry_out(again, bed.clock());
    bed.restart();
    bed.wait(30);
    assert_eq!(bed.panes(), [format!("{id}-w1")]);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
    assert_eq!(bed.turns().len(), 1);
}

#[test]
fn a_lost_first_reply_keeps_the_workers_folder_even_if_git_then_fails() {
    let mut bed = Bed::new();
    let app = repository(&bed);
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let _lost = bed.desk.carry_out(&start, bed.clock());
    assert_eq!(bed.panes(), [start.key()]);
    bed.restart();
    std::fs::rename(app.join(".git/HEAD"), app.join(".git/saved")).unwrap();
    let replay = bed.desk.carry_out(&start, bed.clock());
    assert!(matches!(
        &replay,
        News::Pane {
            pane: Pane::Stuck(_),
            ..
        }
    ));
    bed.desk.hear(replay, bed.clock());
    let worker = bed.worker(&id);
    assert!(worker.holds_place());
    assert_eq!(worker.session, Some(start.key()));
    bed.run();
    assert_eq!(bed.worker(&id).stage, Stage::Open);
    assert_eq!(bed.panes(), [start.key()]);
}

#[test]
fn a_pane_that_never_opens_is_given_up_before_another_opens() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    bed.stand.world().stuck = true;
    bed.clients([says("w1 has it.", T0 + DAY, hire())]);
    bed.wait(120);
    assert_eq!(bed.panes(), [""; 0]);
    bed.wait(60);
    assert_eq!(bed.panes(), [""; 0], "it may still open");
    bed.wait(60);
    assert_eq!(bed.panes(), [format!("{id}-w1-2")]);
    bed.wait(30);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
}

#[test]
fn a_session_whose_new_pane_never_opens_can_still_open_later() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.stand.world().stuck = true;
    bed.crash(&worker);
    bed.run();
    // The second failure is for the manager, who tells it to go on.
    let tell = json!([{"do": "tell", "session": "w1", "text": "Go on."}]);
    bed.clients([says("w1 goes on.", T0 + DAY, tell)]);
    bed.wait(120);
    bed.wait(30);
    assert_eq!(bed.panes(), [format!("{id}-w1"), format!("{id}-w1-3")]);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
}

// [missions.wait]
#[test]
fn nothing_runs_while_every_login_is_empty_and_whoever_waits_longest_goes_first() {
    let bed = Bed::new();
    let until = T0 + 3 * 60 * 60;
    for (_, empty) in &mut bed.stand.world().logins {
        *empty = Some(until);
    }
    let first = bed.start("First");
    bed.wait(600);
    let second = bed.start("Second");
    for _ in 0..20 {
        bed.wait(300);
    }
    assert_eq!(bed.turns(), [""; 0]);
    for id in [&first, &second] {
        let (mission, manager) = bed.mission(id);
        assert_eq!(mission.check_at, Some(until));
        assert_eq!(manager.empty.unwrap().until, Some(until));
    }
    // Both ask at the reset. The one that began to wait first is the first to think.
    *lock(&bed.stand.now) = until;
    let tasks = bed.desk.look(bed.clock()).unwrap();
    let thinks = tasks.iter().filter_map(|task| match task {
        Task::Think { mission, .. } => Some(mission),
        _ => None,
    });
    assert_eq!(thinks.collect::<Vec<_>>(), [&first, &second]);
}

// [missions.turn]
#[test]
fn a_manager_recovers_a_personal_refusal_from_before_the_upgrade() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let ask = |key| json!([{"do":"ask", "key":key, "question":"Publish the guide?", "choices":["Yes","No"]}]);
    bed.clients([says("Ready.", T0 + DAY, ask("release"))]);
    bed.wait(120);
    bed.chooses("No");
    let db = vapor_store::sqlite_ffi::open_raw_for_tests(bed.desk.state.database_path().unwrap())
        .unwrap();
    db.execute(
        "UPDATE missions SET manager=json_remove(manager,'$.decisions','$.history_loaded') WHERE id=?1",
        [id.as_str()],
    ).unwrap();
    bed.clients([says("Checking the draft.", T0 + DAY, ask("release-again"))]);
    bed.wait(30);
    assert!(bed.db().mission_questions(&id).unwrap().is_empty());
    let history = bed.mission(&id).1.decisions;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].reply.as_ref().unwrap().text, "No");
}

#[test]
fn a_question_withdrawn_in_the_same_turn_never_reaches_the_person() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let actions = json!([
        {"do": "ask", "key": "release", "question": "Release today?", "choices": []},
        {"do": "ask", "key": "docs", "question": "Publish the guide?", "choices": []},
        {"do": "withdraw", "key": "release"}
    ]);
    bed.clients([says("Waiting for the guide.", T0 + DAY, actions)]);
    bed.wait(120);
    let asked = bed.db().mission_questions(&id).unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].key, "docs");
    assert_eq!(
        bed.log(&id, EntryKind::Question),
        ["Asked the person (docs): Publish the guide?"]
    );
}

/// What Claude Code says when a proxy answers with a page.
#[test]
fn a_manager_that_fails_with_a_web_page_waits_and_asks_the_person() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let page = "API Error: 502 <html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body>\r\n\
                <center><h1>502 Bad Gateway</h1></center>\r\n</body>\r\n</html>\r\n";
    let page = json!({"type": "result", "subtype": "success", "is_error": true, "result": page});
    bed.clients((0..20).map(|_| format!("cat <<'END'\n{page}\nEND")));
    for _ in 0..30 {
        bed.wait(60);
    }
    let asked = bed.db().mission_questions(&id).unwrap();
    assert_eq!(
        (bed.turns().len(), asked.len()),
        (3, 1),
        "after three failures it waits, and the person hears of it"
    );
    assert!(asked[0].question.contains("502 Bad Gateway"));
    assert!(!asked[0].question.chars().any(char::is_control));
}

#[test]
fn a_refused_turn_rolls_back_its_actions_and_counts_as_one_failure() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let db = vapor_store::sqlite_ffi::open_raw_for_tests(bed.desk.state.database_path().unwrap())
        .unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_answer BEFORE INSERT ON mission_log WHEN NEW.author='manager'
         BEGIN SELECT raise(ABORT,'private error'); END",
    )
    .unwrap();
    bed.clients((0..3).map(|_| says("Starting work.", T0 + DAY, hire())));
    bed.wait(120);
    let (mission, manager) = bed.mission(&id);
    assert!(manager.workers.is_empty());
    assert!(bed.panes().is_empty());
    assert_eq!((bed.turns().len(), manager.trouble.failed), (3, 3));
    assert_eq!(mission.check_at, Some(bed.now() + 3600));
    let asked = bed.db().mission_questions(&id).unwrap();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0]
            .question
            .contains("couldn't save the manager's turn")
    );
    assert!(!asked[0].question.contains("private error"));
    db.execute_batch("DROP TRIGGER refuse_answer").unwrap();
    bed.wait(3600);
    assert_eq!(bed.turns().len(), 4);
    assert!(bed.db().mission_questions(&id).unwrap().is_empty());
}

#[test]
fn a_clients_control_characters_do_not_prevent_its_question() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let actions = json!([{"do":"ask", "key":"ship", "question":"Ready?\r\nShip\u{1b} now?",
                          "choices":["Yes\u{7}", "No"]}]);
    bed.clients([says("Waiting.", T0 + DAY, actions)]);
    bed.wait(120);
    let asked = bed.db().mission_questions(&id).unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].question, "Ready? Ship now?");
    assert_eq!(asked[0].choices, ["Yes", "No"]);
    assert_eq!(bed.turns().len(), 1);
}

#[test]
fn ten_permission_choices_alone_start_no_manager_turn() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let turns = bed.turns();
    for n in 0..10 {
        bed.db()
            .mission_permission(&worker, n % 2 == 0, bed.now())
            .unwrap();
        bed.wait(60);
    }
    assert_eq!(bed.turns(), turns);
    let unread = bed.db().managed_mission(&id).unwrap().unwrap().unread;
    assert_eq!(
        unread
            .iter()
            .filter(|entry| entry.author == Author::Person && entry.kind == EntryKind::Decision)
            .count(),
        10
    );
}

#[test]
fn six_permission_choices_dont_keep_a_result_from_the_manager_for_an_hour() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    for _ in 0..6 {
        bed.wait(5 * 60);
        bed.db()
            .mission_permission(&worker, true, bed.now())
            .unwrap();
    }
    bed.wait(60);
    let turns = bed.turns().len();
    bed.finish(&worker, "The test passes.");
    bed.wait(60);
    bed.wait(60);
    assert_eq!(bed.log(&id, EntryKind::Result), ["The test passes."]);
    assert_eq!(
        bed.turns().len(),
        turns + 1,
        "{turns} turns ran, and the result waits: {}",
        bed.mission(&id).0.status_line
    );
}

#[test]
fn broken_answers_change_nothing_and_the_person_gets_one_item() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let stop = json!([{"do": "stop", "session": "w7"}]);
    let two = json!([hire()[0], {"do": "stop", "session": "w7"}]);
    bed.clients([
        ends_with(&json!("Sure, I'll do that.")),
        "echo '{\"type\":\"result\",\"sub'; exit 3".into(),
        // It names a worker that doesn't exist, so the one it starts doesn't start either.
        says("Stopped w7.", T0 + DAY, two),
        says("Stopped w7.", T0 + DAY, stop),
    ]);
    for _ in 0..30 {
        bed.wait(60);
    }
    assert_eq!(bed.turns(), ["claude:a", "claude:b", "claude:a"]);
    assert_eq!(bed.panes(), [""; 0]);
    let asked = bed.db().mission_questions(&id).unwrap();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].choices.contains(&"Try again now".into()));
    let (mission, manager) = bed.mission(&id);
    assert!(!mission.status_line.contains("Stopped"));
    assert_eq!(manager.trouble.failed, 3);

    // It tries again by itself, and one answer that fits ends the trouble.
    bed.wait(60 * 60);
    assert_eq!(bed.mission(&id).1.trouble.failed, 4);
    bed.wait(3 * 60 * 60);
    assert_eq!(bed.mission(&id).0.status_line, "All is well.");
    assert!(bed.db().mission_questions(&id).unwrap().is_empty());
}

/// The proof that the design asks for.
#[test]
fn a_mission_goes_on_through_all_of_it_and_ends_once_with_its_chat() {
    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.crash(&worker);
    bed.restart();
    bed.wait(30);
    assert_eq!(bed.panes().len(), 2);

    // Its result comes while no login has room.
    let until = bed.now() + 60 * 60;
    for (_, empty) in &mut bed.stand.world().logins {
        *empty = Some(until);
    }
    bed.finish(&worker, "Half of it is done.");
    bed.wait(60);
    assert_eq!(bed.turns().len(), 1);
    bed.clients([says("w2 has the rest.", until + DAY, hire())]);
    bed.wait(60 * 60);
    assert_eq!(bed.turns().len(), 2);
    let second = format!("{id}-w2");
    assert_eq!(bed.panes().last(), Some(&second));

    let chat = bed.mission(&id).0.chat.unwrap();
    bed.close(&chat);
    bed.wait(30);
    assert_eq!(
        bed.mission(&id).0.status,
        Status::Active,
        "it may come back"
    );
    bed.wait(60);
    bed.restart();
    bed.wait(60);
    assert_eq!(bed.mission(&id).0.status, Status::Archived);
    assert_eq!(bed.stand.world().running, HashSet::new());
    let notes = bed.log(&id, EntryKind::Note);
    let archived = notes.iter().filter(|n| n.contains("rchived"));
    assert_eq!(archived.count(), 1, "{notes:?}");
    assert!(bed.db().managed_missions().unwrap().is_empty());
}

// ---- What a mission leaves in Rex ----

#[test]
fn after_a_restart_of_rex_only_the_tab_of_a_finished_worker_closes() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let first = bed.worker(&id).session.unwrap();
    bed.clients([says("w2 has the rest.", bed.now() + DAY, hire())]);
    bed.finish(&first, "Half of it is done.");
    bed.wait(60);
    bed.wait(60);
    let second = bed.worker(&id).session.unwrap();
    assert_ne!(first, second);
    let chat = bed.mission(&id).0.chat.unwrap();
    for session in [&chat, &first, &second] {
        bed.lose(session);
    }
    bed.run();
    // It is in use if it is still there, and Vapor doesn't ask twice.
    bed.wait(60);
    assert_eq!(bed.stand.world().cleared, [first]);
    assert_eq!(bed.stand.world().running, HashSet::from([chat, second]));
    // The archive drops the worker from the manager's next pass. Its
    // block must also leave the daemon's set of attempted shell cleanups.
    let host = &bed.desk.state.host_id().0;
    bed.db()
        .set_mission(host, &id, MissionAct::Archive, bed.now())
        .unwrap();
    bed.run();
    bed.wait(60);
    assert!(lock(&bed.desk.cleared).is_empty());
}

#[test]
fn an_archived_mission_clears_the_tabs_of_all_its_sessions() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    // It fails until Vapor leaves it closed, and its pane shows why.
    for _ in 0..2 {
        bed.crash(&worker);
        bed.run();
    }
    assert!(matches!(bed.worker(&id).stage, Stage::Ended { .. }));
    bed.wait(60);
    assert!(bed.stand.world().cleared.is_empty());
    let (host, act) = (&bed.desk.state.host_id().0, MissionAct::Archive);
    bed.db().set_mission(host, &id, act, bed.now()).unwrap();
    bed.run();
    bed.wait(60);
    // The chat still ran, so its pane closes with it.
    assert_eq!(bed.stand.world().running, HashSet::new());
    assert_eq!(bed.stand.world().cleared, [worker]);
}

// [missions.chat] [missions.stop]
#[test]
fn a_chat_opened_from_closed_returns_there_after_another_archive_or_a_close_in_rex() {
    use crate::home::{missions, sessions};
    use vapor_proto::home::HomeReply;

    enum End {
        Archive,
        CloseInRex,
        ArchiveBeforeLook,
    }
    for restart in [false, true] {
        for end in [End::Archive, End::CloseInRex, End::ArchiveBeforeLook] {
            let mut bed = Bed::new();
            let id = bed.works("Uploads");
            let chat = bed.mission(&id).0.chat.unwrap();
            let archive = |bed: &Bed| {
                let act = missions::act(&bed.desk.state, id.clone(), MissionAct::Archive);
                bed.stand.tokio.block_on(act).unwrap();
                bed.run();
            };
            let under_closed = |bed: &Bed| {
                assert_eq!(bed.mission(&id).0.status, Status::Archived);
                assert!(bed.stand.world().running.is_empty());
                assert!(bed.db().managed_missions().unwrap().is_empty());
                let find = sessions::find_closed(&bed.desk.state, String::new());
                let HomeReply::Found { sessions, .. } = bed.stand.tokio.block_on(find).unwrap()
                else {
                    panic!("expected the list of closed sessions");
                };
                assert!(sessions.iter().any(|s| s.id == chat));
            };
            archive(&bed);
            under_closed(&bed);

            let open = missions::chat(&bed.desk.state, chat.clone());
            let session = bed.stand.tokio.block_on(open).unwrap();
            bed.stand.reopen(&session, "from-closed", None).unwrap();
            if restart {
                bed.restart();
            }
            // Both actions can reach the store before the daemon's next look.
            if !matches!(end, End::ArchiveBeforeLook) {
                bed.run();
            }
            let paused = bed.mission(&id).0;
            assert_eq!((paused.status, paused.check_at), (Status::Paused, None));
            assert_eq!(bed.stand.world().running, HashSet::from([chat.clone()]));
            if matches!(end, End::CloseInRex) {
                bed.close(&chat);
                bed.run();
                bed.wait(30);
                assert_eq!(bed.mission(&id).0.status, Status::Paused);
                bed.wait(30);
            } else {
                archive(&bed);
            }
            under_closed(&bed);
            assert_eq!(bed.turns().len(), 1);
        }
    }
}

// ---- The rest ----

/// After it restarts, Rex can bring back a session by itself. Those of a mission come back
/// through the mission, so Rex has to leave them alone, or one would run twice.
// [missions.start-once]
#[test]
fn rex_brings_back_no_session_of_a_mission_by_itself() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let mut task = bed.stand.state.get_task(&worker).unwrap();
    task.session_id = Some(SessionId(worker));
    task.host_id = Some(bed.desk.state.host_id().clone());
    task.account_id = Some(AccountId("claude:a".into()));
    (task.pid, task.rex_block) = (Some(1), Some("pane".into()));
    task.facets.retain(|name, _| name == FACET);
    let saved: Checkpoint = serde_json::from_value(json!({
        "session": task.session_id, "host": task.host_id, "block": task.rex_block,
        "wrapper": task.pid, "account": task.account_id, "provider": task.provider,
        "cwd": task.cwd, "generation": "", "server": null, "replacement": null,
        "wrapper_birth": "", "child": 2, "child_birth": "", "saved": T0, "cwd_key": "",
        "profile_key": "", "conversation": "", "relative_file": "", "working": true,
        "options": Options::default(),
    }))
    .unwrap();
    assert!(!eligible(&task, &saved));
    task.facets.clear();
    assert!(eligible(&task, &saved), "only the mission stood in the way");
}

#[test]
fn a_session_opens_again_once_the_program_in_its_old_pane_is_gone() {
    for hangs in [false, true] {
        let bed = Bed::new();
        let id = bed.works("Uploads");
        let worker = bed.worker(&id).session.unwrap();
        assert!(mission_receipts::claim(bed.home.path(), &worker, 1));
        bed.crash(&worker);
        bed.run();
        bed.wait(60);
        assert_eq!((bed.panes().len(), bed.worker(&id).failed), (1, 1));
        if !hangs {
            let gate = folder_of(&bed.desk.state).join("starts").join(&worker);
            std::fs::remove_file(gate).unwrap();
        }
        bed.wait(60);
        let problems = bed.log(&id, EntryKind::Problem).len();
        assert_eq!(
            (bed.panes().len(), problems),
            if hangs { (1, 1) } else { (2, 0) }
        );
    }
}

// [missions.start-once]
#[tokio::test]
async fn reopening_waits_for_a_writable_receipt_before_asking_rex() {
    use crate::home::actions::{reopen, tests::opens};
    use crate::rex_link::tests::{FakeRex, groups, until, willing};
    use vapor_proto::home::Rex;

    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    let mut session = task("docs");
    session.cwd = home.to_string_lossy().into_owned();
    closed(&mut session);
    state.add_session(session).await.unwrap();

    let receipt = folder_of(&state).join("starts/docs");
    std::fs::create_dir_all(&receipt).unwrap();
    let error = mission_receipts::allow(&home, "docs", "again").unwrap_err();
    let no = reopen(&state, "docs", "again", None).await.unwrap_err();
    assert_eq!(no.1, mission_receipts::start_error(&error));
    assert!(ended(&state.get_task("docs").unwrap()).is_some());
    assert!(opens(&rex.lock().unwrap()).is_empty());

    std::fs::remove_dir(receipt).unwrap();
    reopen(&state, "docs", "again", None).await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

#[test]
fn a_worker_waits_for_a_writable_receipt_without_spending_a_retry() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let receipt = folder_of(&bed.desk.state).join("starts").join(start.key());
    std::fs::create_dir_all(&receipt).unwrap();
    let error = mission_receipts::prepare(bed.home.path(), &start.key()).unwrap_err();
    let reason = mission_receipts::start_error(&error);
    for _ in 0..2 {
        let news = bed.desk.carry_out(&start, bed.clock());
        assert!(matches!(&news, News::Pane { pane: Pane::Stuck(why), .. } if why == &reason));
        bed.desk.hear(news, bed.clock());
    }
    assert!(bed.panes().is_empty());
    assert_eq!(bed.worker(&id).failed, 0);
    assert_eq!(bed.log(&id, EntryKind::Problem).len(), 1);
    std::fs::remove_dir(receipt).unwrap();
    bed.wait(60);
    assert_eq!(bed.panes(), [start.key()]);
    assert_eq!(bed.worker(&id).stage, Stage::Open);
}

// [missions.wait]
#[test]
fn a_worker_waits_for_a_login_and_starts_by_itself() {
    // The one login with room can be billed per token. That is for the person.
    let mut full = ready(Family::Opus, Effort::Max);
    full.models[0].room = vapor_proto::home::Room::UsedUp { until: None };
    for (models, who) in [
        (vec![], "login"),
        (vec![full], "login that a worker may use"),
    ] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        bed.stand.world().used_up = models.is_empty();
        bed.stand.world().models = models;
        let waits = says("w1 waits for Opus.", T0 + DAY, json!([]));
        bed.clients([says("w1 has it.", T0 + DAY, hire()), waits]);
        for _ in 0..20 {
            bed.wait(120);
        }
        let problem =
            format!("w1 can't start yet: No {who} has room for Opus. Vapor keeps trying.");
        assert_eq!(bed.log(&id, EntryKind::Problem), [problem]);
        assert_eq!((bed.turns().len(), bed.panes().len()), (2, 0));
        bed.stand.world().used_up = false;
        bed.stand.world().models.clear();
        bed.wait(30);
        assert_eq!((bed.turns().len(), bed.panes().len()), (2, 1));
    }
}

// [missions.wait]
#[test]
fn a_separate_refresh_failure_cannot_explain_a_shared_workers_limit() {
    let bed = Bed::new();
    let mut rows = bed.stand.logins();
    assert_eq!(rows.len(), 2);
    rows[1].set_sharing(vapor_proto::Sharing::Separate);
    let failed = bed.desk.state.usage_trouble();
    failed.note([(rows[1].id.clone(), "failed".into())].into(), None);
    assert!(failed.refresh_failures(bed.desk.state.host_id())(&rows[1]));
    assert!(!bed.desk.worker_refresh_failed(Client::Claude, &rows));
    // The separate login stands in if it is the only local one.
    rows[0].host_id = Some(vapor_proto::HostId("fixture-remote".into()));
    assert!(bed.desk.worker_refresh_failed(Client::Claude, &rows));
    assert!(!bed.desk.worker_refresh_failed(Client::Codex, &rows));
    rows[0].host_id = None;
    rows[1].set_sharing(vapor_proto::Sharing::Kept);
    assert!(bed.desk.worker_refresh_failed(Client::Claude, &rows));
}

// [missions.wait] A missing reading still excludes paid use. It must
// not be reported as spent quota, or leak a provider's diagnostic.
#[test]
fn a_worker_reports_a_failed_refresh_then_resumes_on_its_own() {
    let mut full = ready(Family::Opus, Effort::Max);
    full.models[0].room = vapor_proto::home::Room::UsedUp { until: None };
    for models in [vec![], vec![full]] {
        let bed = Bed::new();
        let id = bed.start("Uploads");
        bed.stand.world().used_up = models.is_empty();
        bed.stand.world().models = models;
        let trouble = bed.desk.state.usage_trouble();
        trouble.note(
            [(
                AccountId("claude:a".into()),
                "private provider details".into(),
            )]
            .into(),
            None,
        );
        let waits = says("Check usage.", T0 + DAY, json!([]));
        bed.clients([says("w1 has it.", T0 + DAY, hire()), waits]);
        for _ in 0..20 {
            bed.wait(120);
        }
        let problems = bed.log(&id, EntryKind::Problem);
        assert_eq!(problems.len(), 1);
        assert!(
            problems[0].contains("couldn't refresh usage"),
            "{problems:?}"
        );
        assert!(!problems[0].contains("private provider details"));
        assert!(!problems[0].contains("has room"));
        assert!(bed.panes().is_empty());
        trouble.note(Default::default(), None);
        bed.stand.world().used_up = false;
        bed.stand.world().models.clear();
        bed.wait(30);
        assert_eq!(bed.panes().len(), 1);
    }
}

fn ready(family: Family, level: Effort) -> ModelRow {
    ModelRow {
        client: family.client(),
        models: vec![vapor_proto::home::Model {
            family,
            name: None,
            cost: None,
            release: None,
            newest: None,
            order: vec!["one".into()],
            by_effort: Vec::new(),
            efforts: vec![level],
            room: vapor_proto::home::Room::Ready,
        }],
    }
}

// [missions.any-client]
#[test]
fn a_worker_looks_on_every_client_before_accepting_less() {
    let opus = Started::new(Family::Opus, Some(Effort::Max));
    let sonnet = ready(Family::Sonnet, Effort::Max);
    let mut astra = ready(Family::Astra, Effort::Max);
    let full = Started::new(Family::Astra, Some(Effort::Max));
    assert_eq!(weaker_notice(&opus, Quality::Best, &full, &[]), None);
    let reduced = Started::new(Family::Opus, Some(Effort::High));
    let notice = weaker_notice(&opus, Quality::Best, &reduced, &[]).unwrap();
    assert!(
        notice.contains("high") && notice.contains("max"),
        "{notice}"
    );
    let pick = |rows: &[ModelRow], allowed: &[Family]| {
        available_worker(&opus, Quality::Best, &opus, rows, allowed).family
    };
    assert_eq!(pick(&[sonnet.clone(), astra.clone()], &[]), Family::Astra);
    let neon = ready(Family::Neon, Effort::Xhigh);
    assert_eq!(
        pick(&[ready(Family::Opus, Effort::High), neon], &[]),
        Family::Neon
    );
    // The rows have Codex before Antigravity.
    let gemini = ready(Family::Neon, Effort::Xhigh);
    assert_eq!(pick(&[astra.clone(), gemini.clone()], &[]), Family::Astra);
    // It never gets a smaller model, or less effort elsewhere, unless the person listed it.
    let less = ready(Family::Astra, Effort::High);
    assert_eq!(pick(&[less.clone(), gemini], &[]), Family::Neon);
    assert_eq!(pick(&[less], &[]), Family::Opus);
    astra.models[0].room = vapor_proto::home::Room::UsedUp { until: None };
    let rows = [sonnet.clone(), astra, ready(Family::Sol, Effort::Max)];
    assert_eq!(pick(&rows, &[]), Family::Opus);
    let listed = [Family::Opus, Family::Sonnet];
    assert_eq!(pick(&rows, &listed), Family::Sonnet);
    // Waiting for Opus is the only choice the person left.
    assert_eq!(pick(&[sonnet], &[Family::Opus]), Family::Opus);
    let excluded = [
        ready(Family::Fable, Effort::Max),
        ready(Family::Local, Effort::Max),
    ];
    assert_eq!(pick(&excluded, &[]), Family::Opus);
}

// [missions.wait]
/// Without its name, the wrapper takes no login that is billed per token.
#[test]
fn a_mission_names_a_login_billed_per_token() {
    for (login, named) in [("claude:b", true), ("a subscription", false)] {
        let bed = Bed::new();
        let mut opus = ready(Family::Opus, Effort::Max);
        opus.models[0].order = vec![login.into()];
        bed.stand.world().models = vec![opus];
        let worker = bed.worker(&bed.works("Uploads"));
        let task = bed.stand.state.get_task(&worker.session.unwrap()).unwrap();
        let first = task.facets.get(FIRST_LOGIN);
        assert_eq!(first, named.then(|| json!(login)).as_ref());
    }
}

// The person can change the list while a worker waits.
#[test]
fn a_worker_never_starts_on_a_model_that_isnt_allowed_any_more() {
    let opus = Started::new(Family::Opus, Some(Effort::Max));
    let mut astra = ready(Family::Astra, Effort::Max);
    astra.models[0].room = vapor_proto::home::Room::UsedUp { until: None };
    let rows = [ready(Family::Opus, Effort::Max), astra];
    let pick =
        |allowed: &[Family]| available_worker(&opus, Quality::Best, &opus, &rows, allowed).family;
    // It waits for Astra, although Opus has room.
    assert_eq!(pick(&[Family::Astra]), Family::Astra);
    assert_eq!(pick(&[Family::Astra, Family::Opus]), Family::Opus);
    assert_eq!(pick(&[]), Family::Opus);
}

// [missions.any-client]
#[test]
fn a_worker_moves_only_to_a_client_with_a_model_that_its_mission_allows() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    let wrapper = SessionId("wrapper".into());
    let its = wrapper.clone();
    bed.stand.change(&session, |t| t.session_id = Some(its));
    let state = bed.stand.state.clone();
    let login = |id: &str, provider| {
        let window = vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(1_000),
            resets_at_secs: Some(DaemonState::now_secs() + 90_000),
            window_secs: 604_800,
        };
        let usage = vapor_proto::UsageSnapshot {
            observed_at_secs: DaemonState::now_secs(),
            weekly: Some(window),
            ..Default::default()
        };
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(usage),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    };
    let full = AccountId("claude:full".into());
    for row in [
        login(&full.0, ProviderKind::Claude),
        login("codex:work", ProviderKind::Codex),
    ] {
        let saved = bed.stand.tokio.block_on(state.upsert_account(row));
        saved.unwrap();
    }
    // The worker is on one client, and its wrapper asks for a login of one.
    let moves = |from, provider| {
        bed.stand.change(&session, |t| t.provider = from);
        let request = vapor_proto::AcquireLeaseRequest {
            session_id: wrapper.clone(),
            host_id: state.host_id().clone(),
            provider,
            tier: vapor_proto::ModelTier::Standard,
            exclude_accounts: vec![full.clone()],
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        };
        let tokio = &bed.stand.tokio;
        let lease = tokio.block_on(state.acquire_lease(request)).unwrap()?;
        tokio.block_on(state.release_lease(lease.token)).unwrap();
        Some(lease.account_id.0)
    };
    let allow = |models: &[Family]| {
        let edit = vapor_proto::missions::Edit {
            models: Some(models.to_vec()),
            ..Default::default()
        };
        let db = bed.db();
        db.edit_mission(&id, &edit, Author::Person, None, bed.now())
            .unwrap();
    };
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    let there = Some("codex:work".to_owned());
    assert_eq!(moves(claude, claude), there);
    allow(&[Family::Opus]);
    assert_eq!(moves(claude, claude), None);
    // Some wrappers ask for the other client by its name.
    assert_eq!(moves(claude, codex), None);
    // Where it is, it can go on, whatever the list says.
    assert_eq!(moves(codex, codex), there);
    allow(&[Family::Opus, Family::Astra]);
    assert_eq!(moves(claude, claude), there);
    // It goes back only to a model that is allowed.
    let closed = || match bed
        .stand
        .tokio
        .block_on(closed_to(&state, &wrapper, None, bed.now()))
    {
        crate::missions::WorkerLogins::Except(closed) => closed,
        _ => panic!("ordinary worker"),
    };
    bed.stand.change(&session, |t| t.provider = codex);
    assert!(closed().is_empty());
    allow(&[Family::Astra]);
    assert_eq!(closed(), [full]);
}

#[test]
fn a_weaker_worker_explains_itself_in_the_list_and_once_in_chat() {
    let mut bed = Bed::new();
    bed.stand.world().models = vec![ready(Family::Sonnet, Effort::Max)];
    let id = bed.start("Uploads");
    let listed = vapor_proto::missions::Edit {
        models: Some(vec![Family::Opus, Family::Sonnet]),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &listed, Author::Person, None, bed.now())
        .unwrap();
    bed.clients([says("w1 has it.", bed.now() + DAY, hire())]);
    bed.wait(120);
    bed.wait(30);
    let worker = bed.worker(&id);
    assert_eq!(worker.model, Family::Sonnet);
    let task = bed
        .stand
        .state
        .get_task(worker.session.as_deref().unwrap())
        .unwrap();
    assert_eq!(Started::of(&task).unwrap().family, Family::Sonnet);
    let list = missions::read(&bed.stand.state, &[], &[]);
    let line = &list.iter().find(|m| m.id == id).unwrap().status;
    assert!(line.contains("Sonnet") && line.contains("Opus"), "{line}");
    // Knowing the notice key cannot send a message to a worker.
    let key = format!("mission/{id}/weaker");
    let wrong = vapor_store::landings::InboxPut {
        id: &key,
        session: worker.session.as_deref().unwrap(),
        wrapper_session: "worker-wrapper",
        text: "Wrong recipient.",
        source: "mission",
    };
    assert!(!bed.db().inbox_put(&wrong, bed.now()).unwrap());
    // The chat had no wrapper to take the message. It gets one after a restart.
    bed.restart();
    let chat = format!("{id}-chat");
    bed.stand.change(&chat, |t| {
        t.session_id = Some(SessionId("chat-wrapper".into()))
    });
    bed.run();
    let set = |act| {
        bed.db()
            .set_mission(&bed.desk.state.host_id().0, &id, act, bed.now())
            .unwrap()
    };
    let claim = || {
        bed.db()
            .inbox_claim("chat-wrapper", DaemonState::now_secs())
            .unwrap()
    };
    set(MissionAct::Pause);
    assert_eq!(claim(), None);
    set(MissionAct::Resume);
    let (claimed, text) = claim().expect("a notice for the chat");
    assert_eq!(claimed, key);
    assert!(text.contains("Sonnet") && text.contains("Opus"), "{text}");
    assert!(
        bed.db()
            .inbox_settle("chat-wrapper", &key, "sent", DaemonState::now_secs())
            .unwrap()
    );
    bed.restart();
    bed.run();
    assert_eq!(
        bed.db()
            .inbox_claim("chat-wrapper", DaemonState::now_secs())
            .unwrap(),
        None
    );
}

// A manager that names no level leaves it to the person's own one.
#[test]
fn a_worker_without_a_level_runs_at_the_persons_level() {
    use vapor_proto::home::{Choice, Target};

    let bed = Bed::new();
    let best = Choice {
        openrouter_model: None,
        target: Target::Model(Family::Opus),
        effort: Some(Effort::Max),
        ultra: false,
        folder: None,
        login: None,
    };
    let saved = crate::home::models::set_default(&bed.stand.state, best);
    bed.stand.tokio.block_on(saved).unwrap();
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    let task = bed.stand.state.get_task(&session).unwrap();
    let started = Started::of(&task).unwrap();
    let want = (Family::Opus, Some(Effort::Max));
    assert_eq!((started.family, started.effort), want);
}

#[test]
fn a_worker_inherits_ultra_only_from_the_mission() {
    use vapor_proto::home::{Choice, Target};

    for on in [false, true] {
        let bed = Bed::new();
        let saved = Choice {
            openrouter_model: None,
            target: Target::Model(Family::Opus),
            effort: Some(Effort::Max),
            ultra: !on,
            folder: None,
            login: None,
        };
        let save = crate::home::models::set_default(&bed.stand.state, saved);
        bed.stand.tokio.block_on(save).unwrap();
        let id = bed.start("Uploads");
        bed.stand.change(&format!("{id}-chat"), |task| {
            let mut start = Started::new(Family::Opus, Some(Effort::Xhigh));
            start.ultra = Some(on);
            task.facets.insert(Started::FACET.into(), json!(start));
        });
        let mut actions = hire();
        actions[0]["model"] = json!("astra");
        actions[0]["client"] = json!("codex");
        actions[0]["effort"] = json!("low");
        bed.clients([says("w1 has it.", T0 + DAY, actions)]);
        bed.wait(120);
        bed.wait(30);
        let session = bed.worker(&id).session.unwrap();
        let task = bed.stand.state.get_task(&session).unwrap();
        let started = Started::of(&task).unwrap();
        assert_eq!(started.effort, Some(Effort::Xhigh));
        assert_eq!(bed.worker(&id).effort, started.effort);
        assert_eq!(started.ultra == Some(true), on);
    }
}

#[test]
fn a_worker_can_think_harder_but_cannot_switch_on_ultra() {
    let low = Started::new(Family::Opus, Some(Effort::Low));
    for (named, wanted) in [
        (None, Effort::Medium),
        (Some(Effort::Low), Effort::Medium),
        (Some(Effort::High), Effort::High),
        (Some(Effort::Ultra), Effort::Medium),
        (Some(Effort::Persistent), Effort::Medium),
    ] {
        let worker = worker_start(&low, Quality::Best, Family::Astra, named);
        assert_eq!(worker.effort, Some(wanted));
        assert_ne!(worker.ultra, Some(true));
        assert!(!worker.persistent);
    }
    let best = Started::new(Family::Opus, None);
    let neon = worker_start(&best, Quality::Best, Family::Neon, None);
    assert_eq!(neon.effort, Some(Effort::Xhigh));
    let opus = worker_start(&best, Quality::Balanced, Family::Opus, None);
    assert_eq!(opus.effort, Some(Effort::Medium));
    let local = Started::new(Family::Local, None);
    assert_eq!(
        worker_start(&local, Quality::Best, Family::Local, None),
        local
    );
}

#[test]
fn the_end_of_a_turn_counts_although_no_daemon_heard_of_it() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    bed.writes(&worker, &[], "The test passes.");
    // Vapor looks for a conversation that wasn't there once a minute.
    bed.wait(60);
    bed.wait(119);
    assert_eq!(bed.log(&id, EntryKind::Result), [""; 0], "it may go on");
    bed.wait(1);
    assert_eq!(bed.log(&id, EntryKind::Result), ["The test passes."]);
}

#[test]
fn a_turn_isnt_over_while_its_agents_work_in_the_background() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let call = json!({"type": "tool_use", "id": "call_1", "name": "Agent", "input": {}});
    let launched = json!({"type": "tool_result", "tool_use_id": "call_1", "content": "Launched."});
    let launch = [
        json!({"type": "assistant",
            "message": {"id": "msg_1", "role": "assistant", "content": [call]}}),
        json!({"type": "user", "message": {"role": "user", "content": [launched]},
            "toolUseResult": {"status": "async_launched", "agentId": "agent-42"}}),
    ];
    bed.writes(&worker, &launch, "A reviewer looks at it.");
    bed.stand
        .change(&worker, |task| task.state = TaskState::Idle);
    bed.wait(60);
    bed.wait(14 * 60);
    assert_eq!(bed.log(&id, EntryKind::Result), [""; 0]);
    // What still runs after so much silence is a server.
    bed.wait(60);
    assert_eq!(bed.log(&id, EntryKind::Result), ["A reviewer looks at it."]);
}

#[test]
fn three_managers_think_at_a_time_and_none_begins_while_an_update_waits() {
    let bed = Bed::new();
    let ids: Vec<_> = ["A", "B", "C", "D"].map(|title| bed.start(title)).into();
    *lock(&bed.stand.now) += 120;
    let begin = || {
        let tasks = bed.desk.look(bed.clock()).unwrap();
        let thinks = |task: &Task| matches!(task, Task::Think { .. });
        tasks.into_iter().filter(thinks).collect::<Vec<_>>()
    };
    let first = begin();
    assert_eq!(first.len(), 3);
    assert_eq!(crate::missions::turns(&bed.desk.state), 3);
    crate::missions::hold(&bed.desk.state, true);
    for task in first {
        let news = bed.desk.carry_out(&task, bed.clock());
        bed.desk.hear(news, bed.clock());
    }
    assert_eq!(begin().len(), 0);
    assert_eq!(crate::missions::turns(&bed.desk.state), 0);
    crate::missions::hold(&bed.desk.state, false);
    assert_eq!(begin().len(), 1);
    let left = |id: &String| bed.mission(id).1.turn.is_some();
    assert_eq!(ids.iter().filter(|id| left(id)).count(), 1);
}

fn repository(bed: &Bed) -> PathBuf {
    let app = bed.home.path().join("work");
    std::fs::create_dir_all(&app).unwrap();
    git(&app, &["init", "-q", "--template=", "-b", "main"]);
    git(&app, &["commit", "-qm", "Start", "--allow-empty"]);
    app
}

// [missions.stop]
#[test]
fn automatic_starts_wait_until_the_old_missions_can_be_read() {
    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    let _pending = bed.pending_start();
    let other = bed.start("Downloads");
    *lock(&bed.stand.now) += 120;
    let running = bed.stand.world().running.clone();
    let turns = bed.turns();

    // The person paused Uploads in the previous version. Its worker is
    // still ready to start here, and Downloads is due for a manager turn.
    let state = &bed.desk.state;
    let sql = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    sql.execute_batch(include_str!("../../../vapor-store/src/old_tables.sql"))
        .unwrap();
    let paused = json!({"mission": {"id": id, "status": "paused", "revision": 2}});
    sql.execute(
        "INSERT INTO mission_records(id,host,project,data) VALUES(?1,?2,'books',?3)",
        [&id, &state.host_id().0, &paused.to_string()],
    )
    .unwrap();
    sql.execute_batch("ALTER TABLE mission_records RENAME COLUMN data TO unreadable")
        .unwrap();
    bed.restart();

    let db = bed.db();
    let mut clock = bed.clock();
    clock.awake = Duration::ZERO;
    let waiting = |clock| {
        assert!(bed.desk.look(clock).unwrap().is_empty());
        assert_eq!(bed.stand.world().running, running);
        assert_eq!(bed.turns(), turns);
        assert!(bed.panes().is_empty());
    };
    waiting(clock);
    assert_eq!(db.needs_you_count().unwrap(), 0);
    clock.awake = Clock::read().awake + Duration::from_secs(60);
    waiting(clock);
    let notices = db.needs_you().unwrap();
    assert_eq!(notices.len(), 1);
    let warning = &notices[0];
    assert!(
        warning
            .content
            .body
            .as_deref()
            .unwrap()
            .contains("Nothing is lost")
    );
    clock.awake += Duration::from_secs(60);
    waiting(clock);
    assert_eq!(db.needs_you_count().unwrap(), 1);
    assert_eq!(db.needs_you().unwrap()[0].id, warning.id);

    sql.execute_batch("ALTER TABLE mission_records RENAME COLUMN unreadable TO data")
        .unwrap();
    clock.awake += Duration::from_secs(59);
    waiting(clock);
    clock.awake += Duration::from_secs(1);
    let tasks = bed.desk.look(clock).unwrap();
    assert_eq!(bed.mission(&id).0.status, Status::Paused);
    assert!(!db.needs_you().unwrap().iter().any(|n| n.id == warning.id));
    assert!(
        tasks
            .iter()
            .any(|task| matches!(task, Task::Think { mission, .. } if mission == &other))
    );
    for task in tasks {
        let news = bed.desk.carry_out(&task, clock);
        bed.desk.hear(news, clock);
    }
    assert_eq!(bed.turns().len(), turns.len() + 1);
    assert!(bed.panes().is_empty());
    assert_eq!(bed.stand.world().running, running);
}

/// An update knows one more stage of a worker. It is rolled back, and comes again.
#[test]
fn a_mission_that_an_older_vapor_couldnt_read_goes_on_or_asks_the_person() {
    use vapor_store::sqlite_ffi::SqliteConn;

    let mut bed = Bed::new();
    let id = bed.works("Uploads");
    let ours = bed.db().managed_mission(&id).unwrap().unwrap().manager;
    let mut newer: Value = serde_json::from_str(&ours).unwrap();
    newer["workers"][0]["stage"] = json!("resting");
    let path = bed.desk.state.database_path().unwrap();
    let write = |manager: &str| {
        let sql = SqliteConn::open_file(&path).unwrap();
        let change = "UPDATE missions SET manager=?1 WHERE id=?2";
        sql.execute(change, &[manager.into(), id.as_str().into()])
            .unwrap();
    };
    let turns = bed.turns();
    let original = bed.mission(&id).0;
    write(&newer.to_string());
    bed.restart();
    bed.wait(60);
    assert_eq!(bed.mission(&id).0, original);
    assert_eq!(bed.db().needs_you_count().unwrap(), 0);
    // Even when a check falls due, the old version starts nothing.
    *lock(&bed.stand.now) = original.check_at.unwrap();
    let tasks = bed.desk.look(bed.clock()).unwrap();
    assert!(tasks.iter().all(|task| matches!(task, Task::Tidy)));
    assert_eq!(bed.mission(&id).0, original);
    assert_eq!(bed.db().needs_you_count().unwrap(), 1);
    write(&ours);
    bed.restart();
    for _ in 0..3 {
        bed.wait(DAY);
    }
    assert!(bed.turns().len() > turns.len());
    let mission = bed.mission(&id).0;
    let asked = bed.db().needs_you().unwrap();
    assert!(
        mission.status == Status::Active && asked.is_empty(),
        "it stopped for good, and nobody heard of it: {}",
        mission.status_line
    );
}

#[test]
fn an_unreadable_manager_keeps_its_worker_and_folder_across_a_restart() {
    use vapor_store::sqlite_ffi::SqliteConn;

    let mut bed = Bed::new();
    let owner = bed.works("Uploads");
    let session = bed.worker(&owner).session.unwrap();
    let neighbor = bed.start("Downloads");
    let saved = bed.db().managed_mission(&owner).unwrap().unwrap();
    let broken = r#"{"workers":5}"#;
    let sql = SqliteConn::open_file(&bed.desk.state.database_path().unwrap()).unwrap();
    let change = "UPDATE missions SET manager=?1 WHERE id=?2";
    sql.execute(change, &[broken.into(), owner.as_str().into()])
        .unwrap();
    drop(sql);
    bed.restart();

    // Even before the scheduler looks at the owner, its folder is taken.
    let folder = bed.desk.folder(&bed.mission(&neighbor).0, bed.clock());
    assert_eq!(folder, Folder::Shared { taken: true });
    bed.clients([says("w1 has it.", bed.now() + DAY, hire())]);
    bed.run();
    bed.wait(120);
    let blocked = bed.db().managed_mission(&owner).unwrap().unwrap();
    assert_eq!(blocked.manager, broken);
    assert_eq!(blocked.mission, saved.mission);
    let screen = crate::home::missions::read(&bed.desk.state, &[], &[]);
    let shown = screen.iter().find(|m| m.id == owner).unwrap();
    assert_eq!(shown.state, MissionState::Paused);
    assert_eq!(shown.next_check, None);
    assert!(shown.status.contains("can't read"), "{shown:?}");
    assert_eq!(bed.worker(&neighbor).stage, Stage::Queued);

    // A direct request from the chat must not replace the damaged record either.
    let start = Act::Start {
        client: Client::Claude,
        model: Family::Opus,
        effort: None,
        brief: "Check the links.".into(),
    };
    assert!(crate::missions::act(&bed.desk.state, &owner, &Author::Chat, &start).is_err());
    let chat =
        crate::home::missions::fresh_chat(&bed.desk.state, &owner, format!("{owner}-chat-2"));
    let No(_, why) = bed.stand.tokio.block_on(chat).unwrap_err();
    assert!(why.contains("can't read"), "{why}");
    bed.restart();
    bed.wait(479);
    assert_eq!(bed.db().needs_you_count().unwrap(), 0);
    bed.wait(1);
    let notices = bed.db().needs_you().unwrap();
    assert_eq!(notices.len(), 1);
    let warning = &notices[0];
    assert!(warning.content.title.contains("Uploads"));
    assert!(
        warning
            .content
            .body
            .as_deref()
            .unwrap()
            .contains("can't read")
    );
    bed.restart();
    bed.wait(60);
    let notices = bed.db().needs_you().unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].id, warning.id);
    assert_eq!(bed.db().managed_mission(&owner).unwrap().unwrap(), blocked);
    let sessions = bed.db().mission_sessions(&owner).unwrap();
    assert!(sessions.iter().any(|task| task.id == session));
    assert!(bed.stand.world().running.contains(&session));
    assert_eq!(bed.panes(), [format!("{owner}-w1")]);

    // A repair needs neither a restart nor a manual resume.
    let sql = SqliteConn::open_file(&bed.desk.state.database_path().unwrap()).unwrap();
    sql.execute(
        change,
        &[saved.manager.as_str().into(), owner.as_str().into()],
    )
    .unwrap();
    bed.run();
    assert_eq!(bed.db().needs_you_count().unwrap(), 0);
    assert_eq!(bed.mission(&owner).0.status, Status::Active);
    assert_eq!(
        bed.worker(&owner).session.as_deref(),
        Some(session.as_str())
    );
}

#[test]
fn a_worker_keeps_its_real_folder_after_a_mission_edit_and_restart() {
    use vapor_proto::missions::Edit;

    let mut bed = Bed::new();
    let owner = bed.works("Uploads");
    let worker = bed.worker(&owner).session.unwrap();
    let original = bed.home.path().join("work");
    let alias = bed.home.path().join("alias");
    std::os::unix::fs::symlink(&original, &alias).unwrap();
    let moved = bed.home.path().join("elsewhere");
    std::fs::create_dir(&moved).unwrap();
    let neighbor = bed.start("Downloads");
    let edit = |id: &str, path: &Path| {
        let edit = Edit {
            folder: Some(path.to_string_lossy().into()),
            ..Edit::default()
        };
        bed.db()
            .edit_mission(id, &edit, Author::Person, None, bed.now())
            .unwrap();
    };
    edit(&neighbor, &alias);
    assert_eq!(
        bed.desk.folder(&bed.mission(&neighbor).0, bed.clock()),
        Folder::Shared { taken: true }
    );
    // Give the waiting mission the earlier check, regardless of the random
    // mission IDs. It will see the owner before the owner records the close.
    bed.wait(1);
    edit(&owner, &moved);
    let third = bed.start("Web");
    edit(&third, &moved);
    bed.restart();
    let start = Act::Start {
        client: Client::Claude,
        model: Family::Opus,
        effort: None,
        brief: "Check the links.".into(),
    };
    for id in [&neighbor, &third] {
        crate::missions::act(&bed.desk.state, id, &Author::Chat, &start).unwrap();
    }
    bed.run();
    assert_eq!(bed.worker(&neighbor).stage, Stage::Queued);
    assert_eq!(bed.worker(&third).stage, Stage::Open);
    bed.close(&worker);
    bed.run();
    assert!(!bed.worker(&owner).holds_place());
    assert_eq!(bed.worker(&neighbor).stage, Stage::Open);
    assert_eq!(
        bed.panes(),
        [worker, format!("{third}-w1"), format!("{neighbor}-w1")]
    );
}

#[test]
fn a_worker_keeps_the_shared_folder_when_its_log_becomes_unreadable() {
    let mut bed = Bed::new();
    let owner = bed.works("Uploads");
    let neighbor = bed.start("Downloads");
    let folder = |id: &str| bed.desk.folder(&bed.mission(id).0, bed.clock());
    assert_eq!(folder(&owner), Folder::Shared { taken: false });
    assert_eq!(folder(&neighbor), Folder::Shared { taken: true });

    // An empty mission ID leaves an author that Vapor can't read.
    let entry = vapor_store::missions::NewEntry {
        author: Author::Mission(String::new()),
        kind: EntryKind::Message,
        text: "Check the downloads too.".into(),
        session: None,
        key: None,
    };
    bed.db().add_to_mission(&owner, &entry, bed.now()).unwrap();
    bed.restart();
    assert!(bed.db().managed_mission(&owner).is_err());

    // The other manager can plan work, but its worker must wait for the folder.
    bed.clients([says("w1 has it.", bed.now() + DAY, hire())]);
    bed.wait(120);
    assert_eq!(bed.worker(&neighbor).stage, Stage::Queued);
    assert_eq!(bed.panes(), [format!("{owner}-w1")]);

    let elsewhere = bed.home.path().join("downloads");
    std::fs::create_dir(&elsewhere).unwrap();
    let edit = vapor_proto::missions::Edit {
        folder: Some(elsewhere.to_string_lossy().into()),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&neighbor, &edit, Author::Person, None, bed.now())
        .unwrap();
    bed.run();
    assert_eq!(
        bed.panes(),
        [format!("{owner}-w1"), format!("{neighbor}-w1")]
    );
    let session = bed.worker(&neighbor).session.unwrap();
    let task = bed.desk.state.get_task(&session).unwrap();
    assert_eq!(PathBuf::from(task.cwd), elsewhere);
}

#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn a_failed_git_probe_never_starts_a_worker_in_the_original_folder() {
    let mut bed = Bed::new();
    let app = repository(&bed);
    let id = bed.start("Uploads");
    let start = bed.pending_start();

    // Git stops recognizing the repository after the scheduler allowed a worktree.
    let head = app.join(".git/HEAD");
    let saved = app.join(".git/saved");
    std::fs::rename(&head, &saved).unwrap();
    let news = bed.desk.carry_out(&start, bed.clock());
    assert!(
        matches!(
            &news,
            News::Pane {
                pane: Pane::Stuck(_),
                ..
            }
        ),
        "{news:?}"
    );
    bed.desk.hear(news, bed.clock());
    assert!(bed.panes().is_empty());

    // Even without the first probe in memory, an unreadable repository must wait.
    bed.restart();
    bed.wait(60);
    assert!(bed.panes().is_empty());
    std::fs::rename(saved, head).unwrap();
    bed.wait(60);
    assert_eq!(bed.panes(), [start.key()]);
    let session = bed.worker(&id).session.unwrap();
    let task = bed.stand.state.get_task(&session).unwrap();
    let copy = PathBuf::from(task.cwd);
    assert!(copy != app && copy.join(".git").is_file());
}

// [shepherd.disk]
#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn a_worktree_waits_across_restart_and_retries_on_the_same_branch() {
    use vapor_proto::home::{DiskAction, HomeReply, HomeRequest};
    let mut bed = Bed::new();
    let app = repository(&bed);
    let id = bed.start("Uploads");
    let start = bed.pending_start();
    let watch = |bed: &Bed, action| {
        let reply = bed.stand.tokio.block_on(crate::home::carry_out(
            &bed.stand.state,
            HomeRequest::DiskWatch { action },
        ));
        assert!(matches!(reply, HomeReply::DiskWatch { .. }), "{reply:?}");
    };
    let reserve = |bed: &Bed, bytes| {
        watch(
            bed,
            DiskAction::Watch {
                directory: bed.home.path().to_str().unwrap().into(),
                reserve_bytes: bytes,
                recover_bytes: bytes + 1,
            },
        );
    };
    bed.stand
        .tokio
        .block_on(crate::home::missions::set_shepherd(&bed.stand.state, true))
        .unwrap();
    reserve(&bed, u64::MAX - 1);
    let news = bed.desk.carry_out(&start, bed.clock());
    assert!(
        matches!(&news, News::Pane { pane: Pane::Stuck(why), .. } if why.contains("reserve")),
        "{news:?}"
    );
    bed.desk.hear(news, bed.clock());
    bed.restart();
    bed.stand.world().models = vec![ready(Family::Sol, Effort::Low)];
    bed.clients([says("w1 waits for space.", T0 + DAY, json!([]))]);
    bed.wait(120);
    assert!(!bed.panes().contains(&start.key()));
    assert!(git(&app, &["branch", "--list", &format!("vapor/{id}/w1")]).is_empty());
    assert_eq!(bed.log(&id, EntryKind::Problem).len(), 1);

    watch(&bed, DiskAction::Pause);
    reserve(&bed, 1);
    bed.wait(120);
    let session = bed.worker(&id).session.unwrap();
    let copy = PathBuf::from(bed.stand.state.get_task(&session).unwrap().cwd);
    assert!(copy != app && copy.join(".git").is_file());
    assert!(bed.panes().contains(&start.key()));
}

#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn a_worker_waits_until_git_works_again_and_the_log_says_so_once() {
    let bed = Bed::new();
    let app = repository(&bed);
    let (head, saved) = (app.join(".git/HEAD"), app.join(".git/saved"));
    std::fs::rename(&head, &saved).unwrap();
    let id = bed.start("Uploads");
    let waits = says("w1 waits for Git.", T0 + DAY, json!([]));
    bed.clients([says("w1 has it.", T0 + DAY, hire()), waits]);
    for _ in 0..20 {
        bed.wait(120);
    }
    let said = bed.log(&id, EntryKind::Problem);
    let words = "w1 can't start yet: git rev-parse: fatal: not a git repository";
    assert!(said.len() == 1 && said[0].starts_with(words), "{said:?}");
    assert_eq!((bed.turns().len(), bed.panes().len()), (2, 0));
    // The mission doesn't lack usage.
    let (mission, manager) = bed.mission(&id);
    let shown = vapor_core::missions::shown(&mission, &manager, false, |_| None);
    assert_eq!(shown, MissionState::Resting);

    std::fs::rename(saved, head).unwrap();
    bed.wait(60);
    let session = bed.worker(&id).session.unwrap();
    let copy = PathBuf::from(bed.stand.state.get_task(&session).unwrap().cwd);
    assert!(copy != app && copy.join(".git").is_file());
}

// [missions.reads-only]
#[test]
fn narrowing_the_mission_does_not_give_the_manager_the_workers_old_root() {
    let bed = Bed::new();
    let app = repository(&bed);
    let web = app.join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index"), "Page").unwrap();
    git(&app, &["add", "web"]);
    git(&app, &["commit", "-qm", "Add a page"]);
    let id = bed.works("Uploads");
    let edit = vapor_proto::missions::Edit {
        folder: Some(web.to_string_lossy().into()),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    bed.wait(60);
    assert_eq!(bed.turns().len(), 2);
    assert_eq!(bed.stand.world().open, [web]);
}

#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn an_ignored_report_keeps_the_workers_copy_after_the_merge_and_the_log_says_where() {
    let bed = Bed::new();
    let app = repository(&bed);
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let task = bed.stand.state.get_task(&worker).unwrap();
    let copy = PathBuf::from(&task.cwd);
    assert!(copy != app && copy.join(".git").exists());
    let said = bed.stand.world().said.last().unwrap().1.clone();
    assert!(said.contains(&format!("vapor/{id}/w1")), "{said}");

    std::fs::write(copy.join("a.txt"), "new\n").unwrap();
    std::fs::write(copy.join(".gitignore"), "build/\n").unwrap();
    git(&copy, &["add", "-A"]);
    git(&copy, &["commit", "-qm", "Add a"]);
    bed.finish(&worker, "Done.");
    let end = json!([{"do": "stop", "session": "w1"}]);
    bed.clients([says("w1 is done.", bed.now() + DAY, end)]);
    bed.wait(60);
    assert_eq!(bed.stand.world().open, [app.clone(), copy.clone()]);
    bed.wait(600);
    assert!(copy.exists(), "its work isn't merged");
    // An earlier warning about the merge must not hide the ignored report.
    let build = copy.join("build");
    std::fs::create_dir(&build).unwrap();
    let report = build.join("results.pdf");
    std::fs::write(&report, "only copy").unwrap();
    git(&app, &["merge", "-q", &format!("vapor/{id}/w1")]);
    bed.wait(600);
    bed.wait(600);
    assert_eq!(std::fs::read_to_string(&report).unwrap(), "only copy");
    let notes = bed.log(&id, EntryKind::Note);
    let kept: Vec<_> = notes
        .iter()
        .filter(|line| line.contains("Git ignores"))
        .collect();
    assert_eq!(kept.len(), 1, "{notes:?}");
    // Joining Git's empty prefix at the repository root gives the worker's
    // folder a trailing slash. The directory listing used for cleanup has none.
    let worktree: PathBuf = copy.components().collect();
    assert!(kept[0].contains(&format!("{worktree:?}")), "{kept:?}");
    assert!(kept[0].contains("Git ignores \"build/"), "{kept:?}");
    std::fs::remove_file(report).unwrap();
    std::fs::remove_dir(build).unwrap();
    bed.wait(600);
    assert!(!copy.exists());
}

// [shepherd.disk] A retired worker's ignored test output keeps the checkout too.
#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn tidy_rechecks_a_merged_copy_after_the_manager_forgets_the_worker() {
    let mut bed = Bed::new();
    let app = repository(&bed);
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    let task = bed.stand.state.get_task(&session).unwrap();
    let copy = PathBuf::from(&task.cwd);
    let branch = format!("vapor/{id}/w1");
    std::fs::write(copy.join(".gitignore"), ".test/\n").unwrap();
    git(&copy, &["add", ".gitignore"]);
    git(&copy, &["commit", "-qm", "Work"]);
    bed.finish(&session, "Done.");
    let end = json!([{"do": "stop", "session": "w1"}]);
    bed.clients([says("Done.", bed.now() + DAY, end)]);
    bed.wait(60);

    // A long mission drops ended workers from the manager's bounded list.
    let db = bed.desk.state.database_path().unwrap();
    vapor_store::sqlite_ffi::open_raw_for_tests(db)
        .unwrap()
        .execute(
            "UPDATE missions SET manager=json_set(manager,'$.workers',json('[]')) WHERE id=?1",
            [id.as_str()],
        )
        .unwrap();
    bed.restart();
    assert!(bed.mission(&id).1.workers.is_empty());
    bed.desk.tidy(bed.now());
    assert!(copy.exists(), "unmerged work");
    git(&app, &["merge", "-q", &branch]);
    bed.stand.change(&session, |t| t.state = TaskState::Working);
    bed.desk.tidy(bed.now());
    assert!(copy.exists(), "the session reopened");
    bed.stand.change(&session, |t| {
        t.state = TaskState::Exited;
        t.facets.remove(FACET);
    });
    bed.desk.tidy(bed.now());
    assert!(
        copy.exists(),
        "a matching name alone cannot prove ownership"
    );
    bed.stand.change(&session, |t| {
        t.facets = task.facets.clone();
        t.facets
            .insert(vapor_proto::LANDING_FACET.into(), json!({}));
    });
    bed.desk.tidy(bed.now());
    assert!(
        copy.exists(),
        "a broken landing cannot become a local merge"
    );
    // A path can start in the worker's copy and resolve to the main checkout.
    let mut elsewhere = copy.clone();
    for _ in copy.strip_prefix(bed.home.path()).unwrap().components() {
        elsewhere.push("..");
    }
    elsewhere.push("work");
    assert_eq!(
        elsewhere.canonicalize().unwrap(),
        app.canonicalize().unwrap()
    );
    bed.stand.change(&session, |t| {
        t.facets = task.facets.clone();
        t.cwd = elsewhere.to_string_lossy().into();
    });
    bed.desk.tidy(bed.now());
    assert!(copy.exists(), "the session worked in a different folder");
    bed.stand.change(&session, |t| t.cwd = task.cwd.clone());
    let mut retry = task.clone();
    retry.id = format!("{session}-2");
    retry.state = TaskState::Failed;
    let state = &bed.stand.state;
    bed.stand.tokio.block_on(state.add_session(retry)).unwrap();
    bed.desk.tidy(bed.now());
    assert!(copy.exists(), "several possible sessions");
    assert!(state.hold_tasks().remove(&format!("{session}-2")));
    let alias = bed.home.path().join("alias");
    std::os::unix::fs::symlink(&copy, &alias).unwrap();
    let mut visitor = task.clone();
    visitor.id = "visitor".into();
    visitor.facets.clear();
    visitor.cwd = alias.to_string_lossy().into();
    visitor.state = TaskState::Working;
    bed.stand
        .tokio
        .block_on(state.add_session(visitor))
        .unwrap();
    bed.desk.tidy(bed.now());
    assert!(copy.exists(), "another session uses a link to the checkout");
    bed.stand.change("visitor", |t| t.state = TaskState::Exited);
    let output = copy.join(".test");
    std::fs::create_dir(&output).unwrap();
    let report = output.join("only-report");
    std::fs::write(&report, "keep").unwrap();
    bed.desk.tidy(bed.now());
    assert_eq!(std::fs::read_to_string(&report).unwrap(), "keep");
    std::fs::remove_file(report).unwrap();
    std::fs::remove_dir(output).unwrap();
    bed.desk.tidy(bed.now());
    assert!(!copy.exists(), "a clean, merged copy can go");
}

// [missions.recover]
#[test]
fn a_worker_whose_merged_worktree_is_gone_gets_one_again_for_its_next_work() {
    let bed = Bed::new();
    let app = repository(&bed);
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let folder = || PathBuf::from(bed.stand.state.get_task(&worker).unwrap().cwd);
    let copy = folder();
    std::fs::write(copy.join("a.txt"), "new\n").unwrap();
    git(&copy, &["add", "-A"]);
    git(&copy, &["commit", "-qm", "Add a"]);
    bed.finish(&worker, "Done.");
    let end = json!([{"do": "stop", "session": "w1"}]);
    bed.clients([says("w1 is done.", bed.now() + DAY, end)]);
    bed.wait(60);
    git(&app, &["merge", "-q", &format!("vapor/{id}/w1")]);
    bed.wait(600);
    assert!(!copy.exists(), "its work is merged");

    let tell = Act::Tell {
        session: "w1".into(),
        text: "Add b too.".into(),
    };
    crate::missions::act(&bed.desk.state, &id, &Author::Chat, &tell).unwrap();
    bed.run();
    assert_eq!(bed.panes().len(), 2, "it opens again");
    let (to, said) = bed.stand.world().said.last().unwrap().clone();
    assert!(to == worker && said.contains("Add b too."), "{to}: {said}");
    assert!(
        folder().join(".git").is_file(),
        "Rex was asked for a pane in {:?}, which is gone",
        folder()
    );
}

#[test]
fn a_worker_in_a_worktree_records_the_missions_folder_and_a_shared_folder_omits_it() {
    let bed = Bed::new();
    let app = repository(&bed);
    let id = bed.works("Uploads");
    let worker = bed.worker(&id).session.unwrap();
    let task = bed.stand.state.get_task(&worker).unwrap();
    assert_ne!(Path::new(&task.cwd), app.as_path());
    assert_eq!(
        vapor_proto::missions::mission_folder(&task),
        Some(app.to_string_lossy().as_ref())
    );

    let shared = Bed::new();
    let plain = shared.home.path().join("work");
    let plain_id = shared.works("Notes");
    let plain_worker = shared.worker(&plain_id).session.unwrap();
    let plain_task = shared.stand.state.get_task(&plain_worker).unwrap();
    assert_eq!(Path::new(&plain_task.cwd), plain.as_path());
    assert_eq!(vapor_proto::missions::mission_folder(&plain_task), None);
}

#[test]
fn a_worker_waits_if_its_subfolder_is_missing_from_the_checkout() {
    let bed = Bed::new();
    let app = repository(&bed);
    let id = bed.start("Uploads");
    // An empty directory exists in the original, but Git won't copy it.
    let folder = app.join("uploads");
    std::fs::create_dir(&folder).unwrap();
    let edit = vapor_proto::missions::Edit {
        folder: Some(folder.to_string_lossy().into()),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    let start = bed.pending_start();
    let news = bed.desk.carry_out(&start, bed.clock());
    assert!(
        matches!(&news, News::Pane { pane: Pane::Stuck(why), .. } if why.contains("uploads")),
        "{news:?}"
    );
    bed.desk.hear(news, bed.clock());
    assert!(bed.panes().is_empty());
    assert_eq!(bed.worker(&id).failed, 0);
}

// [missions.recover]
#[test]
fn a_retry_waits_for_the_saved_folder_even_if_the_mission_has_moved() {
    let bed = Bed::new();
    let id = bed.works("Uploads");
    let session = bed.worker(&id).session.unwrap();
    bed.crash(&session);
    let original = bed.home.path().join("work");
    let moved = bed.home.path().join("elsewhere");
    std::fs::rename(&original, &moved).unwrap();
    let edit = vapor_proto::missions::Edit {
        folder: Some(moved.to_string_lossy().into()),
        ..Default::default()
    };
    bed.db()
        .edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    bed.wait(30);
    assert_eq!(bed.panes().len(), 1);
    assert_eq!(bed.worker(&id).stage, Stage::Queued);
    assert_eq!(bed.worker(&id).failed, 1);
    assert!(
        bed.log(&id, EntryKind::Problem)
            .iter()
            .any(|line| line.contains("work"))
    );

    std::fs::create_dir(&original).unwrap();
    bed.wait(60);
    assert_eq!(bed.panes().len(), 2);
    assert!(bed.stand.world().running.contains(&session));
}

#[test]
fn a_chat_retry_waits_for_its_saved_folder() {
    let bed = Bed::new();
    let id = bed.start("Uploads");
    let chat = bed.mission(&id).0.chat.unwrap();
    let folder = bed.home.path().join("missing");
    bed.stand
        .change(&chat, |task| task.cwd = folder.to_string_lossy().into());
    bed.crash(&chat);
    bed.run();
    assert!(!bed.stand.world().running.contains(&chat));
    std::fs::create_dir(folder).unwrap();
    bed.wait(60);
    assert!(bed.stand.world().running.contains(&chat));
}

/// One turn of a real client, to see by hand whether its installed version takes our options and
/// gives an answer that counts. The mission is made up and lives in a temporary folder, but the
/// turn uses up a little of the login. VAPOR_TEST_TURN is `claude` or `codex`
/// and the folder of its login. VAPOR_TEST_STORY is a file such as this one, in which only the
/// title and the brief must be there:
///
/// ```json
/// {"title": "Slugs", "brief": "…", "files": {"slug.py": "…"}, "person": ["A note."],
///  "workers": [{"brief": "…", "files": {"slug.py": "…"}, "commit": "…", "answer": "Done."}]}
/// ```
#[test]
#[ignore = "uses a real login; set VAPOR_TEST_TURN and VAPOR_TEST_STORY"]
fn a_real_client_takes_a_turn() {
    let set = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let real = set("VAPOR_TEST_TURN");
    let (client, folder) = real.split_once(' ').expect("a client and its folder");
    let story: Value =
        serde_json::from_slice(&std::fs::read(set("VAPOR_TEST_STORY")).unwrap()).unwrap();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let git = |at: &Path, args: &[&str]| {
        let own = ["-c", "user.name=Ada", "-c", "user.email=ada@example.com"];
        let mut git = Command::new("git");
        let done = git.arg("-C").arg(at).args(own).args(args).output();
        assert!(done.unwrap().status.success(), "git {args:?}");
    };
    let commit = |at: &Path, files: &Value, message: &str| {
        for (name, words) in files.as_object().into_iter().flatten() {
            std::fs::write(at.join(name), text(words)).unwrap();
        }
        git(at, &["add", "-A"]);
        git(at, &["commit", "-qm", message, "--allow-empty"]);
    };

    let bed = Bed::new();
    let clock = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    *lock(&bed.stand.now) = clock;
    let providers = [
        ("claude", ProviderKind::Claude),
        ("codex", ProviderKind::Codex),
        ("antigravity", ProviderKind::Antigravity),
    ];
    let mut login = bed.stand.logins().remove(0);
    let meter = |hours: u64, window_secs| QuotaWindow {
        used: BasisPoints(4_000),
        resets_at_secs: Some(clock + hours * 3_600),
        window_secs,
    };
    login.usage = Some(UsageSnapshot {
        observed_at_secs: clock,
        five_hour: Some(meter(3, 18_000)),
        weekly: Some(meter(80, 604_800)),
        groups: Vec::new(),
        earned_reset_available: false,
    });
    // The facts say which models have room for a worker.
    for (name, provider) in providers {
        login.id = AccountId(format!("{name}:known"));
        login.provider = provider;
        let known = bed.stand.state.upsert_account(login.clone());
        bed.stand.tokio.block_on(known).unwrap();
    }
    let app = bed.home.path().join("work");
    std::fs::create_dir_all(&app).unwrap();
    git(&app, &["init", "-q", "-b", "main"]);
    commit(&app, &story["files"], "Start");
    let id = bed.start_with(&text(&story["title"]), text(&story["brief"]));
    let workers = story["workers"].as_array().cloned().unwrap_or_default();
    if !workers.is_empty() {
        let start = |worker: &Value| json!({"do": "start", "client": "claude", "model": "opus", "brief": worker["brief"]});
        let starts = workers.iter().map(start).collect();
        bed.clients([says("The work is under way.", bed.now() + DAY, starts)]);
        bed.wait(120);
        bed.wait(30);
        for (worker, its) in bed.mission(&id).1.workers.iter().zip(&workers) {
            let session = worker.session.clone().expect("a session");
            let task = bed.stand.state.get_task(&session).unwrap();
            if its["files"].is_object() {
                commit(Path::new(&task.cwd), &its["files"], &text(&its["commit"]));
            }
            if its["answer"].is_string() {
                bed.writes(&session, &[], &text(&its["answer"]));
                bed.stand
                    .change(&session, |task| task.state = TaskState::Idle);
            }
        }
    }
    for line in story["person"].as_array().into_iter().flatten() {
        let entry = vapor_store::missions::NewEntry {
            author: Author::Person,
            kind: EntryKind::Note,
            text: text(line),
            session: None,
            key: None,
        };
        bed.db().add_to_mission(&id, &entry, bed.now()).unwrap();
    }
    login.provider = match client {
        "claude" => ProviderKind::Claude,
        "codex" => ProviderKind::Codex,
        _ => panic!("The manager needs Claude Code or Codex."),
    };
    login.id = AccountId(format!("{client}:real"));
    login.config_dir = Some(folder.into());
    bed.stand.world().real = Some(login);
    let before = bed.turns().len();
    let began = std::time::Instant::now();
    for _ in 0..20 {
        if bed.turns().len() > before {
            break;
        }
        bed.wait(30);
    }
    let took = began.elapsed().as_secs_f32();
    let (mission, manager) = bed.mission(&id);
    let log = bed.db().mission_log(&id, 1000).unwrap();
    let asked = bed.db().mission_questions(&id).unwrap();
    let asked: Vec<_> = asked.into_iter().map(|q| (q.key, q.question)).collect();
    let said = bed.stand.world().said.clone();
    let shown = json!({
        "took": took, "turns": bed.turns(), "mission": mission, "manager": manager, "log": log,
        "asked": asked, "said": said,
    });
    println!("{}", serde_json::to_string_pretty(&shown).unwrap());
}

fn finished_upload() -> (Bed, String) {
    use vapor_proto::missions::{AutoStop, Edit, ManagerAnswer, StopPolicy};

    let bed = Bed::new();
    let id = bed.start("Uploads");
    let db = bed.db();
    let edit = Edit {
        auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
        ..Edit::default()
    };
    db.edit_mission(&id, &edit, Author::Person, None, bed.now())
        .unwrap();
    *lock(&bed.stand.now) += 120;
    bed.desk.look(bed.clock()).unwrap();
    let turn = bed.mission(&id).1.turn.unwrap().id;
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "Uploaded.".into(),
        next_check: String::new(),
        done: true,
        actions: Vec::new(),
    };
    bed.desk.hear(
        News::Thought {
            mission: id.clone(),
            turn,
            outcome: Some(Outcome::Answer(answer, T0 + DAY)),
        },
        bed.clock(),
    );
    (bed, id)
}

fn late_upload_problem(state: &DaemonState, id: &str) {
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute(
        "INSERT INTO mission_log(mission_id,seq,at,author,kind,text)
         SELECT ?1, max(seq)+1, max(at)+1, 'worker','problem','Upload failed.'
         FROM mission_log WHERE mission_id=?1",
        [id],
    )
    .unwrap();
}

// [missions.stop] A restored manager can reveal an unread report before the next look.
#[test]
fn a_restored_manager_cannot_confirm_a_late_report_before_rechecking() {
    use crate::notifications_v2 as records;
    for late in [true, false] {
        let (bed, id) = finished_upload();
        let db = bed.db();
        let state = &bed.desk.state;
        let saved = db.managed_mission(&id).unwrap().unwrap().manager;
        let raw =
            vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
        if late {
            late_upload_problem(state, &id);
        }
        let change = "UPDATE missions SET manager=?1 WHERE id=?2";
        raw.execute(change, ["[]", id.as_str()]).unwrap();
        records::reconcile_at_start(state).unwrap();
        records::reconcile_at_start(state).unwrap();
        raw.execute(change, [saved.as_str(), id.as_str()]).unwrap();
        assert!(db.mission_record(&id).unwrap().unwrap().done);
        assert!(!db.list_missions(Some(&id), 0).unwrap()[0].mission.done);
        assert!(!db.mission_reviewable(&id, None).unwrap());
        records::reconcile_at_start(state).unwrap();
        assert_eq!(db.mission_record(&id).unwrap().unwrap().done, !late);
        assert_eq!(db.mission_reviewable(&id, None).unwrap(), !late);
    }
}

// [missions.stop] [missions.wait] The clock may retry the startup write after
// the planner has sampled another mission's one-shot wait.
#[test]
fn a_peer_cannot_wake_on_a_result_awaiting_recovery() {
    use crate::notifications_v2 as records;
    use vapor_proto::watches::{Kind, Source, Test};

    let (bed, id) = finished_upload();
    let db = bed.db();
    let observer = bed.start("Report uploads");
    let state = &bed.desk.state;
    let sample = |test, value: &str| {
        let source = Source {
            kind: Kind::Mission,
            target: id.clone(),
            test,
            value: value.into(),
            pointer: String::new(),
            sha256: String::new(),
        };
        crate::missions::observe::sample(
            state,
            &db,
            &bed.mission(&observer).0,
            &source,
            None,
            bed.now(),
        )
        .matched
    };
    let reads = || (sample(Test::Ready, ""), sample(Test::Eq, "done"));
    assert_eq!(reads(), (Some(true), Some(true)));

    // An older daemon saved a late report but left the success in place.
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    late_upload_problem(state, &id);
    raw.execute_batch(
        "CREATE TRIGGER interrupted BEFORE UPDATE OF done ON missions
         WHEN OLD.done=1 AND NEW.done=0
         BEGIN SELECT RAISE(ABORT, 'interrupted recovery'); END;",
    )
    .unwrap();
    let why = records::reconcile_at_start(state).unwrap_err();
    assert!(why.contains("interrupted recovery"), "{why}");
    assert!(db.mission_record(&id).unwrap().unwrap().done);
    let during = reads();
    let paused = sample(Test::Eq, "paused");
    let needs = crate::home::needs::read(state);
    let home = crate::home::missions::read(state, &[], &needs);
    let peer = home.iter().find(|m| m.id == id).unwrap();
    assert_ne!(peer.state, vapor_proto::home::MissionState::Done);
    raw.execute_batch("DROP TRIGGER interrupted").unwrap();
    records::tick(state, records::now()).unwrap();
    assert!(!db.mission_record(&id).unwrap().unwrap().done);
    assert_eq!(reads(), (Some(false), Some(false)));
    assert_eq!(during, (Some(false), Some(false)));
    assert_eq!(paused, sample(Test::Eq, "paused"));
}

// [missions.turn] The new daemon must consult Field even when the manager
// reports success and no worker blocks a stop.
#[test]
fn restarted_mission_rejects_done_without_its_required_replay() {
    use vapor_proto::missions::{AutoStop, Edit, ManagerAnswer, StopPolicy};
    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    let edit = Edit {
        require_checks: Some(vec!["upload".into()]),
        auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
        ..Edit::default()
    };
    let pins = [vapor_proto::verification::Requirement {
        id: "upload".into(),
        digest: "a".repeat(64),
    }];
    bed.db()
        .edit_mission_checks(&bed.mission(&id).0, &edit, &pins, bed.now())
        .unwrap();
    bed.restart();
    *lock(&bed.stand.now) += 120;
    let tasks = bed.desk.look(bed.clock()).unwrap();
    let refresh = tasks
        .iter()
        .find(|task| matches!(task, Task::InspectChecks(_)))
        .unwrap();
    assert!(matches!(
        bed.desk.carry_out(refresh, bed.clock()),
        News::Nothing
    ));
    assert!(
        !bed.desk
            .look(bed.clock())
            .unwrap()
            .iter()
            .any(|task| matches!(task, Task::InspectChecks(_)))
    );
    let turn = bed.mission(&id).1.turn.unwrap().id;
    let answer = ManagerAnswer {
        totals: Some(Default::default()),
        status: "All done.".into(),
        next_check: String::new(),
        done: true,
        actions: Vec::new(),
    };
    bed.desk.hear(
        News::Thought {
            mission: id.clone(),
            turn,
            outcome: Some(Outcome::Answer(answer, T0 + DAY)),
        },
        bed.clock(),
    );
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status, Status::Active);
    assert!(!mission.done);
    assert!(
        mission.status_line.starts_with("Waiting for checks."),
        "{mission:?}"
    );
    assert!(mission.check_at.is_some());
    assert_eq!(manager.stop.outcome, None);
    assert_eq!(manager.stop.checks, 1);
    assert!(bed.asks().is_none());
}

// [missions.stop] [missions.turn] The report can precede the first screen refresh.
#[test]
fn a_deadline_samples_required_checks_before_the_first_sweep() {
    use vapor_proto::missions::{Edit, Plan};
    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    let edit = Edit {
        plan: Some(Plan {
            report_at: Some(bed.now() + 60),
            ..Plan::default()
        }),
        require_checks: Some(vec!["upload".into()]),
        ..Edit::default()
    };
    let pins = [vapor_proto::verification::Requirement {
        id: "upload".into(),
        digest: "a".repeat(64),
    }];
    bed.db()
        .edit_mission_checks(&bed.mission(&id).0, &edit, &pins, bed.now())
        .unwrap();
    bed.restart();
    *lock(&bed.stand.now) += 60;
    bed.desk.look(bed.clock()).unwrap();
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status, Status::Paused);
    assert!(!mission.done);
    assert_eq!(manager.turns, 0);
    assert!(mission.status_line.contains("Required checks (upload)"));
    assert!(!mission.status_line.contains("Waiting for Field results."));
}

// [missions.turn] The runner reply is synthetic. Git, the pinned definition,
// the Field record, the mission manager, and both daemon starts are local.
#[test]
#[ignore = "waits for Git subprocesses (scripts/long-tests.sh)"]
fn a_mission_requires_the_latest_field_pass_across_a_restart() {
    use vapor_proto::missions::{AutoStop, Edit, ManagerAnswer, StopPolicy};
    use vapor_proto::verification::{Action, CheckOutcome};
    let mut bed = Bed::new();
    let app = repository(&bed);
    let topic = "upload".to_owned();
    let command = vec![
        "node".to_owned(),
        "--test".into(),
        "--test-reporter=tap".into(),
        "upload.test.mjs".into(),
    ];
    let catalog = json!({"version":1,"checks":[{
        "id":topic,"claim":"Wait for the first upload.",
        "files":["upload.test.mjs"], "tests":["upload.test.mjs"],
        "counterexample":"Two uploads finish.", "control":"One request is enough.",
        "runner":"node","command":command,"cases":["one upload"]
    }]});
    std::fs::create_dir(app.join(".vapor")).unwrap();
    std::fs::write(app.join(".vapor/checks.json"), catalog.to_string()).unwrap();
    std::fs::write(
        app.join("upload.test.mjs"),
        "import test from 'node:test'\ntest('one upload', () => {})\n",
    )
    .unwrap();
    git(&app, &["add", "-A"]);
    git(&app, &["commit", "-qm", "Require one upload"]);
    let id = bed.start("Uploads");
    let mission = bed.mission(&id).0;
    let pins = vapor_field::pin_checks(&mission.folder, std::slice::from_ref(&topic)).unwrap();
    let edit = Edit {
        require_checks: Some(vec![topic.clone()]),
        auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
        ..Edit::default()
    };
    bed.db()
        .edit_mission_checks(&mission, &edit, &pins, bed.now())
        .unwrap();

    let report = |bed: &Bed, action| {
        vapor_field::verification::answer(&bed.db(), &mission.folder, None, action).unwrap()
    };
    let begin = || Action::Begin {
        id: topic.clone(),
        command: command.clone(),
    };
    let finish = |number| Action::Finish {
        id: topic.clone(),
        number,
        outcome: CheckOutcome::Passed,
        failed_case: None,
    };
    let first = report(&bed, begin()).checks[0].attempts[0].number;
    report(&bed, finish(first));
    let pending = report(&bed, begin()).checks[0].attempts[0].number;
    bed.restart();
    let turn = |bed: &Bed, seconds| {
        *lock(&bed.stand.now) += seconds;
        bed.desk.look(bed.clock()).unwrap();
        let turn = bed.mission(&id).1.turn.unwrap().id;
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: "The upload succeeded.".into(),
            next_check: String::new(),
            done: true,
            actions: Vec::new(),
        };
        bed.desk.hear(
            News::Thought {
                mission: id.clone(),
                turn,
                outcome: Some(Outcome::Answer(answer, T0 + DAY)),
            },
            bed.clock(),
        );
        bed.mission(&id)
    };
    let (blocked, manager) = turn(&bed, 120);
    assert!(
        !blocked.done && blocked.status_line.contains("incomplete"),
        "{blocked:?}"
    );
    assert!(manager.stop.outcome.is_none());
    report(&bed, finish(pending));
    let (passed, manager) = turn(&bed, 300);
    assert!(passed.done && passed.status == Status::Paused);
    assert_eq!(
        manager.stop.outcome,
        Some(vapor_core::missions::StopOutcome::Finished)
    );

    // [queue.changed] The last pass can expire while a result is on the person's screen.
    let db = bed.db();
    let watch = bed.start("Report uploads");
    let observes_done = || {
        use vapor_proto::watches::{Kind, Source, Test};
        let source = Source {
            kind: Kind::Mission,
            target: id.clone(),
            test: Test::Ready,
            value: String::new(),
            pointer: String::new(),
            sha256: String::new(),
        };
        crate::missions::observe::sample(
            &bed.desk.state,
            &db,
            &bed.mission(&watch).0,
            &source,
            None,
            bed.now(),
        )
        .matched
    };
    assert_eq!(observes_done(), Some(true));
    let result = db
        .notifications(&vapor_store::notifications::ListQuery {
            limit: 50,
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .find(|row| row.result_mission() == Some(id.as_str()))
        .unwrap();
    let answer = vapor_store::notifications::Step::Answer {
        given: vapor_notify::Given {
            action: "choose".into(),
            value: Some("Archive".into()),
            text: None,
        },
        seen: Some(result.life.updated),
    };
    let archive =
        || crate::notifications_v2::person_step(&bed.desk.state, &db, &result, &answer).unwrap();
    // A new attempt can begin between checking the files and taking the writer lock.
    let earlier_pass = vapor_field::check_fence(&db, &mission.folder, &pins).unwrap();
    assert!(db.mission_reviewable(&id, Some(&earlier_pass)).unwrap());
    let latest = report(&bed, begin()).checks[0].attempts[0].number;
    assert!(!db.mission_reviewable(&id, Some(&earlier_pass)).unwrap());
    let observed = observes_done();
    assert!(
        matches!(archive(), Err(vapor_notify::Refusal::Stale)),
        "peer saw {observed:?}"
    );
    assert_eq!(observed, Some(false));
    report(
        &bed,
        Action::Finish {
            id: topic.clone(),
            number: latest,
            outcome: CheckOutcome::Failed,
            failed_case: Some("one upload".into()),
        },
    );
    assert_eq!(observes_done(), Some(false));
    assert!(matches!(archive(), Err(vapor_notify::Refusal::Stale)));
    assert_eq!(bed.mission(&id).0.status, Status::Paused);
    let repair = report(&bed, begin()).checks[0].attempts[0].number;
    report(&bed, finish(repair));
    assert!(!db.mission_reviewable(&id, Some(&earlier_pass)).unwrap());
    assert_eq!(observes_done(), Some(true));
    // A fresh pass restores the report, without granting an old button
    // permission to archive it.
    assert!(matches!(archive(), Err(vapor_notify::Refusal::Invalid(_))));
    assert_eq!(
        db.mission_record(&id).unwrap().unwrap().status,
        Status::Paused
    );

    // [missions.stop] A later report must not copy a cached pass after
    // the worktree changes, even before the next display refresh.
    let report = Edit {
        plan: Some(vapor_proto::missions::Plan {
            report_at: Some(bed.now() + 1),
            ..Default::default()
        }),
        ..edit
    };
    let mut saved = bed
        .db()
        .edit_mission_checks(&bed.mission(&watch).0, &report, &pins, bed.now())
        .unwrap();
    let state = &bed.desk.state;
    let pass = state
        .mission_memory()
        .refresh_checks(state, &bed.db(), &mut saved, bed.now());
    assert!(pass.is_some());
    std::fs::write(app.join("upload.test.mjs"), "// Removed the test.").unwrap();
    *lock(&bed.stand.now) += 1;
    bed.desk.look(bed.clock()).unwrap();
    let (paused, _) = bed.mission(&watch);
    assert_eq!(paused.status, Status::Paused);
    assert!(!paused.done);
    assert!(paused.status_line.contains("project changes"));
    assert!(!paused.status_line.contains("Required checks passed"));
}

// [work.request]
#[test]
fn open_work_defers_completion_until_one_wake_when_it_closes() {
    use vapor_proto::missions::{AutoStop, Edit, ManagerAnswer, StopPolicy};
    use vapor_proto::work;

    let mut bed = Bed::new();
    let id = bed.start("Uploads");
    bed.db()
        .edit_mission(
            &id,
            &Edit {
                auto_stop: Some(AutoStop::when_done(StopPolicy::default())),
                ..Edit::default()
            },
            Author::Person,
            None,
            bed.now(),
        )
        .unwrap();
    let owner = work::Subject::Mission(id.clone());
    let folder = bed.mission(&id).0.folder;
    let project = vapor_field::project(&folder).unwrap();
    let request = bed
        .db()
        .work_start(
            &owner,
            &project,
            "a",
            "Check uploads",
            "Inspect",
            bed.now(),
            &folder,
        )
        .unwrap();
    bed.restart();

    let finish = |bed: &Bed| {
        bed.desk.look(bed.clock()).unwrap();
        let turn = bed.mission(&id).1.turn.unwrap().id;
        let answer = ManagerAnswer {
            totals: Some(Default::default()),
            status: "The upload succeeded.".into(),
            next_check: String::new(),
            done: true,
            actions: Vec::new(),
        };
        bed.desk.hear(
            News::Thought {
                mission: id.clone(),
                turn,
                outcome: Some(Outcome::Answer(answer, T0 + DAY)),
            },
            bed.clock(),
        );
        bed.mission(&id)
    };
    *lock(&bed.stand.now) += 120;
    let (blocked, manager) = finish(&bed);
    assert!(!blocked.done && blocked.status_line.contains("open work"));
    assert_eq!(blocked.status, Status::Active);
    assert!(blocked.checks.is_none());
    assert!(manager.stop.outcome.is_none());
    assert_eq!(manager.stop.checks, 1);
    assert!(blocked.check_at.is_some_and(|when| when > bed.now()));
    for _ in 0..2 {
        bed.desk.look(bed.clock()).unwrap();
        assert!(bed.mission(&id).1.turn.is_none());
    }

    let edit = work::Edit::Finish {
        result: "Uploaded".into(),
    };
    for _ in 0..2 {
        bed.db()
            .work_change(
                request.id,
                request.revision,
                "person",
                &edit,
                bed.now(),
                None,
                None,
                |r| {
                    r.result = Some("Uploaded".into());
                    Ok(())
                },
            )
            .unwrap();
    }
    assert_eq!(bed.log(&id, EntryKind::Message).len(), 2);
    let (passed, manager) = finish(&bed);
    assert!(passed.done && passed.status == Status::Paused);
    assert_eq!(
        manager.stop.outcome,
        Some(vapor_core::missions::StopOutcome::Finished)
    );
}

// [missions.start-once] [missions.turn]
#[test]
fn a_workflow_completion_survives_a_restart_and_reports_once_without_a_model() {
    use vapor_proto::missions::{Launch, Plan};
    let mut bed = Bed::new();
    let new = NewMission {
        key: "release".into(),
        title: "Release".into(),
        brief: "Report the outcome.".into(),
        folder: bed.home.path().to_string_lossy().into(),
        by: Author::Person,
        auto_stop: None,
    };
    let launch = Launch {
        plan: Plan {
            github_run: Some("sample/project#42".into()),
            notify_only: true,
            ..Plan::default()
        },
        ..Launch::default()
    };
    let id = bed
        .db()
        .create_mission_with_plan(&new, bed.now(), None, &[], Some(&launch))
        .unwrap()
        .0
        .id;
    bed.restart();
    bed.run();
    let (mission, manager) = bed.mission(&id);
    assert_eq!(mission.status, Status::Paused);
    assert!(mission.status_line.contains("success"));
    assert!(
        bed.db()
            .set_mission(
                &bed.desk.state.host_id().0,
                &id,
                MissionAct::Resume,
                bed.now()
            )
            .is_err()
    );
    assert_eq!(manager.turns, 0);
    assert_eq!(manager.hired, 0);
    bed.restart();
    bed.wait(DAY);
    assert_eq!(bed.log(&id, EntryKind::Result).len(), 1);
}

fn file_watch(bed: &Bed) -> (String, std::path::PathBuf) {
    let folder = bed.home.path().join("observer");
    std::fs::create_dir(&folder).unwrap();
    let path = folder.join("result");
    std::fs::write(&path, "before").unwrap();
    let new = NewMission {
        key: "files".into(),
        title: "Upload".into(),
        brief: "Check changed results.".into(),
        folder: folder.to_str().unwrap().into(),
        by: Author::Person,
        auto_stop: None,
    };
    let launch = vapor_proto::missions::Launch {
        plan: serde_json::from_value(json!({"watches":{
            "sources":{"output":{"kind":"file","target":"result","test":"changed"}},
            "wait":[{"key":"upload","any":["output"]}]
        }}))
        .unwrap(),
        ..Default::default()
    };
    let id = bed
        .db()
        .create_mission_with_plan(&new, T0, None, &[], Some(&launch))
        .unwrap()
        .0
        .id;
    (id, path)
}

// [missions.wait] [prompt.choice] Binding a project does not change the
// mission revision. Check a queued read and a result already on its way back.
#[test]
fn a_connection_binding_holds_pending_watch_reads_and_results() {
    let bed = Bed::new();
    let (id, path) = file_watch(&bed);
    bed.run();
    std::fs::write(&path, "after").unwrap();
    *lock(&bed.stand.now) += 60;
    let sample = || {
        bed.desk
            .look(bed.clock())
            .unwrap()
            .into_iter()
            .find(|t| matches!(t, Task::Sample { .. }))
    };
    let pending = sample().unwrap();
    let news = bed.desk.carry_out(&pending, bed.clock());
    assert!(matches!(news, News::Sampled { .. }));
    let folder = path.parent().unwrap().to_owned();
    bind_project(&bed, &folder);
    assert!(matches!(
        bed.desk.carry_out(&pending, bed.clock()),
        News::Nothing
    ));
    bed.desk.hear(news, bed.clock());
    assert!(bed.mission(&id).1.watches.rule("upload").is_some());
    assert!(sample().is_none());
    edit_connections(bed.home.path(), ConnectionEdit::Unbind(folder)).unwrap();
    let fresh = sample().unwrap();
    bed.desk
        .hear(bed.desk.carry_out(&fresh, bed.clock()), bed.clock());
    assert!(bed.mission(&id).1.watches.rule("upload").is_none());
}

// [missions.turn] Apply an actual file observation with a restart between the
// baseline and change. A result from before the pause must not change the wait.
#[test]
fn durable_watch_survives_restart_and_rejects_a_late_observation() {
    let mut bed = Bed::new();
    let (id, path) = file_watch(&bed);
    bed.run();
    assert!(bed.turns().is_empty());
    assert!(bed.mission(&id).1.watches.rule("upload").is_some());
    bed.restart();
    bed.wait(120);
    assert!(bed.turns().is_empty());
    std::fs::write(path, "after").unwrap();
    *lock(&bed.stand.now) += 60;
    let task = bed
        .desk
        .look(bed.clock())
        .unwrap()
        .into_iter()
        .find(|t| matches!(t, Task::Sample { .. }))
        .unwrap();
    let news = bed.desk.carry_out(&task, bed.clock());
    bed.db()
        .set_mission("host", &id, MissionAct::Pause, bed.now())
        .unwrap();
    bed.desk.hear(news, bed.clock());
    assert!(bed.mission(&id).1.watches.rule("upload").is_some());
    bed.db()
        .set_mission("host", &id, MissionAct::Resume, bed.now())
        .unwrap();
    bed.clients([says("Checked the file.", T0 + DAY, json!([]))]);
    bed.run();
    assert!(bed.mission(&id).1.watches.rule("upload").is_none());
    // Resume is a personal note. Let the manager's writing delay elapse.
    bed.wait(30);
    assert_eq!(bed.turns().len(), 1);
    bed.restart();
    bed.wait(120);
    assert_eq!(bed.turns().len(), 1);
    let messages = bed.log(&id, EntryKind::Message);
    assert_eq!(messages.iter().filter(|s| s.contains("upload")).count(), 1);
    assert!(messages.iter().all(|s| !s.contains("after")));
}
