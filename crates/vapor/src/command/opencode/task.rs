// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An OpenCode session that Vapor's screen or a mission started in a Rex pane.

use super::{Action, Conversation, finish, personal};
use crate::client::{VaporClient, spawn_session_task};
use crate::command::{
    own_record,
    to_daemon::{self, Registration, ToDaemon},
};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use vapor_proto::dispatch::{Attachment, Launched, Started};
use vapor_proto::home::{Client, Family};
use vapor_proto::{
    AccountId, AttachTaskRequest, AttentionKind, PoolEvent, ProviderKind, SessionActivity,
    SessionId, TaskAttention, TaskRecord,
};
use vapor_providers::{host_identity, mission_receipts, model_cache, session_options::WithOptions};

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
) -> Result<bool, String> {
    let opening = mission_receipts::opening(id);
    match mission_receipts::try_claim(home, id, &opening, std::process::id()) {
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
    let home = vapor_os::paths::local_client_home()
        .ok_or("Set HOME to an absolute path before running vapor opencode.")?;
    let client = VaporClient::from_env()?;
    if !claim(&home, id, client.task_launch_failed(id)).await? {
        eprintln!("This session was closed or is already running.");
        return Ok(1);
    }
    let pid = std::process::id();
    let task = own_record(&client, id).await?;
    let (began, now) = (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH));
    let now = now.unwrap_or_default().as_secs();
    let session = SessionId::new(pid, now);
    let conversation = match conversation(&task) {
        Ok(conversation) => conversation,
        Err(why) => {
            let _ = client.task_launch_failed(id).await;
            return Err(why);
        }
    };
    let prompted = conversation.prompt.is_some();
    let native = conversation.id.clone();
    let request = AttachTaskRequest {
        pid,
        host_id: host_identity::load_host_id(&home),
        session_id: session.clone(),
        account_id: login(),
        rex_block: crate::rex::RexEnv::detect().block,
        native_session_id: task
            .facets
            .contains_key(vapor_proto::RESUME_FACET)
            .then(|| native.clone()),
    };
    let (says, messages) = mpsc::unbounded_channel();
    let mut sender = spawn_session_task(
        &tokio::runtime::Handle::current(),
        to_daemon::tell(client, session.0.clone(), messages, Default::default()),
    );
    let mut reports = Reports { id, request, says };
    reports.starting(now);
    let started = match action(&home, &task) {
        Ok(action) => personal(action, Some(conversation)).await,
        Err(why) => Err(why),
    };
    if let Ok(Some(running)) = &started {
        reports.launched(native, running.model().to_owned());
    }
    let result = run_client(started, prompted, &reports).await;
    reports.event(PoolEvent::SessionEnded {
        session_id: session,
        account_id: login(),
        provider: ProviderKind::Claude,
        cwd: task.cwd,
        exit_code: *result.as_ref().unwrap_or(&1),
        transcript_path: None,
        duration_secs: began.elapsed().as_secs(),
    });
    drop(reports);
    // Allow the final report to reach a local daemon, but never wait for a retry.
    if timeout(Duration::from_millis(250), &mut sender)
        .await
        .is_err()
    {
        sender.abort();
    }
    result
}

/// The broker must keep serving the client while the daemon is away.
struct Reports<'a> {
    id: &'a str,
    request: AttachTaskRequest,
    says: mpsc::UnboundedSender<ToDaemon>,
}

impl Reports<'_> {
    fn starting(&self, now: u64) {
        self.attach(None);
        // The person agrees to the cost here, and may be looking at something else.
        let asks = TaskAttention {
            kind: AttentionKind::Question,
            message: "OpenCode asks before it starts.".into(),
            since_secs: now,
        };
        self.status(SessionActivity::NeedsYou, Some(asks));
    }

    fn launched(&mut self, native: String, model: String) {
        self.request.native_session_id = Some(native);
        self.attach(Some(Launched {
            client: Client::OpenCode,
            model,
            effort: None,
            changed: false,
        }));
    }

    fn attach(&self, launch: Option<Launched>) {
        let options = launch.as_ref().map(|ran| {
            Box::new(vapor_providers::rex_recovery::Options {
                model: Some(ran.model.clone()),
                permissions: "off".into(),
                ..Default::default()
            })
        });
        let attachment = WithOptions {
            request: Attachment {
                request: self.request.clone(),
                launch,
            },
            options,
        };
        let registration = Registration::Attach(self.id.to_owned(), attachment);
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
        let _ = self.says.send(ToDaemon::Event(Box::new(event), None));
    }
}

