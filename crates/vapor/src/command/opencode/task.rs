// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenCode sessions in Vapor's list. Vapor's screen or a mission opened them in a Rex pane, or
//! somebody started them by hand.

use super::{
    Action, Conversation, LaunchFlags, SessionPolicy, broker::Activity, finish, home, personal,
    valid_model, wallet::now,
};
use crate::client::{VaporClient, spawn_session_task};
use crate::command::{
    own_record,
    to_daemon::{self, Registration, ToDaemon},
};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{timeout, timeout_at};
use vapor_core::naming::title_from_intent;
use vapor_proto::dispatch::{Attachment, Launched, Started};
use vapor_proto::home::{Client, Family};
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttachTaskRequest, AttentionKind, PoolEvent, ProviderKind,
    SessionActivity, SessionId, TaskAttention, TaskRecord,
};
use vapor_providers::session_options::{Choices, WithOptions};
use vapor_providers::{host_identity, mission_receipts, model_cache};
use vapor_search::history::scrub;

/// How long the model rests before the session waits for the person. OpenCode sends the next
/// request of the same turn sooner.
const REST: Duration = Duration::from_secs(2);

/// OpenCode has one login, which isn't in the subscription pool.
fn login() -> AccountId {
    AccountId("opencode".into())
}

/// A second pane must leave the session that claimed the opening alone.
async fn claim(
    home: &Path,
    id: &str,
    report_failure: impl Future<Output = Result<(), String>>,
) -> Result<Option<mission_receipts::OpenCodeClaim>, String> {
    let opening = std::env::var(mission_receipts::OPENING).ok();
    match mission_receipts::claim_opencode(home, id, opening.as_deref(), std::process::id()) {
        Ok(claimed) => Ok(claimed),
        Err(error) => {
            if let Err(why) = report_failure.await {
                eprintln!("vapor: could not report the launch failure: {why}");
            }
            Err(mission_receipts::start_error(&error))
        }
    }
}

/// Runs the session `id`, and tells the daemon when it starts, waits, and ends.
pub(super) async fn run(id: &str) -> Result<i32, String> {
    crate::client::require_person_context("OpenCode")?;
    let home = home()?;
    let client = VaporClient::from_env()?;
    let Some(opening) = claim(&home, id, client.task_launch_failed(id)).await? else {
        eprintln!("This session was closed or is already running.");
        return Ok(1);
    };
    // Only the pane holding the opening can fail it. A second pane must
    // never cancel the one already working.
    let prepare = async {
        crate::command::connection_session::check_unbound(&home, None, &[])?;
        let task = own_record(&client, id).await?;
        crate::command::check_project(&task)?;
        let conversation = conversation(&task)?;
        Ok::<_, String>((task, conversation))
    };
    let (task, conversation) = match prepare.await {
        Ok(prepared) => prepared,
        Err(why) => {
            let _ = client.task_launch_failed(id).await;
            return Err(why);
        }
    };
    let first_turn = if conversation.prompt.is_some() {
        FirstTurn::Prompt
    } else {
        FirstTurn::Idle
    };
    let native = conversation.id.clone();
    let report = || Reports::new(Some(id), &home, task.cwd.clone(), client.clone());
    let ((reports, sender), started) = if opening.reviewed() {
        let running = match super::launch::start(&home, &task, &opening, conversation).await {
            Ok(running) => running,
            Err(why) => {
                let _ = client.task_launch_failed(id).await;
                return Err(why);
            }
        };
        // The child can connect, but broker::run only accepts requests
        // after this attachment. A dead wrapper with no registration
        // therefore cannot have spent anything.
        let (reports, sender) = report();
        if let Err(why) =
            to_daemon::confirm_attachment(&client, id, reports.request.clone(), &native).await
        {
            drop(running);
            let _ = client.task_launch_failed(id).await;
            let result = Err(why);
            reports.ended(&result, sender).await;
            return result;
        }
        ((reports, sender), Ok(Some(running)))
    } else {
        let (reports, sender) = report();
        let resumes = task.facets.contains_key(vapor_proto::RESUME_FACET);
        reports.starting(resumes.then(|| native.clone()));
        let started = match action(&home, &task) {
            Ok(action) => personal(action, Some(conversation), saved_options(&task)).await,
            Err(why) => Err(why),
        };
        ((reports, sender), started)
    };
    let result = run_client(started, first_turn, &reports, client, native, Some(&task)).await;
    reports.ended(&result, sender).await;
    result
}

/// Runs a session that somebody started by hand. They answer OpenCode's questions here, so the
/// daemon hears of the session once it runs. It goes on without a daemon, too.
pub(super) async fn by_hand(action: Action) -> Result<i32, String> {
    let (home, client) = (home()?, VaporClient::local_from_env()?);
    crate::command::connection_session::check_unbound(&home, None, &[])?;
    let folder = std::env::current_dir().map_err(|e| e.to_string())?;
    let conversation = Conversation {
        id: new_conversation(),
        resumed: false,
        mission: false,
        prompt: None,
    };
    let native = conversation.id.clone();
    let Some(running) = personal(action, Some(conversation), None).await? else {
        return Ok(0);
    };
    let folder = folder.to_string_lossy().into_owned();
    follow_personal(&home, folder, client, native, running, FirstTurn::Idle).await
}

#[derive(Clone, Copy)]
pub(super) enum FirstTurn<'a> {
    Idle,
    Prompt,
    Handoff(&'a Path),
}

