// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! An OpenCode session that Vapor's screen or a mission started in a Rex pane.

use super::{Action, finish, personal};
use crate::client::VaporClient;
use crate::command::own_record;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio::time::timeout;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Family};
use vapor_proto::{
    AccountId, AttachTaskRequest, AttentionKind, PoolEvent, ProviderKind, SessionActivity,
    SessionId, TaskAttention, TaskRecord,
};
use vapor_providers::{host_identity, mission_receipts, model_cache};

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
    let request = AttachTaskRequest {
        pid,
        host_id: host_identity::load_host_id(&home),
        session_id: session.clone(),
        account_id: login(),
        rex_block: crate::rex::RexEnv::detect().block,
        native_session_id: None,
    };
    if let Err(error) = client.attach_task(id, &request).await {
        eprintln!("vapor: warning: failed to attach session `{id}`: {error}");
    }
    let status = |activity, attention| PoolEvent::SessionStatus {
        session_id: session.clone(),
        activity,
        attention,
        detail: None,
    };
    // The person agrees to the cost here, and may be looking at something else.
    let asks = TaskAttention {
        kind: AttentionKind::Question,
        message: "OpenCode asks before it starts.".into(),
        since_secs: now,
    };
    let event = status(SessionActivity::NeedsYou, Some(asks));
    let _ = client.emit_event(&event).await;
    let say = async |activity| {
        let _ = client.emit_event(&status(activity, None)).await;
    };
    let started = start(&home, &task).await;
    let result = if let Ok(Some(running)) = &started {
        let launch = vapor_proto::dispatch::Launched {
            client: Client::OpenCode,
            model: running.model().to_owned(),
            effort: None,
            changed: false,
        };
        let attachment = vapor_proto::dispatch::Attachment {
            request,
            launch: Some(launch),
        };
        // The broker must serve the client even if the daemon stops answering.
        let work = run_client(started, say);
        tokio::pin!(work);
        tokio::select! {
            result = &mut work => result,
            _ = client.attach_launch(id, &attachment) => work.await,
        }
    } else {
        run_client(started, say).await
    };
    let ended = PoolEvent::SessionEnded {
        session_id: session.clone(),
        account_id: login(),
        provider: ProviderKind::Claude,
        cwd: task.cwd,
        exit_code: *result.as_ref().unwrap_or(&1),
        transcript_path: None,
        duration_secs: began.elapsed().as_secs(),
    };
    let _ = client.emit_event(&ended).await;
    result
}

async fn run_client(
    started: Result<Option<super::Running>, String>,
    say: impl AsyncFn(SessionActivity),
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
        () = follow(works, say) => finished.await,
    }
}

/// Says when the model works, and when it waits for the person. It gets a prompt at the start,
/// but OpenCode needs a moment to send it.
async fn follow(mut works: watch::Receiver<bool>, say: impl AsyncFn(SessionActivity)) {
    say(SessionActivity::Working).await;
    let mut begins = works.wait_for(|works| *works).await.is_ok();
    while begins && works.wait_for(|works| !works).await.is_ok() {
        let next = timeout(REST, works.wait_for(|works| *works)).await;
        begins = match next.map(|next| next.is_ok()) {
            Ok(begins) => begins,
            Err(_) => {
                say(SessionActivity::Idle).await;
                let begins = works.wait_for(|works| *works).await.is_ok();
                if begins {
                    say(SessionActivity::Working).await;
                }
                begins
            }
        };
    }
}

async fn start(home: &Path, task: &TaskRecord) -> Result<Option<super::Running>, String> {
    personal(action(home, task)?, Some(&task.prompt)).await
}

fn action(home: &Path, task: &TaskRecord) -> Result<Action, String> {
    let family = Started::of(task).map(|started| started.family);
    let family = family
        .filter(|family| family.client() == Client::OpenCode)
        .ok_or("This session doesn't run in OpenCode.")?;
    if family == Family::Local {
        return Ok(Action::Local(None));
    }
    let offer = model_cache::offer(home, &login(), family);
    let offer = offer.ok_or_else(|| format!("OpenCode doesn't offer {}.", family.name()))?;
    Ok(Action::Start(Some(offer.release)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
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

    #[tokio::test]
    async fn canceling_setup_reports_an_interruption_without_starting_a_client() {
        async fn unexpected(_: SessionActivity) {
            panic!("no client started");
        }
        assert_eq!(run_client(Ok(None), unexpected).await, Ok(130));
        let error = "Could not start OpenCode.".to_owned();
        assert_eq!(run_client(Err(error.clone()), unexpected).await, Err(error));
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waits_for_the_person_only_when_its_turn_is_over() {
        let works = watch::Sender::new(false);
        let said = RefCell::new(Vec::new());
        let followed = follow(works.subscribe(), async |activity| {
            said.borrow_mut().push(activity);
        });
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
        let (idle, working) = (SessionActivity::Idle, SessionActivity::Working);
        assert_eq!(said.into_inner(), [working, idle, working]);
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