async fn run_client(
    started: Result<Option<super::Running>, String>,
    prompted: bool,
    reports: &Reports<'_>,
) -> Result<i32, String> {
    let Some(running) = started? else {
        // Report an interrupt to the shell and the mission. No client ran a turn.
        return Ok(130);
    };
    let works = running.works();
    let finished = finish(Some(running));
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
fn conversation(task: &TaskRecord) -> Result<Conversation, String> {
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
    let random = vapor_providers::trail::random_conversation_id().replace('-', "");
    Ok(Conversation {
        id: format!("ses_{}", &random[..26]),
        prompt: Some(task.prompt.clone()),
    })
}

fn action(home: &Path, task: &TaskRecord) -> Result<Action, String> {
    let family = Started::of(task).map(|started| started.family);
    let family = family
        .filter(|family| family.client() == Client::OpenCode)
        .ok_or("This session doesn't run in OpenCode.")?;
    // The normal local and paid start paths still check availability and ask for confirmation.
    let saved = task
        .facets
        .get(vapor_providers::session_options::FACET)
        .and_then(|options| options["model"].as_str())
        .map(str::to_owned);
    if family == Family::Local {
        return Ok(Action::Local(saved));
    }
    if saved.is_some() {
        return Ok(Action::Start(saved));
    }
    let offer = model_cache::offer(home, &login(), family);
    let offer = offer.ok_or_else(|| format!("OpenCode doesn't offer {}.", family.name()))?;
    Ok(Action::Start(Some(offer.release)))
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
        assert!(!claim(home, "closed", report()).await.unwrap());
        assert_eq!(calls.get(), 0);

        let receipt = home.join(".local/state/vapor/starts/blocked");
        std::fs::create_dir(&receipt).unwrap();
        let error = claim(home, "blocked", report()).await.unwrap_err();
        assert!(error.contains("~/.local/state/vapor/starts"), "{error}");
        assert!(!error.contains("already running"));
        assert_eq!(calls.get(), 1);
        std::fs::remove_dir(receipt).unwrap();
        assert!(claim(home, "blocked", report()).await.unwrap());
        assert!(!claim(home, "blocked", report()).await.unwrap());
        assert_eq!(calls.get(), 1);
    }

    fn reports() -> (Reports<'static>, UnboundedReceiver<ToDaemon>) {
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
                id: "task",
                request,
                says,
            },
            messages,
        )
    }

    fn activity(messages: &mut UnboundedReceiver<ToDaemon>) -> SessionActivity {
        let ToDaemon::Event(event, None) = messages.try_recv().unwrap() else {
            panic!("expected a status without a reply channel");
        };
        let PoolEvent::SessionStatus { activity, .. } = *event else {
            panic!("expected a session status");
        };
        activity
    }

    #[tokio::test]
    async fn canceling_setup_reports_an_interruption_without_starting_a_client() {
        let (reports, messages) = reports();
        assert_eq!(run_client(Ok(None), true, &reports).await, Ok(130));
        let error = "Could not start OpenCode.".to_owned();
        assert_eq!(
            run_client(Err(error.clone()), true, &reports).await,
            Err(error)
        );
        assert!(messages.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waits_for_the_person_only_when_its_turn_is_over() {
        let works = watch::Sender::new(false);
        let (reports, mut messages) = reports();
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
        let (mut reports, mut messages) = reports();
        reports.starting(1);
        let native = "ses_abcdefghijklmnopqrstuvwxyz";
        reports.launched(native.into(), "local-test".into());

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
        assert_eq!(
            launched.options.unwrap().model.as_deref(),
            Some("local-test")
        );
        assert!(messages.is_empty());
    }

    // [sessions.reopen]
    #[tokio::test]
    async fn a_resumed_conversation_waits_for_input() {
        let (reports, mut messages) = reports();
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
            Ok(Action::Local(Some("local-test".into())))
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
        assert_eq!(of("local"), Ok(Action::Local(None)));
        let Ok(Action::Start(Some(kimi))) = of("kimi") else {
            panic!("Kimi has no release")
        };
        assert!(super::super::valid_model(&kimi), "{kimi}");
        assert!(of("opus").is_err());
    }
}
