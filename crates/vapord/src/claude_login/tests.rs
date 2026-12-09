use super::*;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};
use vapor_core::RoutingPolicy;
use vapor_proto::AccountReadiness;
use vapor_store::notifications::{ListQuery, NotificationRow};

const DAY: u64 = 86_400;
const EMAIL: &str = "builder@example.org";

fn claude_row(id: &str, config_dir: Option<&Path>) -> AccountRecord {
    AccountRecord {
        facets: Default::default(),
        id: AccountId(id.into()),
        label: "Work".into(),
        provider: ProviderKind::Claude,
        host_id: None,
        pinned_host: None,
        config_dir: config_dir.map(|p| p.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        usage: None,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

fn records(state: &DaemonState, all: bool) -> Vec<NotificationRow> {
    state
        .vapor_store()
        .unwrap()
        .notifications(&ListQuery {
            all,
            limit: 50,
            ..ListQuery::default()
        })
        .unwrap()
        .into_iter()
        .filter(|r| r.key.starts_with(KEY_PREFIX))
        .collect()
}

#[test]
fn renewal_waits_six_hours_after_a_failure_and_clears_outside_the_window() {
    let now = 1_000_000;
    let soon = Some(now + 2 * DAY);
    assert_eq!(plan(soon, now, false, true, None, None), Plan::Renew);
    assert_eq!(plan(soon, now, true, true, None, None), Plan::Wait);
    assert_eq!(
        plan(soon, now, false, true, Some(now - 3_600), None),
        Plan::Notify,
        "a failure an hour ago keeps the record instead of another window"
    );
    assert_eq!(
        plan(soon, now, false, true, Some(now - 6 * 3_600), None),
        Plan::Renew
    );
    assert_eq!(plan(soon, now, false, false, None, None), Plan::Notify);
    assert_eq!(plan(soon, now, false, false, None, soon), Plan::Wait);
    assert_eq!(
        plan(soon, now, false, false, None, Some(now + DAY)),
        Plan::Notify,
        "a dismissal holds only for the expiry it was given for"
    );
    assert_eq!(
        plan(Some(now + 4 * DAY), now, false, true, None, None),
        Plan::Clear
    );
    assert_eq!(plan(None, now, false, true, None, None), Plan::Clear);
    assert_eq!(
        plan(Some(now - 1), now, false, false, None, None),
        Plan::Notify
    );
}

#[tokio::test]
async fn an_expiry_opens_one_record_updates_it_and_clears_it_when_renewed_elsewhere() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();

    state
        .note_claude_logins(vec![(id.clone(), Some(now + 2 * DAY + 60))])
        .await;
    let shown = state.local_snapshot().await;
    let facet = &shown.accounts[0].facets[FACET];
    assert_eq!(facet["expires_at_secs"], now + 2 * DAY + 60);
    assert!(facet["observed_at_secs"].as_u64().unwrap() >= now);
    assert!(facet.get("email").is_none());

    let open = records(&state, false);
    assert_eq!(open.len(), 1);
    let record = &open[0];
    assert_eq!(record.key, "claude-login-expiry:claude:work");
    assert_eq!(record.content.need, Some(Need::Auth));
    assert_eq!(record.content.origin.how, How::Declared);
    assert_eq!(
        record.content.title,
        "Claude sign-in for Work expires in 2d"
    );
    assert!(
        record
            .content
            .body
            .as_deref()
            .unwrap()
            .contains("`vapor harness renew claude:work`")
    );
    assert_eq!(record.content.refs.harness.as_deref(), Some("claude:work"));

    // A later reading updates the same record.
    state
        .note_claude_logins(vec![(id.clone(), Some(now + 3_600 * 5 - 60))])
        .await;
    let open = records(&state, false);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, record.id);
    assert_eq!(
        open[0].content.title,
        "Claude sign-in for Work expires in 4h"
    );

    // `/login` elsewhere moved the expiry out of the window.
    state
        .note_claude_logins(vec![(id.clone(), Some(now + 28 * DAY))])
        .await;
    assert!(records(&state, false).is_empty());
    let resolved = &records(&state, true)[0];
    assert_eq!(
        resolved.life.resolution.as_ref().unwrap().reason,
        Reason::Cleared
    );

    // Dismissed for one expiry: the record stays closed for it, and opens for the next.
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    assert_eq!(records(&state, false).len(), 1);
    // The person answers Dismiss through the route, as every surface does.
    let answer = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(crate::tokens::Writer::Person),
        axum::Extension(crate::events_v2::HostRule::Socket),
        axum::extract::Path((records(&state, false)[0].id.clone(), "answer".into())),
        r#"{"request_id": "dismiss-1", "action": "dismiss"}"#.into(),
    )
    .await;
    assert_eq!(answer.status(), axum::http::StatusCode::OK);
    assert!(records(&state, false).is_empty());
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    assert!(records(&state, false).is_empty());
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY - 60))])
        .await;
    assert_eq!(records(&state, false).len(), 1);

    // Removing the harness clears its record and its facet.
    state.remove_account(&id, true).await.unwrap();
    assert!(records(&state, false).is_empty());
    assert!(state.claude_logins().reading(&id).is_none());
}

