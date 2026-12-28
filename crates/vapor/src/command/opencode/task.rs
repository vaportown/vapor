// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! OpenCode sessions in Vapor's list. Vapor's screen or a mission opened them in a Rex pane, or
//! somebody started them by hand.

use super::{
    Action, Conversation, LaunchFlags, SessionPolicy, finish, home, personal, valid_model,
    wallet::now,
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
use tokio::time::timeout;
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
    let prompted = conversation.prompt.is_some();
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
    if let Ok(Some(running)) = &started {
        reports.launched(Some(native), running.model(), running.policy());
    }
    let result = run_client(started, prompted, &reports, client).await;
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
        prompt: None,
    };
    let native = conversation.id.clone();
    let Some(running) = personal(action, Some(conversation), None).await? else {
        return Ok(0);
    };
    let (asked, model, policy) = (
        running.asked(),
        running.model().to_owned(),
        running.policy(),
    );
    let folder = folder.to_string_lossy().into_owned();
    let (reports, sender) = Reports::new(None, &home, folder, client.clone());
    reports.launched(None, &model, policy);
    let result = {
        let runs = run_client(Ok(Some(running)), false, &reports, client);
        tokio::pin!(runs);
        tokio::select! {
            result = &mut runs => result,
            () = reports.begun(asked, native, &model, policy) => runs.await,
        }
    };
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
        let asks = TaskAttention {
            kind: AttentionKind::Question,
            message: "OpenCode asks before it starts.".into(),
            since_secs: now().unwrap_or_default(),
        };
        self.status(SessionActivity::NeedsYou, Some(asks));
    }

    fn launched(&self, native: Option<String>, model: &str, policy: SessionPolicy) {
        self.register(native, Some(model.to_owned()), policy);
    }

    /// OpenCode saves a conversation with its first request. Before that there is nothing to
    /// open again, so the daemon hears of the conversation only here, and of a title with it.
    async fn begun(
        &self,
        mut asked: watch::Receiver<Option<String>>,
        native: String,
        model: &str,
        policy: SessionPolicy,
    ) {
        let title = match asked.wait_for(Option::is_some).await {
            Ok(words) => words.as_deref().and_then(title),
            Err(_) => return,
        };
        self.launched(Some(native), model, policy);
        if let Some(title) = title {
            self.event(PoolEvent::SessionTitle {
                session_id: self.request.session_id.clone(),
                title,
            });
        }
    }

    fn register(&self, native: Option<String>, model: Option<String>, policy: SessionPolicy) {
        let options = model.as_ref().map(|model| {
            Box::new(vapor_providers::rex_recovery::Options {
                model: Some(model.clone()),
                permissions: policy.approval_mode.as_str().into(),
                retries: policy.automation.continue_turns,
                ..Default::default()
            })
        });
        let choices = Choices {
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

    fn status(&self, activity: SessionActivity, attention: Option<TaskAttention>) {
        self.event(PoolEvent::SessionStatus {
            session_id: self.request.session_id.clone(),
            activity,
            attention,
            detail: None,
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

async fn run_client(
    started: Result<Option<super::Running>, String>,
    prompted: bool,
    reports: &Reports<'_>,
    client: VaporClient,
) -> Result<i32, String> {
    let Some(running) = started? else {
        // Report an interrupt to the shell and the mission. No client ran a turn.
        return Ok(130);
    };
    let works = running.works();
    let questions = running.questions(client, reports.request.session_id.0.clone());
    let finished = async {
        let client = finish(Some(running));
        tokio::pin!(client);
        tokio::select! {result=&mut client=>result,()=questions=>client.await}
    };
    tokio::pin!(finished);
    tokio::select! {
        result = &mut finished => result,
        () = follow(works, prompted, reports) => finished.await,
    }
}

/// A resumed conversation waits for input. With an initial prompt, OpenCode needs a moment
/// to send it and already counts as working.
async fn follow(mut works: watch::Receiver<bool>, prompted: bool, reports: &Reports<'_>) {
    if !prompted {
        reports.status(SessionActivity::Idle, None);
        if works.wait_for(|works| *works).await.is_err() {
            return;
        }
    }
    reports.status(SessionActivity::Working, None);
    let mut begins = works.wait_for(|works| *works).await.is_ok();
    while begins && works.wait_for(|works| !works).await.is_ok() {
        let next = timeout(REST, works.wait_for(|works| *works)).await;
        begins = match next.map(|next| next.is_ok()) {
            Ok(begins) => begins,
            Err(_) => {
                reports.status(SessionActivity::Idle, None);
                let begins = works.wait_for(|works| *works).await.is_ok();
                if begins {
                    reports.status(SessionActivity::Working, None);
                }
                begins
            }
        };
    }
}

/// OpenCode creates this exact ID on first use. Continuing the last session could pick
/// another pane's conversation, and replaying the original prompt could repeat its work.
pub(super) fn conversation(task: &TaskRecord) -> Result<Conversation, String> {
    if let Some(resume) = task.facets.get(vapor_proto::RESUME_FACET) {
        let id = resume["id"].as_str().unwrap_or_default();
        if !id
            .strip_prefix("ses_")
            .is_some_and(|s| s.len() == 26 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err("Vapor couldn't read the saved OpenCode conversation ID.".into());
        }
        return Ok(Conversation {
            id: id.to_owned(),
            prompt: resume["prompt"].as_str().map(str::to_owned),
        });
    }
    Ok(Conversation {
        id: new_conversation(),
        prompt: Some(task.prompt.clone()),
    })
}

fn new_conversation() -> String {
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
    let Some(family) = family else {
        // Somebody started it by hand. OpenRouter's IDs begin with a lab, and Ollama's have a tag.
        let ours = task.account_id.as_ref() == Some(&login());
        let saved = saved.filter(|_| ours);
        let id = saved.ok_or("This session doesn't run in OpenCode.")?;
        return Ok(if valid_model(&id) {
            Action::Start {
                model: Some(id),
                openrouter: true,
                flags: LaunchFlags::default(),
            }
        } else {
            Action::Local {
                model: Some(id),
                flags: LaunchFlags::default(),
            }
        });
    };
    if family == Family::Local {
        return Ok(Action::Local {
            model: saved,
            flags: LaunchFlags::default(),
        });
    }
    if saved.is_some() {
        return Ok(Action::Start {
            model: saved,
            openrouter: true,
            flags: LaunchFlags::default(),
        });
    }
    if family == Family::OpenRouter {
        let model = started.and_then(|choice| choice.release);
        if model.as_deref().is_some_and(|id| !valid_model(id)) {
            return Err("Choose another model in Search OpenRouter.".into());
        }
        return Ok(Action::Start {
            model,
            openrouter: true,
            flags: LaunchFlags::default(),
        });
    }
    let offer = model_cache::offer(home, &login(), family);
    let offer = offer.ok_or_else(|| format!("OpenCode doesn't offer {}.", family.name()))?;
    Ok(Action::Start {
        model: Some(offer.release),
        openrouter: true,
        flags: LaunchFlags::default(),
    })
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
            run_client(Ok(None), true, &reports, client.clone()).await,
            Ok(130)
        );
        let error = "Could not start OpenCode.".to_owned();
        assert_eq!(
            run_client(Err(error.clone()), true, &reports, client).await,
            Err(error)
        );
        assert!(messages.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waits_for_the_person_only_when_its_turn_is_over() {
        let works = watch::Sender::new(false);
        let (reports, mut messages) = reports(Some("task"));
        let followed = follow(works.subscribe(), true, &reports);
        let played = async move {
            sleep(REST * 2).await;
            for rest in [REST / 2, REST * 2, REST / 2] {
                works.send_replace(true);
                sleep(Duration::from_secs(30)).await;
                works.send_replace(false);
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
        reports.launched(Some(native.into()), "local-test", SessionPolicy::default());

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
        let options = launched.choices.options.unwrap();
        assert_eq!(options.model.as_deref(), Some("local-test"));
        assert_eq!(options.permissions, "auto");
        assert!(options.retries);
        assert!(messages.is_empty());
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
        reports.launched(None, "gemma:2b", policy);
        assert_eq!(adopted(&mut messages), None);

        // Nobody asked for anything.
        let asked = watch::Sender::new(None);
        let ends = asked.subscribe();
        drop(asked);
        reports
            .begun(ends, "ses_1".into(), "gemma:2b", policy)
            .await;
        assert!(messages.is_empty());

        let asked = watch::Sender::new(Some("@README.md  Shorten this\nand that".to_owned()));
        reports
            .begun(asked.subscribe(), "ses_1".into(), "gemma:2b", policy)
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
        let (works, working) = watch::channel(false);
        drop(works);
        follow(working, false, &reports).await;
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
        assert_eq!(kimi, "moonshotai/kimi-k3");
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
