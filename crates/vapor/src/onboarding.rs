// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! First-run operations are local to the person's host. Never infer that a
//! service is missing from an empty standalone pool or an unsuccessful read.
use crate::{VaporClient, client, daemon, systemd};
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::Duration,
};
use vapor_os::{
    private_file,
    service::{ManagedService, managed_service},
};
use vapor_proto::{AccountReadiness, PoolSnapshot, ProviderKind};
use vapor_tui::onboarding::{Action, Step, SummarySetup};

// spec[impl onboarding.upgrade.complete]
pub(crate) fn eligible(client: &VaporClient, personal: bool, daemon: &str) -> bool {
    personal
        && daemon.trim_end_matches('/') == client::DEFAULT_DAEMON_URL
        && client.standalone_snapshot().is_some_and(|pool| {
            pool.accounts.is_empty() || client.standalone_path().is_some_and(import_pending)
        })
}

// A signed-out harness from a first import still needs help. A person who
// already used Vapor before upgrading should never be sent through setup
// merely because their sign-in expired. Record only the unfinished attempt.
fn marker(pool: &Path) -> PathBuf {
    pool.with_file_name("first-import.pending")
}

fn import_pending(pool: &Path) -> bool {
    marker(pool)
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == 0)
}

fn begin_import(pool: &Path) -> Result<(), &'static str> {
    if !import_pending(pool) {
        private_file::create_dir(pool.parent().ok_or("Check your home directory.")?, true)
            .and_then(|()| private_file::open(&marker(pool), private_file::Create::New))
            .map_err(|_| "Vapor could not save setup progress. Check ~/.config/vapor and retry.")?;
    }
    Ok(())
}

/// A service manager may block. Keep its process waits off both the terminal
/// and the async executor, even when the person closes the terminal.
pub(crate) fn request(action: Action) -> std::io::Result<JoinHandle<Step>> {
    let runtime = tokio::runtime::Handle::current();
    std::thread::Builder::new().spawn(move || {
        let result = runtime.block_on(async {
            let home = client::local_history_home("Setup")
                .ok()
                .filter(|home| home.is_absolute())
                .ok_or("Open Vapor in your local login shell and retry.")?;
            let local = VaporClient::local_from_env()
                .map_err(|_| "Open Vapor on the host that runs your coding client.")?;
            run(&local, &home, action).await
        });
        result.unwrap_or_else(Step::Retry)
    })
}

fn service_step(home: &Path) -> Step {
    let path = if systemd::applies() {
        systemd::unit_path(home)
    } else {
        daemon::default_plist_path(home)
    };
    match managed_service() {
        Ok(ManagedService::Running(_)) => Step::Retry(
            "The local service is running but did not answer. Wait for it to start, then retry.",
        ),
        Ok(ManagedService::Stopped) => match path.try_exists() {
            Ok(false) => Step::Install,
            Ok(true) if systemd::applies() && systemd::pending_install(&path).is_some() => {
                Step::ResumeInstall
            }
            Ok(true) if path.is_file() => Step::Start,
            _ => Step::Retry(
                "Vapor could not read your service file. Check its permissions and retry.",
            ),
        },
        Err(_) if systemd::applies() && matches!(path.try_exists(), Ok(false)) => {
            match daemon::installed_vapord(home, false)
                .ok()
                .and_then(|p| p.into_os_string().into_string().ok())
                .filter(|p| !p.chars().any(char::is_control))
            {
                Some(binary) => Step::Foreground(binary),
                None => {
                    Step::Retry("Vapor could not find vapord. Install it next to vapor and retry.")
                }
            }
        }
        Err(_) => Step::Retry(
            "Vapor could not reach the service manager. Open a terminal in your desktop session and retry.",
        ),
    }
}

