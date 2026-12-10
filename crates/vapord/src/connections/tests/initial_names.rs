// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::rex_client::{RexClient, RexSpawnResult};
use vapor_core::{RexSessionInfo, SplitDirection};
use vapor_proto::{AdoptSessionRequest, DispatchRequest, FocusTaskResponse, ProviderKind};

fn adoption(cwd: &str) -> AdoptSessionRequest {
    serde_json::from_value(json!({
        "session_id":"stable-wrapper", "cwd":cwd, "pid":0,
        "account_id":"codex:fixture", "provider":"codex", "rex_block":"stable-block"
    }))
    .unwrap()
}

#[tokio::test]
async fn adoption_checks_its_first_persisted_and_returned_title_but_retains_routing_identity() {
    let state = daemon(true);
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let cwd = format!("/fixture/{VALUE}");
    let request = adoption(&cwd);
    let mut published = state.subscribe();
    let task = state.adopt_session(request.clone()).await.unwrap();
    assert_eq!(task.title, "[connection forge]");
    assert!(
        matches!(published.try_recv().unwrap(), vapor_proto::PoolEvent::TaskUpdated(first) if first.title == task.title)
    );
    assert_eq!(task.cwd, cwd);
    assert_eq!(task.project, VALUE);
    assert_eq!(task.rex_block.as_deref(), Some("stable-block"));
    assert_eq!(
        state
            .vapor_store()
            .unwrap()
            .get_task(&task.id)
            .unwrap()
            .unwrap()
            .title,
        task.title
    );
    state
        .rename_task(&task.id, Some("Pinned name"))
        .await
        .unwrap();
    let refreshed = state.adopt_session(request).await.unwrap();
    assert_eq!(refreshed.id, task.id);
    assert_eq!(refreshed.title, "Pinned name");
    assert!(refreshed.title_pinned);
}

struct InspectLaunch {
    db: vapor_store::VaporStore,
    prompt: String,
    cwd: String,
    expected_label: String,
    expected_provider: ProviderKind,
}

impl RexClient for InspectLaunch {
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        Ok(Vec::new())
    }

    fn create_session(
        &self,
        _: &str,
        cwd: &str,
        _: &str,
        pane: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let intent = self
            .db
            .get_task(task_id)?
            .expect("intent precedes Rex launch");
        assert_eq!(pane, self.expected_label, "initial Rex pane");
        assert_eq!(intent.title, self.expected_label, "first durable title");
        assert_eq!(intent.prompt, self.prompt, "actual provider prompt");
        assert_eq!(cwd, self.cwd);
        assert_eq!(intent.cwd, self.cwd);
        assert_eq!(provider, self.expected_provider);
        Ok(RexSpawnResult {
            session_id: "rex-stable".into(),
            window_id: None,
            block_id: None,
        })
    }

    fn create_window(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        unreachable!()
    }
    fn split_block(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: SplitDirection,
        _: &str,
        _: &str,
        _: &str,
        _: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        unreachable!()
    }
    fn focus_block(
        &self,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        unreachable!()
    }
}

#[tokio::test]
async fn dispatch_checks_display_sources_before_pane_slugging_and_preserves_the_real_route() {
    for rule in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().to_str().unwrap().to_owned();
        let prompt = format!("Investigate {VALUE}");
        let expected_label = if rule {
            "job-connection-forge"
        } else {
            "investigate-connection-forge"
        };
        let expected_provider = if rule {
            ProviderKind::Codex
        } else {
            ProviderKind::Claude
        };
        if rule {
            let config = home.path().join(".config/vapor");
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(config.join("routing.toml"), format!("[[rules]]\nprompt_contains = [\"{VALUE}\"]\nset_provider = \"codex\"\nset_pane = \"job {VALUE}\"\n")).unwrap();
        }
        let state = daemon(true).with_home_dir(home.path().into());
        let rex = InspectLaunch {
            db: state.vapor_store().unwrap(),
            prompt: prompt.clone(),
            cwd: cwd.clone(),
            expected_label: expected_label.into(),
            expected_provider,
        };
        let state = state.with_rex_client(Arc::new(rex));
        assert!(
            person(&state, "add", add_body("forge"))
                .await
                .0
                .is_success()
        );
        let task = state
            .dispatch_task(DispatchRequest {
                prompt: prompt.clone(),
                cwd: Some(cwd),
                provider: None,
                project: Some("fixture".into()),
                host_id: None,
            })
            .await
            .unwrap()
            .task;
        assert_eq!(task.prompt, prompt);
        assert_eq!(task.title, expected_label);
        assert_eq!(task.provider, expected_provider);
        assert_eq!(task.rex_session, "rex-stable");
    }
}

#[tokio::test]
async fn an_unreadable_registry_keeps_an_initial_name_out_of_rex_events_and_the_store() {
    let home = tempfile::tempdir().unwrap();
    let state = daemon(true).with_home_dir(home.path().into());
    let db = state.vapor_store().unwrap();
    let rex = InspectLaunch {
        db: db.clone(),
        prompt: String::new(),
        cwd: String::new(),
        expected_label: String::new(),
        expected_provider: ProviderKind::Claude,
    };
    let state = state.with_rex_client(Arc::new(rex));
    assert!(
        person(&state, "add", add_body("forge"))
            .await
            .0
            .is_success()
    );
    let store = store_of(&state);
    let key = store
        .keys()
        .unwrap()
        .into_iter()
        .find(|key| key.starts_with(LIVE_PREFIX))
        .unwrap();
    store
        .put(&key, &SecretBytes::copy_of(b"invalid-fixture-item"))
        .unwrap();
    let mut published = state.subscribe();
    let request = adoption(&format!("/fixture/{VALUE}"));
    assert!(state.adopt_session(request).await.is_err());
    let request = DispatchRequest {
        prompt: VALUE.into(),
        cwd: None,
        provider: None,
        project: None,
        host_id: None,
    };
    assert!(
        matches!(state.dispatch_task(request).await, Err(crate::state::DispatchError::Failed(message)) if message=="Session name redaction is unavailable.")
    );
    assert!(db.list_tasks().unwrap().is_empty());
    assert!(matches!(
        published.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}