// An automatic renewal that cannot start still records the failure, so the next
// reading opens the record instead of trying again on every probe pass.
#[tokio::test]
async fn an_automatic_renewal_that_cannot_start_falls_back_to_the_record() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    state.claude_logins().set_auto(true);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    for _ in 0..2_000 {
        if !lock(&state.claude_logins().renewing).contains(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(lock(&state.claude_logins().failed).contains_key(&id));
    let open = records(&state, false);
    assert_eq!(open.len(), 1);
    assert!(
        open[0]
            .content
            .body
            .as_deref()
            .unwrap()
            .starts_with("Vapor renews only a Claude profile")
    );
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    assert!(!lock(&state.claude_logins().renewing).contains(&id));
    assert_eq!(records(&state, false).len(), 1);
}

#[tokio::test]
async fn a_signed_out_reading_drops_the_facet_and_the_record() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    assert_eq!(records(&state, false).len(), 1);
    state.note_claude_logins(vec![(id.clone(), None)]).await;
    assert!(records(&state, false).is_empty());
    assert!(
        !state.local_snapshot().await.accounts[0]
            .facets
            .contains_key(FACET)
    );
}

/// The authorize page for `email`, with real time and a short poll.
struct Browser {
    profile: PathBuf,
    email: &'static str,
    clicks: Arc<AtomicUsize>,
    shown: Arc<StdMutex<Vec<bool>>>,
    closed: Arc<AtomicUsize>,
}

