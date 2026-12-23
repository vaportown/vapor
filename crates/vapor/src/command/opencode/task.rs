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

/// Runs the session `id`, and tells the daemon when it starts, waits, and ends.
pub(super) async fn run(id: &str) -> Result<i32, String> {
    crate::client::require_person_context("OpenCode")?;
    let home = vapor_os::paths::local_client_home()
        .ok_or("Set HOME to an absolute path before running vapor opencode.")?;
    let pid = std::process::id();
    if !mission_receipts::claim(&home, id, pid) {
        eprintln!("This session was closed or is already running.");
        return Ok(1);
    }
    let client = VaporClient::from_env()?;
    let task = own_record(&client, id).await?;
    let (began, now) = (Instant::now(), SystemTime::now().duration_since(UNIX_EPOCH));
    let now = now.unwrap_or_default().as_secs();
    let session = SessionId(format!("vapor-{pid}-{now}"));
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
    let result = match start(&home, &task).await {
        Ok(Some(running)) => {
            let works = running.works();
            let say = async |activity| {
                let _ = client.emit_event(&status(activity, None)).await;
            };
            let finished = finish(Some(running));
            tokio::pin!(finished);
            tokio::select! {
                result = &mut finished => result,
                () = follow(works, say) => finished.await,
            }
        }
        Ok(None) => Ok(0),
        Err(error) => Err(error),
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