pub(super) async fn follow_personal(
    home: &Path,
    folder: String,
    client: VaporClient,
    native: String,
    running: super::Running,
    first_turn: FirstTurn<'_>,
) -> Result<i32, String> {
    let (reports, sender) = Reports::new(None, home, folder, client.clone());
    let result = run_client(
        Ok(Some(running)),
        first_turn,
        &reports,
        client,
        native,
        None,
    )
    .await;
    reports.ended(&result, sender).await;
    result
}

/// The broker must keep serving the client while the daemon is away.
struct Reports<'a> {
    /// The record that Vapor made when it opened the pane. The daemon makes one for a session
    /// that somebody started by hand.
    id: Option<&'a str>,
    request: AttachTaskRequest,
    folder: String,
    began: Instant,
    says: mpsc::UnboundedSender<ToDaemon>,
}

impl<'a> Reports<'a> {
    fn new(
        id: Option<&'a str>,
        home: &Path,
        folder: String,
        client: VaporClient,
    ) -> (Self, JoinHandle<()>) {
        let pid = std::process::id();
        let request = AttachTaskRequest {
            pid,
            host_id: host_identity::load_host_id(home),
            session_id: SessionId::new(pid, now().unwrap_or_default()),
            account_id: login(),
            rex_block: crate::rex::RexEnv::detect().block,
            native_session_id: None,
        };
        let (says, messages) = mpsc::unbounded_channel();
        let session = request.session_id.0.clone();
        let sender = spawn_session_task(
            &tokio::runtime::Handle::current(),
            to_daemon::tell(client, session, messages, Default::default()),
        );
        let reports = Self {
            id,
            request,
            folder,
            began: Instant::now(),
            says,
        };
        (reports, sender)
    }

    fn starting(&self, native: Option<String>) {
        self.register(native, None, SessionPolicy::default());
        // The person agrees to the cost here, and may be looking at something else.
        self.status(
            SessionActivity::NeedsYou,
            Some((AttentionKind::Question, "OpenCode asks before it starts.")),
        );
    }

    fn launched(&self, native: Option<String>, choice: &Started, policy: SessionPolicy) {
        self.register(native, Some(choice.clone()), policy);
    }

    /// OpenCode saves a conversation with its first request. Before that there is nothing to
    /// open again, so the daemon hears of the conversation only here, and of a title with it.
    async fn begun(
        &self,
        mut asked: watch::Receiver<Option<String>>,
        native: String,
        choice: &Started,
        policy: SessionPolicy,
    ) {
        let title = match asked.wait_for(Option::is_some).await {
            Ok(words) => words.as_deref().and_then(title),
            Err(_) => return,
        };
        self.launched(Some(native), choice, policy);
        if let Some(title) = title {
            self.event(PoolEvent::SessionTitle {
                session_id: self.request.session_id.clone(),
                title,
            });
        }
    }

    fn register(&self, native: Option<String>, choice: Option<Started>, policy: SessionPolicy) {
        let model = choice.as_ref().and_then(|c| c.release.clone());
        let options = model.as_ref().map(|model| {
            Box::new(vapor_providers::rex_recovery::Options {
                model: Some(model.clone()),
                permissions: policy.approval_mode.as_str().into(),
                retries: policy.automation.continue_turns,
                ..Default::default()
            })
        });
        let choices = Choices {
            choice,
            options,
            ..Default::default()
        };
        let request = AttachTaskRequest {
            native_session_id: native,
            ..self.request.clone()
        };
        let registration = if let Some(id) = self.id {
            let launch = model.map(|model| Launched {
                client: Client::OpenCode,
                model,
                effort: None,
                changed: false,
            });
            let request = Attachment { request, launch };
            Registration::Attach(id.to_owned(), WithOptions { request, choices })
        } else {
            let request = AdoptSessionRequest {
                pid: request.pid,
                host_id: request.host_id,
                session_id: request.session_id,
                account_id: request.account_id,
                provider: ProviderKind::Claude,
                cwd: self.folder.clone(),
                rex_session: crate::rex::RexEnv::detect().session,
                rex_block: request.rex_block,
                native_session_id: request.native_session_id,
            };
            Registration::Adopt(WithOptions { request, choices })
        };
        let _ = self.says.send(ToDaemon::Register(registration));
    }

    fn status(&self, activity: SessionActivity, attention: Option<(AttentionKind, &str)>) {
        self.event(PoolEvent::SessionStatus {
            session_id: self.request.session_id.clone(),
            activity,
            attention: attention.map(|(kind, message)| TaskAttention {
                kind,
                message: message.into(),
                since_secs: now().unwrap_or_default(),
            }),
            // Without a new headline the daemon keeps the previous error.
            detail: (activity == SessionActivity::Working)
                .then(|| vapor_proto::LiveActivity::Working.label().into()),
        });
    }

    fn event(&self, event: PoolEvent) {
        let _ = self.says.send(ToDaemon::event(event));
    }

    async fn ended(self, result: &Result<i32, String>, sender: JoinHandle<()>) {
        self.event(PoolEvent::SessionEnded {
            session_id: self.request.session_id.clone(),
            account_id: login(),
            provider: ProviderKind::Claude,
            cwd: self.folder.clone(),
            exit_code: *result.as_ref().unwrap_or(&1),
            transcript_path: None,
            duration_secs: self.began.elapsed().as_secs(),
        });
        drop(self);
        to_daemon::finish(sender).await;
    }
}

/// The title that a person's first request gives. Rex shows it, and a request may begin with a
/// key or a password. `@` names a file here.
fn title(words: &str) -> Option<String> {
    title_from_intent(scrub(words).trim_start().trim_start_matches('@'))
}