impl BrowserTransport for Browser {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration.min(Duration::from_millis(5)));
    }
    fn list_connected_profiles(&self, _: Instant) -> Result<Vec<String>, String> {
        Ok(vec!["claude:work".into()])
    }
    fn open_tab(&self, url: &str, profile: &str, _: Instant) -> Result<String, String> {
        assert_eq!(profile, "claude:work");
        assert_eq!(url, "https://claude.com/cai/oauth/authorize?state=fixture");
        Ok("tab-1".into())
    }
    fn eval_js(&self, _: &str, expression: &str, _: Instant) -> Result<serde_json::Value, String> {
        if expression.contains("el.click()") {
            assert!(expression.contains(&format!("\"{EMAIL}\"")));
            if self.email != EMAIL {
                return Ok(false.into());
            }
            self.clicks.fetch_add(1, Ordering::SeqCst);
            std::fs::write(self.profile.join("clicked"), "").unwrap();
            return Ok(true.into());
        }
        Ok(json!({
            "origin": "https://claude.ai",
            "path": "/oauth/authorize",
            "loggedInAs": [self.email],
            "buttons": [{"text": "Authorize"}, {"text": "Decline"}],
        })
        .to_string()
        .into())
    }
    fn close_tab(&self, _: &str) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
    fn show_window(
        &self,
        _: &str,
        visible: bool,
        _: Option<&str>,
        _: Instant,
    ) -> Result<(), String> {
        self.shown.lock().unwrap().push(visible);
        Ok(())
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    profile: PathBuf,
    bin: String,
    state: DaemonState,
    id: AccountId,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    std::fs::create_dir(&profile).unwrap();
    let status = |at: &str| {
        json!({"loggedIn": true, "email": EMAIL, "orgId": "org-1", "loginExpiresAt": at})
            .to_string()
    };
    std::fs::write(profile.join("status"), status("2026-12-12T08:34:15.921Z")).unwrap();
    std::fs::write(profile.join("renewed"), status("2027-01-09T08:34:15.921Z")).unwrap();
    let bin = dir.path().join("claude");
    vapor_test_support::write_executable(
        &bin,
        r#"#!/bin/sh
case "$1 $2" in
"auth status") cat "$CLAUDE_CONFIG_DIR/status"; exit 0 ;;
"auth login")
    [ "$3 $4 $5" = "--claudeai --email builder@example.org" ] || exit 9
    "$BROWSER" "https://claude.com/cai/oauth/authorize?state=fixture"
    i=0
    while [ ! -f "$CLAUDE_CONFIG_DIR/clicked" ]; do
        i=$((i + 1)); [ "$i" -gt 1000 ] && exit 3
        sleep 0.01
    done
    cp "$CLAUDE_CONFIG_DIR/renewed" "$CLAUDE_CONFIG_DIR/status"
    exit 0 ;;
esac
exit 2
"#,
        0o700,
    );
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    state
        .upsert_account(claude_row(&id.0, Some(&profile)))
        .await
        .unwrap();
    Fixture {
        bin: bin.to_string_lossy().into_owned(),
        _dir: dir,
        profile,
        state,
        id,
    }
}

type Seen = (
    BrowserFactory,
    Arc<AtomicUsize>,
    Arc<StdMutex<Vec<bool>>>,
    Arc<AtomicUsize>,
);

fn browser_for(f: &Fixture, email: &'static str) -> Seen {
    let clicks = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(StdMutex::new(Vec::new()));
    let closed = Arc::new(AtomicUsize::new(0));
    let (profile, c, s, d) = (
        f.profile.clone(),
        clicks.clone(),
        shown.clone(),
        closed.clone(),
    );
    let factory: BrowserFactory = Arc::new(move || {
        Box::new(Browser {
            profile: profile.clone(),
            email,
            clicks: c.clone(),
            shown: s.clone(),
            closed: d.clone(),
        })
    });
    (factory, clicks, shown, closed)
}

