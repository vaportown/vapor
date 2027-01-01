// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a mission's sessions do, as its rules want to know it.

use super::git;
use crate::home::actions::{Ended, ended};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vapor_core::missions::{Doing, How, SeenSession};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Role, Secs};
use vapor_proto::missions::mission_of;
use vapor_proto::{
    AccountId, AccountRecord, AttentionKind, LandingPhase, NATIVE_SESSION_FACET, ProviderKind,
    RESUME_FACET, SessionId, TaskRecord, TaskState,
};
use vapor_providers::completed_turn::{TurnStamp, read_completed_turn};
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

/// A login can have its own copy of the same conversation.
#[derive(PartialEq, Eq)]
struct Conversation {
    provider: ProviderKind,
    id: String,
    login: AccountId,
    folder: String,
}

impl Conversation {
    fn of(task: &TaskRecord) -> Option<Self> {
        Some(Self {
            provider: task.provider,
            id: task.facets.get(NATIVE_SESSION_FACET)?["id"]
                .as_str()?
                .into(),
            login: task.conversation_account()?,
            folder: task.cwd.clone(),
        })
    }
}

/// What the program remembers of a session between two looks. After a restart it starts over,
/// so a silent session then has 20 minutes more.
struct Noted {
    state: (TaskState, bool),
    since: Secs,
    sign: (Secs, Option<TurnStamp>),
    alive: Duration,
    conversation: Option<Conversation>,
    file: Option<Found>,
    /// The conversation when it was read, and whether work in the background still counted.
    read: Option<(TurnStamp, bool)>,
    turn: Option<(String, String)>,
    timeout: Option<(SessionId, u32, bool)>,
}

/// Where a conversation is, or when it wasn't found.
type Found = Result<PathBuf, Duration>;

#[derive(Default)]
pub(super) struct Eyes {
    sessions: HashMap<String, Noted>,
    /// Once Git can make a copy, a later failure must never allow a shared start.
    folders: HashMap<PathBuf, (Duration, Option<bool>)>,
}

impl Eyes {
    pub(super) fn session(
        &mut self,
        task: &TaskRecord,
        home: &Path,
        login: impl FnOnce(&AccountId) -> Option<AccountRecord>,
        clock: Clock,
    ) -> SeenSession {
        let opencode = opencode(task);
        let state = (task.state, task.attention.is_some());
        let noted = self.sessions.entry(task.id.clone()).or_insert(Noted {
            state,
            since: task.updated_at_secs.min(clock.now),
            sign: (task.updated_at_secs, None),
            alive: clock.awake,
            conversation: None,
            file: None,
            read: None,
            turn: None,
            timeout: None,
        });
        let conversation = if opencode {
            None
        } else {
            Conversation::of(task)
        };
        if noted.conversation != conversation {
            noted.conversation = conversation;
            noted.file = None;
            noted.read = None;
            noted.turn = None;
            noted.alive = clock.awake;
        }
        let file = noted.file(home, login, clock);
        let stamp = file
            .as_ref()
            .and_then(|file| TurnStamp::read(task.provider, file));
        let sign = (task.updated_at_secs, stamp);
        if noted.state != state {
            (noted.state, noted.since) = (state, clock.now);
        }
        if noted.sign != sign {
            (noted.sign, noted.alive) = (sign, clock.awake);
        }
        let silent = clock.awake.saturating_sub(noted.alive);
        let mut doing = doing(task, noted.since, opencode);
        if matches!(doing, Doing::Closed(How::Crashed(_)))
            && task.provider == ProviderKind::Codex
            && crate::tasks::exit_code(task) == Some(1)
            && let (Some(session), Some(pid)) = (&task.session_id, task.pid)
            && noted.workspace_timed_out(home, session, pid)
        {
            // Only a resume of the same conversation may repeat its prompt.
            // The task's original prompt can belong to a much older turn.
            let unsent = task.facets.get(RESUME_FACET).and_then(|resume| {
                let (id, _) = crate::home::actions::conversation(task)?;
                if resume["id"].as_str()? != id {
                    return None;
                }
                resume["prompt"].as_str().map(str::to_owned)
            });
            doing = Doing::Closed(How::StartTimedOut {
                why: "Codex timed out looking up the workspace before work began".into(),
                unsent,
            });
        }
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
            elsewhere: None,
            doing,
            turn: noted.turn.clone(),
            silent: silent.as_secs(),
            landing: landing(task),
        }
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

impl Noted {
    // The wrapper writes the receipt before it reports its exit. Read it once per exit.
    fn workspace_timed_out(&mut self, home: &Path, session: &SessionId, pid: u32) -> bool {
        if let Some((seen, process, timeout)) = &self.timeout
            && seen == session
            && *process == pid
        {
            return *timeout;
        }
        let timeout = vapor_providers::mission_receipts::workspace_timed_out(home, session, pid);
        self.timeout = Some((session.clone(), pid, timeout));
        timeout
    }