// spec[impl onboarding.first-run.cli]
async fn run(client: &VaporClient, home: &Path, action: Action) -> Result<Step, &'static str> {
    if matches!(
        action,
        Action::SummaryStatus | Action::Summarize(_) | Action::Originals(_)
    ) {
        return Ok(summaries(client, home, action)
            .await
            .unwrap_or(Step::Unconfirmed));
    }
    let mut live = client.setup_snapshot().await?;
    if live.is_none() {
        // Recheck just before any change. Permission to start a configured service
        // does not include replacing its files or installing a different one.
        match (&action, service_step(home)) {
            (Action::Install, Step::Install | Step::ResumeInstall) => {
                if daemon::install_for_setup().is_err() {
                    if systemd::applies()
                        && systemd::pending_install(&systemd::unit_path(home)).is_some()
                    {
                        return Ok(Step::ResumeInstall);
                    }
                    return Err(
                        "Vapor could not install the service. Check that vapord is installed and retry.",
                    );
                }
            }
            (Action::Start, Step::Start) => daemon::start_for_setup().map_err(
                |_| "Vapor could not start the service. Check your service settings and retry.",
            )?,
            (_, step) => return Ok(step),
        }
        for _ in 0..50 {
            live = client.setup_snapshot().await?;
            if live.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let mut pool = live.ok_or("The service has not answered yet. Wait a few seconds and retry.")?;
    if action == Action::Import {
        if pool.accounts.is_empty() {
            begin_import(&daemon::default_state_path(home))?;
        }
        // The client has no file fallback. A lost reply needs another read, not another write.
        client.import_accounts().await.map_err(|_| {
            "Vapor could not confirm the import. Retry to check which harnesses the service has."
        })?;
        pool = client
            .setup_snapshot()
            .await?
            .ok_or("The service stopped during import. Retry to check which harnesses it saved.")?;
    }
    Ok(next(home, action, pool))
}

// spec[impl summary.turn.automatic] spec[impl helper.no-step-up]
fn setup_models(host: &str, catalog: &serde_json::Value) -> Option<SummarySetup> {
    use vapor_core::mission_routing::ModelFamily;
    use vapor_proto::chapters::SUMMARY_EFFORTS;
    if catalog["host_id"].as_str()? != host {
        return None;
    }
    let rows = catalog["models"].as_array()?;
    let available = match catalog["availability"].as_str()? {
        "ready" => true,
        "sign_in" | "unavailable" | "limited" => false,
        _ => return None,
    };
    if rows.len() > 512 || available == rows.is_empty() {
        return None;
    }
    let mut models: Vec<(String, Vec<String>)> = Vec::new();
    for row in rows {
        let id = row["model"].as_str()?;
        if models.iter().any(|(other, _)| other == id)
            || !matches!(ModelFamily::release(id), Some((ModelFamily::Sonnet, _)))
        {
            return None;
        }
        let efforts = row["efforts"].as_array()?;
        let levels: Vec<_> = SUMMARY_EFFORTS
            .iter()
            .filter(|e| efforts.iter().any(|v| v.as_str() == Some(**e)))
            .map(|e| (*e).to_owned())
            .collect();
        if levels.is_empty() || levels.len() != efforts.len() {
            return None;
        }
        models.push((id.to_owned(), levels));
    }
    let common: Vec<_> = SUMMARY_EFFORTS
        .iter()
        .filter(|e| {
            models
                .iter()
                .any(|(_, levels)| levels.iter().any(|level| level == **e))
        })
        .map(|e| (*e).to_owned())
        .collect();
    if !common.is_empty() {
        models.insert(0, ("sonnet".to_owned(), common));
    }
    Some(SummarySetup::new(host.to_owned(), models))
}

async fn summaries(client: &VaporClient, home: &Path, action: Action) -> Option<Step> {
    use crate::history_cli::automatic;
    let current = automatic(client, home, &["status"]).await.ok()?;
    let host = current["host_id"].as_str()?;
    if host.is_empty() || host.len() > 256 {
        return None;
    }
    if current["revision"].as_u64()? != 0
        || current["enabled"].as_bool()?
        || current["since"].as_u64()? != 0
    {
        return Some(if action == Action::SummaryStatus {
            Step::Workspace
        } else {
            Step::Unconfirmed
        });
    }
    if current["source"] != "off"
        || current["daily_microfuel"] != 0
        || current["per_turn_microfuel"] != 0
    {
        return None;
    }
    let (args, source, model, effort) = match &action {
        Action::SummaryStatus => {
            let catalog = automatic(client, home, &["models"]).await.ok()?;
            return setup_models(host, &catalog).map(Step::Summaries);
        }
        Action::Originals(seen) if seen == host => (
            vec!["off", "--if-host", host, "--if-revision", "0"],
            "off",
            "sonnet",
            "low",
        ),
        Action::Summarize(selection) if selection.host == host => {
            let (model, effort) = selection.selected()?;
            let source = if selection.all { "all" } else { "claude" };
            (
                vec![
                    "on",
                    "--source",
                    source,
                    "--daily-fuel",
                    "20",
                    "--turn-fuel",
                    "2",
                    "--model",
                    model,
                    "--effort",
                    effort,
                    "--if-host",
                    host,
                    "--if-revision",
                    "0",
                ],
                source,
                model,
                effort,
            )
        }
        _ => return None,
    };
    // An interrupted write may have committed. Never repeat a send.
    let _ = automatic(client, home, &args).await;
    let saved = automatic(client, home, &["status"]).await.ok()?;
    (saved["host_id"] == host
        && saved["revision"] == 1
        && saved["source"] == source
        && saved["enabled"] == (source != "off")
        && saved["model"] == model
        && saved["effort"] == effort
        && (source == "off"
            || (saved["per_turn_microfuel"] == 2_000_000
                && saved["daily_microfuel"] == 20_000_000)))
        .then_some(Step::Workspace)
}

// spec[impl onboarding.upgrade.complete]
fn next(home: &Path, action: Action, pool: PoolSnapshot) -> Step {
    if pool.accounts.is_empty() {
        return if action == Action::Import {
            Step::SignIn
        } else {
            Step::AddHarnesses
        };
    }
    let path = daemon::default_state_path(home);
    let pending = import_pending(&path);
    if !pending && action != Action::Import {
        return Step::Workspace;
    }
    let ready: Vec<_> = pool
        .accounts
        .iter()
        .filter(|row| row.readiness == AccountReadiness::Ready)
        // Discovery finds Antigravity's directory before the asynchronous
        // login check finishes. Only the live snapshot carries the daemon's
        // fresh observation. Retry reads it without repeating the import.
        .filter(|row| {
            row.provider != ProviderKind::Antigravity
                || !vapor_providers::import::is_local_antigravity_id(&row.id.0)
                || row.facets.contains_key("vapor-native-login")
        })
        .map(|row| row.provider)
        .collect();
    if ready.is_empty() {
        return if pool
            .accounts
            .iter()
            .all(|row| row.readiness == AccountReadiness::SignedOut)
        {
            Step::SignIn
        } else {
            Step::Unavailable
        };
    }
    if pending {
        let _ = std::fs::remove_file(marker(&path));
    }
    Step::Routing {
        unavailable: pool.accounts.len() - ready.len(),
        ready,
        preferences: vapor_providers::mission_routing::load_preferences(home).ok(),
    }
}

#[test]
fn summary_setup_accepts_only_the_selected_hosts_qualified_releases() {
    let mut data = serde_json::json!({"host_id":"fixture","availability":"ready","models":[
        {"model":"claude-sonnet-4-6","efforts":["max","low"]}]});
    assert!(setup_models("other", &data).is_none());
    assert_eq!(
        setup_models("fixture", &data).unwrap().selected(),
        Some(("sonnet", "low"))
    );
    for invalid in [
        serde_json::json!(["other"]),
        serde_json::json!(["low", "low"]),
        serde_json::json!([]),
    ] {
        let mut broken = data.clone();
        broken["models"][0]["efforts"] = invalid;
        assert!(setup_models("fixture", &broken).is_none());
    }
    data["availability"] = serde_json::json!("limited");
    assert!(setup_models("fixture", &data).is_none());
    data["availability"] = serde_json::json!("ready");
    data["models"][0]["model"] = serde_json::json!("claude-opus-4-6");
    assert!(setup_models("fixture", &data).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{DEFAULT_DAEMON_URL, LocalPoolStore};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use vapor_proto::{AccountId, AccountRecord};

    fn harness(id: &str, readiness: AccountReadiness) -> AccountRecord {
        AccountRecord {
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Codex,
            readiness,
            facets: Default::default(),
            host_id: None,
            pinned_host: None,
            config_dir: None,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: false,
        }
    }

    // spec[verify onboarding.upgrade.complete]
    #[test]
    fn only_an_empty_personal_install_uses_setup() {
        let fresh =
            VaporClient::new(DEFAULT_DAEMON_URL, Some(LocalPoolStore::in_memory())).unwrap();
        assert!(eligible(&fresh, true, DEFAULT_DAEMON_URL));
        assert!(!eligible(&fresh, false, DEFAULT_DAEMON_URL));
        for other in [
            "http://127.0.0.1:1234",
            "unix:///tmp/test.sock",
            "https://example.org",
        ] {
            assert!(!eligible(&fresh, true, other));
        }
        let configured = LocalPoolStore::in_memory();
        configured
            .upsert_account(harness("local", AccountReadiness::SignedOut))
            .unwrap();
        let client = VaporClient::new(DEFAULT_DAEMON_URL, Some(configured)).unwrap();
        assert!(!eligible(&client, true, DEFAULT_DAEMON_URL));
        let dir = tempfile::tempdir().unwrap();
        let pool = client.standalone_snapshot().unwrap();
        assert_eq!(
            next(dir.path(), Action::Check, pool.clone()),
            Step::Workspace
        );
        assert_eq!(next(dir.path(), Action::Import, pool), Step::SignIn);
    }

    #[test]
    fn first_run_retry_preserves_a_configured_live_pool() {
        let home = tempfile::tempdir().unwrap();
        let live = PoolSnapshot {
            accounts: vec![harness("configured", AccountReadiness::Ready)],
            ..Default::default()
        };
        for action in [Action::Check, Action::Retry] {
            assert_eq!(next(home.path(), action, live.clone()), Step::Workspace);
        }
    }

    // spec[verify onboarding.first-run.cli]
    #[test]
    fn first_run_waits_for_the_local_antigravity_observation() {
        let home = tempfile::tempdir().unwrap();
        let path = daemon::default_state_path(home.path());
        begin_import(&path).unwrap();
        let mut profile = harness("antigravity:local", AccountReadiness::Ready);
        profile.provider = ProviderKind::Antigravity;
        let mut pool = PoolSnapshot {
            accounts: vec![profile],
            ..Default::default()
        };
        for action in [Action::Import, Action::Retry, Action::Check] {
            assert_eq!(next(home.path(), action, pool.clone()), Step::Unavailable);
            assert!(import_pending(&path));
        }
        let mut mixed = pool.clone();
        mixed
            .accounts
            .push(harness("codex", AccountReadiness::Ready));
        assert!(matches!(next(home.path(), Action::Retry, mixed),
            Step::Routing { ready, unavailable: 1, .. } if ready == [ProviderKind::Codex]));
        begin_import(&path).unwrap();
        pool.accounts[0].facets.insert(
            "vapor-native-login".into(),
            serde_json::json!({"observed_at_secs": 1}),
        );
        assert!(matches!(next(home.path(), Action::Retry, pool),
            Step::Routing { ready, unavailable: 0, .. } if ready == [ProviderKind::Antigravity]));
        assert!(!import_pending(&path));
    }

    #[test]
    fn first_run_does_not_send_limited_harnesses_back_to_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        begin_import(&daemon::default_state_path(dir.path())).unwrap();
        for state in [
            AccountReadiness::Limited {
                resets_at_secs: None,
                reason: "quota".into(),
            },
            AccountReadiness::Held {
                reason: "paused".into(),
            },
        ] {
            let pool = PoolSnapshot {
                accounts: vec![harness("first", state.clone()), harness("second", state)],
                ..Default::default()
            };
            for action in [Action::Import, Action::Retry, Action::Check] {
                assert_eq!(next(dir.path(), action, pool.clone()), Step::Unavailable);
            }
        }
    }

    #[test]
    fn setup_never_replaces_another_installation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("services/vapor");
        daemon::write_new_service(&file, "custom settings").unwrap();
        assert!(daemon::write_new_service(&file, "fresh installation").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "custom settings");
    }

    // spec[verify onboarding.first-run.cli]
    #[tokio::test]
    async fn reopening_an_unfinished_import_offers_another_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        let empty = serde_json::to_string(&PoolSnapshot::default()).unwrap();
        let signed_out = serde_json::to_string(&PoolSnapshot {
            accounts: vec![harness("local", AccountReadiness::SignedOut)],
            ..Default::default()
        })
        .unwrap();
        let host = async {
            serve(&listener, "GET /v1/snapshot ", 200, &empty).await;
            serve(
                &listener,
                "POST /v1/accounts/import ",
                200,
                r#"{"imported":[],"skipped":[]}"#,
            )
            .await;
            serve(&listener, "GET /v1/snapshot ", 200, &signed_out).await;
            serve(&listener, "GET /v1/snapshot ", 200, &signed_out).await;
        };
        let person = async {
            assert_eq!(
                run(&client, dir.path(), Action::Import).await,
                Ok(Step::SignIn)
            );
            let pool = LocalPoolStore::open(daemon::default_state_path(dir.path())).unwrap();
            pool.upsert_account(harness("local", AccountReadiness::SignedOut))
                .unwrap();
            let reopened = VaporClient::new(DEFAULT_DAEMON_URL, Some(pool)).unwrap();
            assert!(eligible(&reopened, true, DEFAULT_DAEMON_URL));
            assert_eq!(
                run(&client, dir.path(), Action::Check).await,
                Ok(Step::SignIn)
            );
            let mut ready = reopened.standalone_snapshot().unwrap();
            ready.accounts[0].readiness = AccountReadiness::Ready;
            assert!(matches!(
                next(dir.path(), Action::Check, ready),
                Step::Routing { .. }
            ));
            assert!(!eligible(&reopened, true, DEFAULT_DAEMON_URL));
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(host, person);
        })
        .await
        .unwrap();
    }

    async fn serve(listener: &TcpListener, expected: &str, status: u16, body: &str) {
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("setup request")
            .unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        assert!(bytes.starts_with(expected.as_bytes()));
        if status != 0 {
            let response = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    }

    // spec[verify onboarding.first-run.cli]
    // spec[verify onboarding.harness.several]
    // spec[verify routing.config.visible]
    #[tokio::test]
    async fn only_confirmed_import_writes_and_lost_reply_rechecks_the_pool() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client =
            VaporClient::new(&format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
        const READ: &str = "GET /v1/snapshot ";
        const IMPORT: &str = "POST /v1/accounts/import ";
        let empty = serde_json::to_string(&PoolSnapshot::default()).unwrap();
        let populated = serde_json::to_string(&PoolSnapshot {
            accounts: vec![
                harness("first", AccountReadiness::Ready),
                harness("second", AccountReadiness::Ready),
                harness("signed-out", AccountReadiness::SignedOut),
            ],
            ..Default::default()
        })
        .unwrap();
        let host = async {
            serve(&listener, READ, 200, &empty).await;
            serve(&listener, READ, 200, &empty).await;
            serve(&listener, IMPORT, 200, r#"{"imported":[],"skipped":[]}"#).await;
            serve(&listener, READ, 200, &empty).await;
            serve(&listener, READ, 200, &empty).await;
            serve(&listener, IMPORT, 0, "").await;
            serve(&listener, READ, 200, &populated).await;
            serve(&listener, READ, 200, &populated).await;
            serve(&listener, READ, 403, "Access denied").await;
            serve(&listener, READ, 200, "invalid").await;
        };
        let person = async {
            let action = |what| run(&client, dir.path(), what);
            assert_eq!(action(Action::Check).await, Ok(Step::AddHarnesses));
            assert_eq!(action(Action::Import).await, Ok(Step::SignIn));
            assert!(action(Action::Import).await.is_err());
            assert_eq!(
                action(Action::Retry).await,
                Ok(Step::Routing {
                    ready: vec![ProviderKind::Codex; 2],
                    unavailable: 1,
                    preferences: Some(Default::default()),
                })
            );
            assert_eq!(action(Action::Check).await, Ok(Step::Workspace));
            assert!(action(Action::Install).await.is_err());
            assert!(action(Action::Start).await.is_err());
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(host, person);
        })
        .await
        .unwrap();
    }
}