#[tokio::test]
async fn a_renewal_clicks_authorize_once_verifies_the_new_expiry_and_clears_the_record() {
    let f = fixture().await;
    let now = DaemonState::now_secs();
    f.state
        .note_claude_logins(vec![(f.id.clone(), Some(now + DAY))])
        .await;
    assert_eq!(records(&f.state, false).len(), 1);
    let (browser, clicks, shown, closed) = browser_for(&f, EMAIL);
    let guard = begin(&f.state, &f.id).unwrap();
    assert!(begin(&f.state, &f.id).is_none(), "one renewal per harness");
    let response = f
        .state
        .renew_with(&f.id, false, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert_eq!(response.reason, None);
    assert!(response.renewed);
    assert_eq!(response.expires_at_secs, Some(1_799_483_655));
    assert_eq!(clicks.load(Ordering::SeqCst), 1);
    assert_eq!(*shown.lock().unwrap(), vec![true, false]);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(records(&f.state, false).is_empty());
    assert_eq!(
        f.state
            .claude_logins()
            .reading(&f.id)
            .unwrap()
            .expires_at_secs,
        1_799_483_655
    );
    assert!(
        begin(&f.state, &f.id).is_some(),
        "the guard ends with the renewal"
    );
    // A probe pass that read the old status during the renewal does not undo it.
    f.state
        .note_claude_logins(vec![(f.id.clone(), Some(now + DAY))])
        .await;
    assert_eq!(
        f.state
            .claude_logins()
            .reading(&f.id)
            .unwrap()
            .expires_at_secs,
        1_799_483_655
    );
    assert!(records(&f.state, false).is_empty());
}

// Regression: a browser profile signed in to another Claude login is never
// authorized for this harness; the person gets the record instead.
#[tokio::test]
async fn a_different_browser_login_aborts_without_a_click_and_opens_the_record() {
    let f = fixture().await;
    let (browser, clicks, shown, closed) = browser_for(&f, "someone@example.org");
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, false, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert!(!response.renewed);
    assert_eq!(response.reason.as_deref(), Some(login::WRONG_ACCOUNT));
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
    assert!(shown.lock().unwrap().is_empty());
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    let open = records(&f.state, false);
    assert_eq!(open.len(), 1);
    assert!(
        open[0]
            .content
            .body
            .as_deref()
            .unwrap()
            .starts_with(login::WRONG_ACCOUNT)
    );
    // The failure holds automatic renewal for six hours: the next reading notifies.
    assert!(lock(&f.state.claude_logins().failed).contains_key(&f.id));
    assert!(!f.profile.join("clicked").exists());
}

#[tokio::test]
async fn a_renewal_refuses_a_profile_two_harnesses_share() {
    let f = fixture().await;
    let mut twin = claude_row("claude:twin", Some(&f.profile));
    twin.label = "Twin".into();
    f.state.upsert_account(twin).await.unwrap();
    let (browser, clicks, ..) = browser_for(&f, EMAIL);
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, true, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert!(!response.renewed);
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_probe_pass_reads_the_expiry_of_a_profile_one_harness_owns() {
    let f = fixture().await;
    let home = f.profile.parent().unwrap().to_path_buf();
    f.state
        .probe_local_usage_with_home_and_bins(&home, "missing-agy", &f.bin, "missing-codex")
        .await
        .unwrap();
    let shown = f.state.local_snapshot().await;
    let row = shown.accounts.iter().find(|a| a.id == f.id).unwrap();
    assert_eq!(row.facets[FACET]["expires_at_secs"], 1_797_064_455);

    // A profile two harnesses share says nothing about whose sign-in it is.
    let shared = DaemonState::new(RoutingPolicy::default(), None, None);
    for id in ["claude:work", "claude:twin"] {
        shared
            .upsert_account(claude_row(id, Some(&f.profile)))
            .await
            .unwrap();
    }
    shared
        .probe_local_usage_with_home_and_bins(&home, "missing-agy", &f.bin, "missing-codex")
        .await
        .unwrap();
    assert!(
        shared
            .local_snapshot()
            .await
            .accounts
            .iter()
            .all(|a| !a.facets.contains_key(FACET))
    );
}

#[tokio::test]
async fn the_renew_action_starts_a_renewal() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    // No profile on this machine: the renewal stops before Claude Code or the browser.
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();
    state
        .note_claude_logins(vec![(id.clone(), Some(now + DAY))])
        .await;
    let record = records(&state, false).remove(0);
    let answer = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(crate::tokens::Writer::Person),
        axum::Extension(crate::events_v2::HostRule::Socket),
        axum::extract::Path((record.id.clone(), "answer".into())),
        r#"{"request_id": "renew-1", "action": "approve"}"#.into(),
    )
    .await;
    assert_eq!(answer.status(), axum::http::StatusCode::OK);
    for _ in 0..2_000 {
        if lock(&state.claude_logins().failed).contains_key(&id)
            && !lock(&state.claude_logins().renewing).contains(&id)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(lock(&state.claude_logins().failed).contains_key(&id));
    // The failed renewal opened the record again, with the reason.
    let reopened = records(&state, false);
    assert_eq!(reopened.len(), 1);
    assert_ne!(reopened[0].id, record.id);
}