// [prompt.models] Keep the source even when a local name looks like an OpenRouter ID.
fn selection(model: &str, local: bool) -> Started {
    let family = if local {
        Family::Local
    } else {
        vapor_core::choice::family_for(Client::OpenCode, model)
            .filter(|f| matches!(f, Family::Kimi | Family::Mistral | Family::Glm))
            .unwrap_or(Family::OpenRouter)
    };
    Started {
        release: Some(model.to_owned()),
        ..Started::new(family, None)
    }
}

// [work.request] Only personal sessions can record answers as their own work.
fn capture_work(task: Option<&TaskRecord>, local_daemon: bool) -> bool {
    local_daemon && task.and_then(vapor_proto::missions::mission_of).is_none()
}

async fn run_client(
    started: Result<Option<super::Running>, String>,
    first_turn: FirstTurn<'_>,
    reports: &Reports<'_>,
    client: VaporClient,
    native: String,
    task: Option<&TaskRecord>,
) -> Result<i32, String> {
    let Some(running) = started? else {
        // Report an interrupt to the shell and the mission. No client ran a turn.
        return Ok(130);
    };
    let mut selected = running.selections();
    let local = running.is_local();
    let policy = running.policy();
    let first = selection(&selected.borrow(), local);
    let asked = running.asked();
    reports.launched(reports.id.map(|_| native.clone()), &first, policy);
    let changes = async {
        if reports.id.is_none() {
            reports.begun(asked, native.clone(), &first, policy).await;
        }
        while selected.changed().await.is_ok() {
            let choice = selection(&selected.borrow_and_update(), local);
            reports.launched(Some(native.clone()), &choice, policy);
        }
    };
    let works = running.works();
    let session = reports.request.session_id.clone();
    let capture = capture_work(task, client.session_access_endpoint().is_some());
    let updates = running.watch(
        client,
        session.0.clone(),
        capture.then_some(|answer| {
            let _ = reports
                .says
                .send(ToDaemon::Followups(session.clone(), answer));
        }),
    );
    let finished = async {
        let client = finish(Some(running));
        tokio::pin!(client);
        tokio::select! {result=&mut client=>result,()=updates=>client.await}
    };
    let follow = async {
        tokio::join!(changes, follow(works, first_turn, reports));
    };
    tokio::pin!(finished);
    tokio::select! {
        biased;
        () = follow => finished.await,
        result = &mut finished => result,
    }
}

/// A resumed conversation waits for input. With an initial prompt, OpenCode needs a moment
/// to send it and already counts as working.
async fn follow(
    mut works: watch::Receiver<Activity>,
    first_turn: FirstTurn<'_>,
    reports: &Reports<'_>,
) {
    let initial = match first_turn {
        FirstTurn::Idle => SessionActivity::Idle,
        FirstTurn::Prompt | FirstTurn::Handoff(_) => SessionActivity::Working,
    };
    // Only a request reaching the broker can end the initial handoff wait.
    // Never send a second paid request to discover what happened to the first.
    let handoff = match first_turn {
        FirstTurn::Handoff(path) => Some((
            tokio::time::Instant::now() + crate::shared::HANDOFF_DEADLINE,
            format!(
                "{} OpenCode hasn't sent the request. Check the last turn before asking for a recap of {}",
                vapor_proto::HANDOFF_TIMEOUT,
                crate::shared::handoff_label(path)
            ),
        )),
        FirstTurn::Idle | FirstTurn::Prompt => None,
    };
    reports.status(initial, None);
    let mut reported = (initial, None);
    loop {
        // A watch can coalesce an entire request. Its outcome stands on its own.
        let current = *works.borrow_and_update();
        let mut deadline = None;
        let next = match current {
            Activity::Starting => match &handoff {
                Some((until, notice)) if *until <= tokio::time::Instant::now() => (
                    SessionActivity::NeedsYou,
                    Some((AttentionKind::Error, notice.as_str())),
                ),
                Some((until, _)) => {
                    deadline = Some(*until);
                    reported
                }
                None => reported,
            },
            Activity::Working => (SessionActivity::Working, None),
            Activity::Idle => (SessionActivity::Idle, None),
            Activity::Retrying { until, .. } if until > tokio::time::Instant::now() => {
                deadline = Some(until);
                (SessionActivity::Working, None)
            }
            Activity::Failed(reason) | Activity::Retrying { reason, .. } => (
                SessionActivity::NeedsYou,
                Some((AttentionKind::Error, reason)),
            ),
        };
        if next != reported {
            if current == Activity::Idle {
                match timeout(REST, works.changed()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(_)) => return,
                    Err(_) => {}
                }
            }
            reports.status(next.0, next.1);
            reported = next;
        }
        // OpenCode can stop before it sends the retry. At the deadline, read
        // the latest state again so a new request supersedes the old error.
        let changed = match deadline {
            Some(until) => match timeout_at(until, works.changed()).await {
                Ok(changed) => changed,
                Err(_) => continue,
            },
            None => works.changed().await,
        };
        if changed.is_err() {
            return;
        }
    }
}

/// OpenCode creates this exact ID on first use. Continuing the last session could pick
/// another pane's conversation, and replaying the original prompt could repeat its work.
pub(super) fn conversation(task: &TaskRecord) -> Result<Conversation, String> {
    let mission = vapor_proto::missions::mission_of(task).is_some();
    if let Some(resume) = task.facets.get(vapor_proto::RESUME_FACET) {
        let id = resume["id"].as_str().unwrap_or_default();
        if !vapor_providers::opencode::session_id(id) {
            return Err("Vapor couldn't read the saved OpenCode conversation ID.".into());
        }
        return Ok(Conversation {
            id: id.to_owned(),
            resumed: true,
            mission,
            prompt: resume["prompt"].as_str().map(str::to_owned),
        });
    }
    Ok(Conversation {
        id: new_conversation(),
        resumed: false,
        mission,
        prompt: Some(task.prompt.clone()),
    })
}