    /// Finding a conversation can take a look into many folders, so remember its place.
    fn file(
        &mut self,
        home: &Path,
        login: impl FnOnce(&AccountId) -> Option<AccountRecord>,
        clock: Clock,
    ) -> Option<PathBuf> {
        let conversation = self.conversation.as_ref()?;
        match &self.file {
            Some(Ok(file)) => return Some(file.clone()),
            Some(Err(at)) if clock.awake < *at + MISSING => return None,
            _ => {}
        }
        let found = login(&conversation.login)
            .filter(|login| login.provider == conversation.provider)
            .and_then(|login| transcript(&login, home, &conversation.folder, &conversation.id));
        self.file = Some(found.clone().ok_or(clock.awake));
        found
    }
}

fn opencode(task: &TaskRecord) -> bool {
    Started::of(task).is_some_and(|started| started.family.client() == Client::OpenCode)
}

fn doing(task: &TaskRecord, since: Secs, opencode: bool) -> Doing {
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
        // Canceling OpenCode setup closes the worker. Canceling chat setup
        // leaves the mission open.
        (_, TaskState::Failed) if opencode && crate::tasks::exit_code(task) == Some(130) => {
            match mission_of(task) {
                Some((_, Role::Chat)) => How::Quit,
                _ => How::Person,
            }
        }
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
    use vapor_core::landing::{FAILED_WATCH, MERGE_MISSING};

    let landing = task.landing()?;
    let (pr, detail) = (&landing.url, landing.detail.trim());
    let result = crate::landing::base_detail(detail);
    let key = || format!("{pr}/{}/{detail}", landing.phase.as_str());
    let what = match landing.phase {
        // A failed watch stays ineligible to merge. Its detail can now
        // describe a retry or a separate approval, even on the same head.
        LandingPhase::Failed => {
            let latest = if detail.is_empty() {
                "a previous check failed"
            } else {
                detail
            };
            return Some((key(), format!("{latest}. {FAILED_WATCH} {pr}")));
        }
        LandingPhase::Abandoned => "Vapor stopped watching",
        _ if result == MERGE_MISSING => "check the missing merge request for",
        _ if landing.merge_refused => "the merge was refused for",
        _ => return None,
    };
    let mut text = format!("{what} {pr}");
    if !detail.is_empty() {
        text = format!("{text}: {detail}");
    }
    Some((key(), text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::missions::bench::task;
    use serde_json::json;
    use std::fs;
    use vapor_proto::AccountReadiness;
    use vapor_providers::claude::slug_for_cwd;

    #[test]
    fn mission_summary_distinguishes_a_rerun_from_a_new_failure() {
        use vapor_core::landing::{
            FAILED_WATCH, RERUN_CONFLICT, RERUN_INCOMPLETE, RERUN_PASSED, RERUN_PENDING,
        };

        let url = "https://github.com/o/r/pull/7";
        let mut task = task("m-1-w1");
        for (detail, passed, total) in [
            ("action requested by Approval", 1, 2),
            ("action requested by Approval failed", 0, 1),
            ("Required failed", 0, 1),
            (RERUN_PASSED, 1, 1),
            (RERUN_CONFLICT, 1, 1),
            (RERUN_PENDING, 0, 1),
            (RERUN_INCOMPLETE, 0, 0),
            ("checks passed after a failure elsewhere", 0, 1),
            ("", 0, 0),
        ] {
            for (merge, suffix) in [(false, ""), (true, "; no live session to message")] {
                let receipt = format!("{detail}{suffix}")
                    .trim_start_matches("; ")
                    .to_owned();
                task.facets.insert(
                    vapor_proto::LANDING_FACET.into(),
                    json!({
                        "repo":"o/r","pr":7,"url":url,"phase":"failed","merge":merge,
                        "checks_passed":passed,"checks_total":total,"detail":receipt
                    }),
                );
                let (key, text) = landing(&task).unwrap();
                assert_eq!(key, format!("{url}/failed/{receipt}"));
                if receipt.is_empty() {
                    assert!(text.starts_with("a previous check failed"));
                } else {
                    assert!(text.starts_with(&receipt), "{text}");
                }
                assert!(text.contains(url) && text.contains(FAILED_WATCH));
                assert!(!text.contains("a check failed on"));
                task.facets.get_mut(vapor_proto::LANDING_FACET).unwrap()["phase"] =
                    json!("checking");
                assert!(landing(&task).is_none());
            }
        }
    }

    #[test]
    fn a_missing_queue_entry_needs_attention_without_claiming_a_refusal() {
        let mut task = task("m-1-w1");
        task.facets.insert(
            vapor_proto::LANDING_FACET.into(),
            json!({
                "repo":"o/r","pr":7,"url":"https://github.com/o/r/pull/7",
                "phase":"checking","merge":true,"checks_passed":1,"checks_total":1,
                "detail":vapor_core::landing::MERGE_MISSING
            }),
        );
        let (_, text) = landing(&task).unwrap();
        assert!(text.contains("queue entry") && !text.contains("refused"));
    }

    #[test]
    fn a_failed_start_or_resume_is_distinct_from_losing_a_running_session() {
        use vapor_proto::{LOST_FACET, RESUME_FACET, SessionId};

        let mut task = task("m-1-w1");
        task.state = TaskState::Failed;
        task.headline = "No client started.".into();
        let failed = Doing::Closed(How::LaunchFailed("No client started".into()));
        assert_eq!(doing(&task, 0, false), failed);
        assert_eq!(doing(&task, 0, true), failed);

        task.facets
            .insert(RESUME_FACET.into(), json!({"id": "old"}));
        task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
        assert_eq!(ended(&task), Some(Ended::Lost));
        assert_eq!(doing(&task, 0, false), failed);

        task.session_id = Some(SessionId("attached".into()));
        assert_eq!(doing(&task, 0, false), Doing::Closed(How::Lost));
        task.facets.remove(LOST_FACET);
        let crash = doing(&task, 0, false);
        assert!(matches!(crash, Doing::Closed(How::Crashed(_))));
    }

    #[test]
    fn canceling_opencode_setup_stops_the_worker_without_credit_or_retry() {
        use crate::tasks::TaskStore;
        use vapor_core::missions::{Folder, Manager, Room, Seen, Stage, View, Why};
        use vapor_proto::home::Family;
        use vapor_proto::missions::{Author, EntryKind, FACET, Status, facet};
        use vapor_proto::{PoolEvent, SessionId};
        use vapor_store::VaporStore;
        use vapor_store::missions::NewMission;

        let home = tempfile::tempdir().unwrap();
        let mut eyes = Eyes::default();
        let mut tasks = TaskStore::new();
        let session = SessionId("wrapper".into());
        let mut worker = task("worker");
        worker.session_id = Some(session.clone());
        let mut exit = |family: Family, role: Role, exit_code| {
            worker
                .facets
                .insert(Started::FACET.into(), json!({"family": family}));
            worker.facets.insert(FACET.into(), facet("mission", role));
            tasks.upsert(worker.clone());
            let event = PoolEvent::SessionEnded {
                session_id: session.clone(),
                account_id: AccountId("opencode".into()),
                provider: ProviderKind::Claude,
                cwd: worker.cwd.clone(),
                exit_code,
                transcript_path: None,
                duration_secs: 1,
            };
            let record = tasks.apply_pool_event(&event, 1).unwrap();
            eyes.session(
                &record,
                home.path(),
                |_| None,
                Clock {
                    now: 1,
                    awake: Duration::ZERO,
                },
            )
        };
        assert!(exit(Family::Local, Role::Worker, 0).turn.is_some());
        let canceled = exit(Family::Local, Role::Worker, 130);
        assert_eq!(canceled.turn, None);
        assert_eq!(canceled.doing, Doing::Closed(How::Person));
        let chat = exit(Family::Kimi, Role::Chat, 130);
        assert_eq!(chat.turn, None);
        assert_eq!(chat.doing, Doing::Closed(How::Quit));
        for (family, code) in [(Family::Local, 1), (Family::Opus, 130)] {
            let failed = exit(family, Role::Worker, code);
            assert!(matches!(failed.doing, Doing::Closed(How::Crashed(_))));
        }

        let db = VaporStore::open_in_memory("here").unwrap();
        let new = NewMission {
            key: "one".into(),
            title: "Docs".into(),
            brief: "Check examples.".into(),
            folder: "/work/app".into(),
            by: Author::Person,
            auto_stop: None,
        };
        let (mut mission, _) = db.create_mission(&new, 1).unwrap();
        mission.chat = Some("chat".into());
        let manager: Manager = serde_json::from_value(json!({"workers": [{
            "name":"w1", "model":"local", "brief":"Check examples.",
            "stage":"open", "session":"worker", "owes":true
        }]}))
        .unwrap();
        let seen = Seen {
            sessions: [("worker".into(), canceled), ("chat".into(), chat)].into(),
            turn: None,
            room: Room::Empty { until: None },
            rex: true,
            folder: Folder::Own,
            usual: Family::Local,
            week: None,
            count_fails: false,
        };
        let view = View {
            mission: &mission,
            manager: &manager,
            unread: &[],
            seen: &seen,
            now: 2,
        };
        let step = view.look().unwrap();
        assert_eq!(step.status, Status::Active);
        assert!(step.manager.chat.opening.is_none());
        assert!(matches!(
            step.manager.workers[0].stage,
            Stage::Ended {
                why: Why::Closed,
                closing: false
            }
        ));
        assert!(step.lines.iter().all(|line| line.kind != EntryKind::Result));
    }

    #[test]
    fn a_worker_reports_the_answer_from_its_current_copy() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let id = "00000000-0000-4000-8000-000000000001";
        let write = |login: &str, cwd: &str, answer: &str| {
            let dir = home.join(login).join("projects").join(slug_for_cwd(cwd));
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{id}.jsonl"));
            let row = json!({"type":"assistant", "message":{
                "id":answer, "stop_reason":"end_turn", "content":answer
            }});
            fs::write(&file, format!("{row}\n")).unwrap();
            // The copies have the same length and modification time.
            fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        };
        write("a", "/work/app", "one");
        write("b", "/work/app", "two");
        write("b", "/work/lib", "six");

        let login = |id: &AccountId| Some(account(id, &home.join(&id.0)));
        let mut eyes = Eyes::default();
        let clock = Clock {
            now: 1,
            awake: Duration::ZERO,
        };
        let mut worker = task("worker");
        worker.state = TaskState::Idle;
        worker.account_id = Some(AccountId("a".into()));
        let mut answer = |login_id: &str, cwd: &str| {
            worker.cwd = cwd.into();
            worker.facets.insert(
                NATIVE_SESSION_FACET.into(),
                json!({"id":id,"account_id":login_id}),
            );
            eyes.session(&worker, home, login, clock)
                .turn
                .map(|(_, text)| text)
        };
        assert_eq!(answer("a", "/work/app").as_deref(), Some("one"));
        assert_eq!(answer("b", "/work/app").as_deref(), Some("two"));
        assert_eq!(answer("b", "/work/lib").as_deref(), Some("six"));
        assert_eq!(answer("missing", "/work/lib"), None);
        assert_eq!(answer("a", "/work/app").as_deref(), Some("one"));

        worker.provider = ProviderKind::Codex;
        assert_eq!(eyes.session(&worker, home, login, clock).turn, None);
        worker.provider = ProviderKind::Claude;
        assert!(eyes.session(&worker, home, login, clock).turn.is_some());
        worker
            .facets
            .insert(NATIVE_SESSION_FACET.into(), json!({"id":"invalid"}));
        assert_eq!(eyes.session(&worker, home, login, clock).turn, None);
    }

    #[test]
    fn a_worker_reports_its_answer_after_work_of_any_length() {
        let home = tempfile::tempdir().unwrap();
        let at = "2026-12-23T09:00:00Z";
        // Five megabytes of work, one step of them three megabytes long.
        let sizes = || std::iter::once(3_000_000).chain([20_000; 100]);
        let step = |kind: &str, source: &str, number: usize, content: &str| {
            json!({"type":kind, "source":source, "status":"DONE", "step_index":number,
                "created_at":at, "content":content})
        };
        let claude = |kind: &str, message: serde_json::Value| json!({"type":kind, "timestamp":at, "message":message});
        let codex = |kind: &str, payload: serde_json::Value| json!({"type":kind, "timestamp":at, "payload":payload});
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            let (file, request, work, answer) = match provider {
                ProviderKind::Grok => unreachable!("only clients with line-oriented transcripts"),
                ProviderKind::Claude => (
                    format!("projects/{}/{ID}.jsonl", slug_for_cwd("/work/app")),
                    vec![claude(
                        "user",
                        json!({"role":"user", "content":"Build it."}),
                    )],
                    sizes()
                        .map(|size| {
                            claude(
                                "user",
                                json!({"role":"user", "content":[{"type":"tool_result",
                                "tool_use_id":"one", "content":"x".repeat(size)}]}),
                            )
                        })
                        .collect::<Vec<_>>(),
                    claude(
                        "assistant",
                        json!({"id":"done", "stop_reason":"end_turn", "content":"Built."}),
                    ),
                ),
                ProviderKind::Codex => (
                    format!("sessions/1970/01/01/rollout-{ID}.jsonl"),
                    vec![
                        codex("event_msg", json!({"type":"task_started", "turn_id":"one"})),
                        codex(
                            "event_msg",
                            json!({"type":"user_message", "message":"Build it."}),
                        ),
                    ],
                    sizes()
                        .map(|size| {
                            codex(
                                "response_item",
                                json!({"type":"function_call_output",
                                "call_id":"one", "output":"x".repeat(size)}),
                            )
                        })
                        .collect(),
                    codex(
                        "event_msg",
                        json!({"type":"task_complete", "turn_id":"one", "last_agent_message":"Built."}),
                    ),
                ),
                ProviderKind::Antigravity => (
                    format!("brain/{ID}/.system_generated/logs/transcript.jsonl"),
                    vec![step(
                        "USER_INPUT",
                        "USER_EXPLICIT",
                        1,
                        "<USER_REQUEST>\nBuild it.\n</USER_REQUEST>",
                    )],
                    (sizes().enumerate())
                        .map(|(at, size)| step("GENERIC", "MODEL", at + 2, &"x".repeat(size)))
                        .collect(),
                    step("PLANNER_RESPONSE", "MODEL", 200, "Built."),
                ),
            };
            let own = home.path().join(provider.as_str());
            let file = own.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let rows: String = (request.iter().chain(&work).chain([&answer]))
                .map(|row| format!("{row}\n"))
                .collect();
            assert!(rows.len() > 5_000_000);
            fs::write(file, rows).unwrap();

            let answer = heard(&mut Eyes::default(), provider, &own, Duration::ZERO);
            assert_eq!(answer.as_deref(), Some("Built."), "{provider:?}");
        }
    }

    // [missions.any-client] The client can publish the outcome after it saves the answer.
    #[test]
    fn a_grok_worker_finishes_only_when_the_report_confirms_the_reply() {
        use vapor_test_support::grok::{self, ASK, answer, request};
        let home = tempfile::tempdir().unwrap();
        let own = home.path();
        let meta = grok::snapshot(
            own,
            Path::new("/work/app"),
            ID,
            1798814672281,
            &[request("Build it."), answer("Built.")],
        );
        let mut eyes = Eyes::default();
        let mut read = || heard(&mut eyes, ProviderKind::Grok, own, Duration::ZERO);
        assert_eq!(read(), None);
        grok::finish(&meta, ID, ASK, 1, 10);
        assert_eq!(read().as_deref(), Some("Built."));
        grok::finish(&meta, ID, &format!("unfinished:{ASK}"), 0, 0);
        assert_eq!(read(), None);
    }

    #[test]
    fn a_worker_that_waits_for_its_own_task_has_no_answer_yet() {
        let own = tempfile::tempdir().unwrap();
        let logs = (own.path()).join(format!("brain/{ID}/.system_generated/logs"));
        fs::create_dir_all(&logs).unwrap();
        let mut rows: Vec<String> = [
            (
                "USER_INPUT",
                "USER_EXPLICIT",
                "DONE",
                "<USER_REQUEST>\nBuild it.\n</USER_REQUEST>",
            ),
            (
                "GENERIC",
                "MODEL",
                "RUNNING",
                "Tool is running as a background task with task id: one/task-1",
            ),
            ("PLANNER_RESPONSE", "MODEL", "DONE", "The build runs."),
            (
                "SYSTEM_MESSAGE",
                "SYSTEM",
                "DONE",
                "[Message] timestamp=now sender=one/task-1 content=\"It ended.\"",
            ),
            ("PLANNER_RESPONSE", "MODEL", "DONE", "It is built."),
        ]
        .into_iter()
        .enumerate()
        .map(|(number, (kind, source, status, content))| {
            let row = json!({"type":kind, "source":source, "status":status, "step_index":number,
                "created_at":"2026-12-23T09:00:00Z", "content":content});
            format!("{row}\n")
        })
        .collect();
        let last = rows.pop().unwrap();
        // The news wakes the worker up, so the answer before it is not its last either.
        for rows in [&rows[..3], &rows[..]] {
            fs::write(logs.join("transcript.jsonl"), rows.concat()).unwrap();
            let mut eyes = Eyes::default();
            let mut after =
                |silence| heard(&mut eyes, ProviderKind::Antigravity, own.path(), silence);
            assert_eq!(after(Duration::ZERO), None);
            // By then it is more likely a server that never ends.
            assert_eq!(after(BACKGROUND).as_deref(), Some("The build runs."));
        }
        // The client writes the answer to one of its two files first.
        let whole = [&rows[..], &[last]].concat().concat();
        fs::write(logs.join("transcript.jsonl"), &whole).unwrap();
        fs::write(logs.join("transcript_full.jsonl"), rows.concat()).unwrap();
        let mut eyes = Eyes::default();
        let mut now = || {
            heard(
                &mut eyes,
                ProviderKind::Antigravity,
                own.path(),
                Duration::ZERO,
            )
        };
        assert_eq!(now(), None);
        fs::write(logs.join("transcript_full.jsonl"), &whole).unwrap();
        assert_eq!(now().as_deref(), Some("It is built."));
    }

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    /// What a mission hears from an idle worker whose client keeps its files in `own`.
    fn heard(
        eyes: &mut Eyes,
        provider: ProviderKind,
        own: &Path,
        awake: Duration,
    ) -> Option<String> {
        let mut worker = task("worker");
        worker.provider = provider;
        worker.state = TaskState::Idle;
        worker.cwd = "/work/app".into();
        worker.facets.insert(
            NATIVE_SESSION_FACET.into(),
            json!({"id":ID, "account_id":"one"}),
        );
        let login = |id: &AccountId| {
            Some(AccountRecord {
                provider,
                ..account(id, own)
            })
        };
        let seen = eyes.session(&worker, own, login, Clock { now: 1, awake });
        seen.turn.map(|(_, answer)| answer)
    }

    fn account(id: &AccountId, folder: &Path) -> AccountRecord {
        AccountRecord {
            id: id.clone(),
            label: id.0.clone(),
            provider: ProviderKind::Claude,
            config_dir: Some(folder.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            facets: Default::default(),
            host_id: None,
            pinned_host: None,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }
}