pub(super) fn new_conversation() -> String {
    let random = vapor_providers::trail::random_conversation_id().replace('-', "");
    format!("ses_{}", &random[..26])
}

fn saved_options(task: &TaskRecord) -> Option<&serde_json::Value> {
    task.facets
        .get(vapor_proto::RESUME_FACET)
        .and_then(|resume| resume.get("options"))
        .or_else(|| task.facets.get(vapor_providers::session_options::FACET))
}

fn action(home: &Path, task: &TaskRecord) -> Result<Action, String> {
    let started = Started::of(task);
    let family = started.as_ref().map(|started| started.family);
    let family = family.filter(|family| family.client() == Client::OpenCode);
    // The normal local and paid start paths still check availability and ask for confirmation.
    let saved = saved_options(task)
        .and_then(|options| options["model"].as_str())
        .map(str::to_owned);
    // [missions.any-client] Reopening a worker can carry a queued follow-up
    // straight to the client. The personal picker cannot authorize that work.
    let release = started
        .as_ref()
        .and_then(|choice| choice.release.as_deref());
    if vapor_proto::missions::mission_of(task).is_some()
        && (family == Some(Family::DeepSeek)
            || saved
                .as_deref()
                .is_some_and(vapor_core::choice::deepseek_flash)
            || release.is_some_and(vapor_core::choice::deepseek_flash))
    {
        return Err("DeepSeek Flash is unavailable. Choose another model for this mission and start a new worker.".into());
    }
    // A personal Flash conversation keeps its native ID and waits for the person to choose.
    let resume = task.facets.contains_key(vapor_proto::RESUME_FACET);
    let cloud = |model: Option<String>| {
        let retired = model
            .as_deref()
            .is_some_and(vapor_core::choice::deepseek_flash);
        if (retired && !resume) || model.as_deref().is_some_and(|id| !valid_model(id)) {
            return Err("Choose another model in Search OpenRouter.".into());
        }
        Ok(Action::Start {
            model: model.filter(|_| !retired),
            openrouter: true,
            flags: LaunchFlags::default(),
        })
    };
    let Some(family) = family else {
        // Somebody started it by hand. OpenRouter's IDs begin with a lab, and Ollama's have a tag.
        let ours = task.account_id.as_ref() == Some(&login());
        let saved = saved.filter(|_| ours);
        let id = saved.ok_or("This session doesn't run in OpenCode.")?;
        if valid_model(&id) {
            return cloud(Some(id));
        }
        return Ok(Action::Local {
            model: Some(id),
            flags: LaunchFlags::default(),
        });
    };
    if family == Family::Local {
        return Ok(Action::Local {
            model: saved,
            flags: LaunchFlags::default(),
        });
    }
    if saved.is_some() || (resume && family == Family::DeepSeek) {
        return cloud(saved);
    }
    // [sessions.reopen] Only resolve a family shortcut when no release was recorded.
    if family == Family::OpenRouter || release.is_some() {
        return cloud(started.and_then(|choice| choice.release));
    }
    let offer = model_cache::offer(home, &login(), family);
    let offer = offer.ok_or_else(|| format!("OpenCode doesn't offer {}.", family.name()))?;
    cloud(Some(offer.release))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::time::sleep;

    #[tokio::test]
    async fn only_a_receipt_error_reports_a_failed_launch() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let calls = std::cell::Cell::new(0);
        let report = async || {
            calls.set(calls.get() + 1);
            Ok(())
        };
        assert!(mission_receipts::fence(home, "closed"));
        assert!(claim(home, "closed", report()).await.unwrap().is_none());
        assert_eq!(calls.get(), 0);

        let receipt = home.join(".local/state/vapor/starts/blocked");
        std::fs::create_dir(&receipt).unwrap();
        let error = claim(home, "blocked", report()).await.unwrap_err();
        assert!(error.contains("~/.local/state/vapor/starts"), "{error}");
        assert!(!error.contains("already running"));
        assert_eq!(calls.get(), 1);
        std::fs::remove_dir(receipt).unwrap();
        let opening = claim(home, "blocked", report()).await.unwrap().unwrap();
        assert!(!opening.reviewed());
        assert!(claim(home, "blocked", report()).await.unwrap().is_none());
        assert_eq!(calls.get(), 1);
    }

    fn reports(id: Option<&str>) -> (Reports<'_>, UnboundedReceiver<ToDaemon>) {
        let (says, messages) = mpsc::unbounded_channel();
        let request = AttachTaskRequest {
            pid: 11,
            host_id: None,
            session_id: SessionId("s".into()),
            account_id: login(),
            rex_block: None,
            native_session_id: None,
        };
        (
            Reports {
                id,
                request,
                folder: "/w".into(),
                began: Instant::now(),
                says,
            },
            messages,
        )
    }

    fn activity(messages: &mut UnboundedReceiver<ToDaemon>) -> SessionActivity {
        let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
            panic!("expected a status without a reply channel");
        };
        let PoolEvent::SessionStatus { activity, .. } = *event else {
            panic!("expected a session status");
        };
        activity
    }

    #[tokio::test]
    async fn canceling_setup_reports_an_interruption_without_starting_a_client() {
        let (reports, messages) = reports(Some("task"));
        let client = VaporClient::new("http://127.0.0.1:1", None).unwrap();
        assert_eq!(
            run_client(
                Ok(None),
                FirstTurn::Prompt,
                &reports,
                client.clone(),
                "unused".into(),
                None
            )
            .await,
            Ok(130)
        );
        let error = "Could not start OpenCode.".to_owned();
        assert_eq!(
            run_client(
                Err(error.clone()),
                FirstTurn::Prompt,
                &reports,
                client,
                "unused".into(),
                None
            )
            .await,
            Err(error)
        );
        assert!(messages.is_empty());
    }

    // [work.request]
    #[test]
    fn only_personal_sessions_can_report_answers_to_the_local_daemon() {
        use vapor_proto::{home::Role, missions};
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id":"one", "prompt":"Test", "title":"", "provider":"claude",
            "cwd":"/", "project":"/", "rex_session":"", "state":"launching",
            "headline":"", "created_at_secs":1, "updated_at_secs":1
        }))
        .unwrap();
        for local in [false, true] {
            assert_eq!(capture_work(None, local), local);
            assert_eq!(capture_work(Some(&task), local), local);
        }
        for role in [Role::Worker, Role::Chat] {
            task.facets
                .insert(missions::FACET.into(), missions::facet("mission", role));
            assert!(!capture_work(Some(&task), true));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_fast_turn_can_finish_before_the_wrapper_observes_it_working() {
        let (works, changes) = watch::channel(Activity::Starting);
        let (reports, mut messages) = reports(Some("task"));
        works.send_replace(Activity::Working);
        works.send_replace(Activity::Idle);
        let played = async move {
            sleep(REST * 2).await;
            drop(works);
        };
        tokio::join!(follow(changes, FirstTurn::Prompt, &reports), played);
        assert_eq!(activity(&mut messages), SessionActivity::Working);
        assert_eq!(activity(&mut messages), SessionActivity::Idle);
        assert!(messages.is_empty());
    }

    // [limit.other-client] A prepared handoff can reach the TUI without
    // OpenCode ever making a request. A late request clears the warning.
    #[tokio::test(start_paused = true)]
    async fn only_a_missing_first_handoff_request_times_out() {
        let file = Path::new("/work/handoffs/opencode-test.json");
        for start in [FirstTurn::Idle, FirstTurn::Prompt, FirstTurn::Handoff(file)] {
            let (works, changes) = watch::channel(Activity::Starting);
            let (reports, mut messages) = reports(None);
            let played = async move {
                sleep(Duration::from_secs(590)).await;
                works.send_replace(Activity::Starting);
                sleep(Duration::from_secs(20)).await;
                works.send_replace(Activity::Working);
                sleep(Duration::from_secs(610)).await;
                works.send_replace(Activity::Idle);
                sleep(REST * 2).await;
            };
            tokio::join!(follow(changes, start, &reports), played);
            let initial = activity(&mut messages);
            if matches!(start, FirstTurn::Handoff(_)) {
                assert_eq!(initial, SessionActivity::Working);
                let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
                    panic!("expected a handoff timeout");
                };
                assert!(matches!(*event, PoolEvent::SessionStatus {
                    activity: SessionActivity::NeedsYou,
                    attention: Some(TaskAttention { kind: AttentionKind::Error, ref message, .. }),
                    ..
                } if message.starts_with(vapor_proto::HANDOFF_TIMEOUT)
                    && message.contains("opencode-test.json")));
                assert_eq!(activity(&mut messages), SessionActivity::Working);
            } else if initial == SessionActivity::Idle {
                assert_eq!(activity(&mut messages), SessionActivity::Working);
            }
            assert_eq!(activity(&mut messages), SessionActivity::Idle);
            assert!(messages.is_empty());
        }
    }

    // [sessions.live] [queue.unsure]
    #[tokio::test(start_paused = true)]
    async fn a_fast_failure_waits_for_the_person_until_the_next_turn() {
        use vapor_providers::opencode::allowance::PENDING;

        for start in [FirstTurn::Idle, FirstTurn::Prompt] {
            let (works, changes) = watch::channel(Activity::Starting);
            let (reports, mut messages) = reports(Some("task"));
            let played = async move {
                sleep(REST).await;
                // A refusal can replace Working before the receiver wakes.
                works.send_replace(Activity::Working);
                works.send_replace(Activity::Failed(PENDING));
                sleep(REST * 2).await;
                works.send_replace(Activity::Working);
                sleep(REST).await;
                works.send_replace(Activity::Idle);
                sleep(REST * 2).await;
            };
            tokio::join!(follow(changes, start, &reports), played);
            let initial = if matches!(start, FirstTurn::Prompt) {
                SessionActivity::Working
            } else {
                SessionActivity::Idle
            };
            assert_eq!(activity(&mut messages), initial);
            let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
                panic!("expected the broker error");
            };
            assert!(matches!(*event, PoolEvent::SessionStatus {
                activity: SessionActivity::NeedsYou,
                attention: Some(TaskAttention { kind: AttentionKind::Error, ref message, .. }),
                ..
            } if message == PENDING));
            let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
                panic!("expected the next turn");
            };
            assert!(matches!(*event, PoolEvent::SessionStatus {
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(ref detail),
                ..
            } if detail == vapor_proto::LiveActivity::Working.label()));
            assert_eq!(activity(&mut messages), SessionActivity::Idle);
            assert!(messages.is_empty());
        }
    }

    // [sessions.live]
    #[tokio::test(start_paused = true)]
    async fn a_resumed_session_works_until_opencode_retries_or_the_wait_expires() {
        for retries in [true, false] {
            let (works, changes) = watch::channel(Activity::Starting);
            let (reports, mut messages) = reports(Some("task"));
            let played = async move {
                sleep(REST).await;
                works.send_replace(Activity::Retrying {
                    reason: "Try again",
                    until: tokio::time::Instant::now() + REST * 2,
                });
                sleep(if retries { REST } else { REST * 4 }).await;
                works.send_replace(Activity::Working);
                sleep(REST * 2).await;
                works.send_replace(Activity::Idle);
                sleep(REST * 2).await;
            };
            tokio::join!(follow(changes, FirstTurn::Idle, &reports), played);
            assert_eq!(activity(&mut messages), SessionActivity::Idle);
            assert_eq!(activity(&mut messages), SessionActivity::Working);
            if !retries {
                let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
                    panic!("expected the retry deadline to report an error");
                };
                assert!(matches!(*event, PoolEvent::SessionStatus {
                    activity: SessionActivity::NeedsYou,
                    attention: Some(TaskAttention { kind: AttentionKind::Error, ref message, .. }),
                    ..
                } if message == "Try again"));
                assert_eq!(activity(&mut messages), SessionActivity::Working);
            }
            assert_eq!(activity(&mut messages), SessionActivity::Idle);
            assert!(messages.is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_replaces_a_scheduled_idle_report() {
        let (works, changes) = watch::channel(Activity::Starting);
        let (reports, mut messages) = reports(Some("task"));
        let played = async move {
            works.send_replace(Activity::Idle);
            sleep(REST / 2).await;
            works.send_replace(Activity::Failed("Stopped"));
            sleep(REST * 2).await;
        };
        tokio::join!(follow(changes, FirstTurn::Prompt, &reports), played);
        assert_eq!(activity(&mut messages), SessionActivity::Working);
        assert_eq!(activity(&mut messages), SessionActivity::NeedsYou);
        assert!(messages.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waits_for_the_person_only_when_its_turn_is_over() {
        let works = watch::Sender::new(Activity::Starting);
        let (reports, mut messages) = reports(Some("task"));
        let followed = follow(works.subscribe(), FirstTurn::Prompt, &reports);
        let played = async move {
            sleep(REST * 2).await;
            for rest in [REST / 2, REST * 2, REST / 2] {
                works.send_replace(Activity::Working);
                sleep(Duration::from_secs(30)).await;
                works.send_replace(Activity::Idle);
                sleep(rest).await;
            }
        };
        tokio::join!(followed, played);
        for expected in [
            SessionActivity::Working,
            SessionActivity::Idle,
            SessionActivity::Working,
        ] {
            assert_eq!(activity(&mut messages), expected);
        }
        assert!(messages.is_empty());
    }

    #[test]
    fn setup_queues_the_question_then_the_new_conversation_without_a_daemon_reply() {
        let (reports, mut messages) = reports(Some("task"));
        reports.starting(None);
        let native = "ses_abcdefghijklmnopqrstuvwxyz";
        reports.launched(
            Some(native.into()),
            &selection("local-test", true),
            SessionPolicy::default(),
        );

        let attach = |messages: &mut UnboundedReceiver<ToDaemon>| {
            let ToDaemon::Register(Registration::Attach(_, attachment)) =
                messages.try_recv().unwrap()
            else {
                panic!("expected an attachment");
            };
            attachment
        };
        assert_eq!(
            attach(&mut messages).request.request.native_session_id,
            None
        );
        assert_eq!(activity(&mut messages), SessionActivity::NeedsYou);
        let launched = attach(&mut messages);
        assert_eq!(
            launched.request.request.native_session_id.as_deref(),
            Some(native)
        );
        assert_eq!(launched.choices.choice.unwrap().family, Family::Local);
        let options = launched.choices.options.unwrap();
        assert_eq!(options.model.as_deref(), Some("local-test"));
        assert_eq!(options.permissions, "auto");
        assert!(options.retries);
        assert!(messages.is_empty());
        for (id, family) in [
            ("z-ai/glm-5.3-flash", Family::Glm),
            ("other/model", Family::OpenRouter),
        ] {
            reports.launched(
                Some(native.into()),
                &selection(id, false),
                SessionPolicy::default(),
            );
            let changed = attach(&mut messages);
            assert_eq!(
                changed.request.request.native_session_id.as_deref(),
                Some(native)
            );
            assert_eq!(changed.choices.choice.unwrap().family, family);
            assert_eq!(changed.choices.options.unwrap().model.as_deref(), Some(id));
            assert_eq!(changed.request.launch.unwrap().model, id);
        }
        assert_eq!(selection("lab/local", true).family, Family::Local);
    }

    #[tokio::test]
    async fn a_session_started_by_hand_has_a_conversation_from_its_first_request() {
        let (reports, mut messages) = reports(None);
        let adopted = |messages: &mut UnboundedReceiver<ToDaemon>| {
            let ToDaemon::Register(Registration::Adopt(adopted)) = messages.try_recv().unwrap()
            else {
                panic!("expected a session that the daemon has no record of");
            };
            assert_eq!(adopted.request.cwd, "/w");
            assert_eq!(adopted.request.account_id, login());
            let options = adopted.choices.options.unwrap();
            assert_eq!(options.model.as_deref(), Some("gemma:2b"));
            adopted.request.native_session_id
        };
        let policy = SessionPolicy::default();
        reports.launched(None, &selection("gemma:2b", true), policy);
        assert_eq!(adopted(&mut messages), None);

        // Nobody asked for anything.
        let asked = watch::Sender::new(None);
        let ends = asked.subscribe();
        drop(asked);
        reports
            .begun(ends, "ses_1".into(), &selection("gemma:2b", true), policy)
            .await;
        assert!(messages.is_empty());

        let asked = watch::Sender::new(Some("@README.md  Shorten this\nand that".to_owned()));
        reports
            .begun(
                asked.subscribe(),
                "ses_1".into(),
                &selection("gemma:2b", true),
                policy,
            )
            .await;
        assert_eq!(adopted(&mut messages).as_deref(), Some("ses_1"));
        let ToDaemon::Event(event, None, _) = messages.try_recv().unwrap() else {
            panic!("expected a title");
        };
        assert!(
            matches!(&*event, PoolEvent::SessionTitle { title, .. } if title == "README.md Shorten this"),
            "{event:?}"
        );
        assert!(messages.is_empty());
    }

    // [sessions.reopen]
    #[test]
    fn a_session_started_by_hand_opens_again_with_its_model() {
        let of = |login: &str, model: &str| {
            let task = serde_json::from_value(json!({
                "id": "session-1", "prompt": "", "title": "w", "provider": "claude",
                "cwd": "/w", "project": "w", "rex_session": "", "state": "launching",
                "headline": "", "created_at_secs": 1, "updated_at_secs": 1, "account_id": login,
                "facets": {vapor_providers::session_options::FACET: {"model": model}},
            }));
            action(Path::new("/"), &task.unwrap())
        };
        let paid = "qwen/qwen4-coder".to_owned();
        assert_eq!(
            of("opencode", &paid),
            Ok(Action::Start {
                model: Some(paid.clone()),
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        );
        for local in ["gemma:2b", "hf.co/lab/model:q4"] {
            assert_eq!(
                of("opencode", local),
                Ok(Action::Local {
                    model: Some(local.into()),
                    flags: LaunchFlags::default(),
                })
            );
        }
        assert!(of("claude:a", "opus").is_err());
    }

    // [sessions.reopen]
    #[tokio::test]
    async fn a_resumed_conversation_waits_for_input() {
        let (reports, mut messages) = reports(Some("task"));
        let (works, working) = watch::channel(Activity::Starting);
        drop(works);
        follow(working, FirstTurn::Idle, &reports).await;
        assert_eq!(activity(&mut messages), SessionActivity::Idle);
        assert!(messages.is_empty());
    }

    // [sessions.reopen]
    #[test]
    fn opencode_reuses_the_conversation_without_resending_the_first_request() {
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
            "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
            "facets": {"vapor.choice": {"family": "local"}},
        }))
        .unwrap();
        let first = conversation(&task).unwrap();
        assert!(first.id.starts_with("ses_"));
        assert_eq!(first.prompt.as_deref(), Some("Look around"));
        task.facets
            .insert(vapor_proto::RESUME_FACET.into(), json!({"id":first.id}));
        task.facets.insert(
            vapor_providers::session_options::FACET.into(),
            json!({"model":"local-test"}),
        );
        assert_eq!(
            action(Path::new("/"), &task),
            Ok(Action::Local {
                model: Some("local-test".into()),
                flags: LaunchFlags::default(),
            })
        );
        let next = conversation(&task).unwrap();
        assert_eq!(next.id, first.id);
        assert_eq!(next.prompt, None);
        task.facets
            .insert(vapor_proto::RESUME_FACET.into(), json!({"id":""}));
        assert!(conversation(&task).is_err());
    }

    // [missions.any-client] [sessions.reopen] A queued worker reply is an
    // instruction for the assigned model, even after that model retires.
    #[test]
    fn a_retired_mission_worker_cannot_send_a_follow_up_to_a_replacement() {
        let home = tempfile::tempdir().unwrap();
        let flash = "deepseek/deepseek-v4.1-flash-1214";
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id":"one","prompt":"Fix the test","title":"","provider":"claude",
            "cwd":"/","project":"/","rex_session":"","state":"launching",
            "headline":"","created_at_secs":1,"updated_at_secs":1,
            "account_id":"opencode",
            "facets":{
                vapor_proto::missions::FACET:{"mission_id":"test","role":"worker"},
                vapor_proto::RESUME_FACET:{"id":"ses_12345678901234567890123456","prompt":"Run it again"}
            }
        })).unwrap();
        let next = conversation(&task).unwrap();
        assert!(next.mission && next.resumed);
        assert_eq!(next.prompt.as_deref(), Some("Run it again"));
        for (family, release, pin) in [
            ("deepseek", None, Some(flash)),
            ("deepseek", None, None),
            ("openrouter", Some(flash), None),
            ("openrouter", None, Some(flash)),
            ("local", None, Some("deepseek-v4-flash:latest")),
        ] {
            task.facets.insert(
                Started::FACET.into(),
                json!({"family":family,"release":release}),
            );
            task.facets.get_mut(vapor_proto::RESUME_FACET).unwrap()["options"] =
                json!({"model":pin});
            assert!(
                action(home.path(), &task).is_err(),
                "{family} {release:?} {pin:?}"
            );
        }
        task.facets
            .insert(Started::FACET.into(), json!({"family":"kimi"}));
        task.facets.get_mut(vapor_proto::RESUME_FACET).unwrap()["options"] =
            json!({"model":"moonshotai/kimi-k3"});
        assert!(
            matches!(action(home.path(),&task),Ok(Action::Start {model: Some(id), ..}) if id == "moonshotai/kimi-k3")
        );
    }

    // [sessions.reopen] [prompt.choice]
    #[test]
    fn deepseek_flash_resumes_wait_for_an_explicit_model_in_the_same_conversation() {
        let home = tempfile::tempdir().unwrap();
        let flash = "deepseek/deepseek-v4.1-flash-1214";
        let native = "ses_12345678901234567890123456";
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
            "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
            "account_id": "opencode",
            "facets": { vapor_proto::RESUME_FACET: {"id":native, "options":{"model":flash}} },
        }))
        .unwrap();
        let ask = || {
            Ok(Action::Start {
                model: None,
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        };
        assert_eq!(action(home.path(), &task), ask());
        task.facets
            .insert(Started::FACET.into(), json!({"family":"deepseek"}));
        assert_eq!(action(home.path(), &task), ask());
        task.facets.insert(
            vapor_proto::RESUME_FACET.into(),
            json!({"id": native, "options":{"model":"lab/chosen"}}),
        );
        assert_eq!(
            action(home.path(), &task),
            Ok(Action::Start {
                model: Some("lab/chosen".into()),
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        );
        task.facets
            .insert(vapor_proto::RESUME_FACET.into(), json!({"id":native}));
        assert_eq!(action(home.path(), &task), ask());
        task.facets.insert(
            Started::FACET.into(),
            json!({"family":"openrouter", "release":flash}),
        );
        assert_eq!(action(home.path(), &task), ask());
        let next = conversation(&task).unwrap();
        assert!(next.resumed);
        assert_eq!(next.id, native);
        assert_eq!(next.prompt, None);
        task.facets.remove(vapor_proto::RESUME_FACET);
        assert!(action(home.path(), &task).is_err());
    }

    // [sessions.reopen] A saved release takes precedence over a newer shortcut.
    #[test]
    fn a_named_opencode_release_survives_a_change_of_default() {
        let home = tempfile::tempdir().unwrap();
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id":"one", "prompt":"Continue", "title":"", "provider":"claude",
            "cwd":"/", "project":"/", "rex_session":"", "state":"launching",
            "headline":"", "created_at_secs":1, "updated_at_secs":1,
            "account_id":"opencode", "facets":{
                Started::FACET:{"family":"kimi","release":"moonshotai/kimi-k3"},
                vapor_proto::RESUME_FACET:{"id":"ses_12345678901234567890123456"}
            }
        }))
        .unwrap();
        let picked = |task: &TaskRecord| match action(home.path(), task).unwrap() {
            Action::Start { model, .. } => model.unwrap(),
            _ => panic!("expected a paid start"),
        };
        assert_eq!(picked(&task), "moonshotai/kimi-k3");
        task.facets.get_mut(Started::FACET).unwrap()["release"] = json!("invalid");
        assert!(action(home.path(), &task).is_err());
        task.facets.get_mut(vapor_proto::RESUME_FACET).unwrap()["options"] =
            json!({"model":"lab/newer"});
        assert_eq!(picked(&task), "lab/newer");
    }

    #[test]
    fn the_record_names_the_model() {
        let home = tempfile::tempdir().unwrap();
        let of = |family: &str| {
            let task = serde_json::from_value(json!({
                "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
                "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
                "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
                "facets": {"vapor.choice": {"family": family}},
            }));
            action(home.path(), &task.unwrap())
        };
        assert_eq!(
            of("local"),
            Ok(Action::Local {
                model: None,
                flags: LaunchFlags::default(),
            })
        );
        let Ok(Action::Start {
            model: Some(kimi), ..
        }) = of("kimi")
        else {
            panic!("Kimi has no release")
        };
        assert_eq!(kimi, "moonshotai/kimi-k3.1-pro");
        assert!(super::super::valid_model(&kimi), "{kimi}");
        assert_eq!(
            of("openrouter"),
            Ok(Action::Start {
                model: None,
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        );
        assert!(of("opus").is_err());
    }

    #[test]
    fn openrouter_starts_with_the_model_chosen_in_the_prompt() {
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
            "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
            "facets": {Started::FACET: {"family": "openrouter", "release": "lab/coder"}},
        }))
        .unwrap();
        assert_eq!(
            action(Path::new("/"), &task),
            Ok(Action::Start {
                model: Some("lab/coder".into()),
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        );
        task.facets.get_mut(Started::FACET).unwrap()["release"] = json!("bad id");
        assert!(action(Path::new("/"), &task).is_err());
    }

    #[test]
    fn reopened_sessions_read_saved_options_from_resume_facet() {
        let mut task: TaskRecord = serde_json::from_value(json!({
            "id": "one", "prompt": "Look around", "title": "", "provider": "claude",
            "cwd": "/", "project": "/", "rex_session": "", "state": "launching",
            "headline": "", "created_at_secs": 1, "updated_at_secs": 1,
            "account_id": "opencode",
            "facets": {
                vapor_proto::RESUME_FACET: {
                    "id": "ses_12345678901234567890123456",
                    "options": {"model": "qwen/qwen4-coder", "permissions": "no-copy:off", "retries": false}
                }
            },
        }))
        .unwrap();
        let opts = saved_options(&task).expect("resume options");
        assert_eq!(opts["permissions"], "no-copy:off");
        assert_eq!(
            action(Path::new("/"), &task),
            Ok(Action::Start {
                model: Some("qwen/qwen4-coder".into()),
                openrouter: true,
                flags: LaunchFlags::default(),
            })
        );
        // Resume options take precedence over session_options::FACET when both exist.
        task.facets.insert(
            vapor_providers::session_options::FACET.into(),
            json!({"model": "other/model", "permissions": "auto", "retries": true}),
        );
        assert_eq!(saved_options(&task).unwrap()["permissions"], "no-copy:off");
    }
}
