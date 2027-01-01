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

// [usage.actions] The fallback can be copied into a terminal.
#[test]
fn a_sign_in_command_displays_only_a_login_that_is_one_shell_word() {
    for login in [
        "claude:one;two",
        "claude:one two",
        "--private",
        "claude:one\ntwo",
    ] {
        let help = sign_in_yourself(&AccountId(login.into()));
        assert!(help.contains("Sign in again…"));
        assert!(!help.contains("vapor harness login"), "{help}");
    }
}

#[test]
fn renewal_waits_six_hours_after_a_failure_and_clears_outside_the_window() {
    let now = 1_000_000;
    let latest = now + 7 * DAY;
    let soon = Some(Expiry::from(latest));
    assert_eq!(plan(soon, now, false, true, None, None), Plan::Renew);
    assert_eq!(plan(soon, now, true, true, None, None), Plan::Wait);
    assert_eq!(plan(None, now, true, false, None, None), Plan::Wait);
    assert_eq!(plan(soon, now - 1, true, false, None, None), Plan::Wait);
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
    assert_eq!(
        plan(soon, now, false, false, None, Some(latest)),
        Plan::Wait
    );
    assert_eq!(
        plan(soon, now, false, true, None, Some(latest)),
        Plan::Wait,
        "a dismissal holds automatic renewal for that expiry too"
    );
    assert_eq!(
        plan(soon, now, false, false, None, Some(now + DAY)),
        Plan::Notify,
        "a dismissal holds only for the expiry it was given for"
    );
    assert_eq!(plan(soon, now - 1, false, true, None, None), Plan::Clear);
    let wide = Some(Expiry {
        latest: now + 10 * DAY,
        earliest: Some(now + DAY),
    });
    assert_eq!(plan(wide, now - 1, false, true, None, None), Plan::Clear);
    assert_eq!(plan(wide, now, false, true, None, None), Plan::Renew);
    assert_eq!(plan(wide, now, false, false, None, None), Plan::Notify);
    assert_eq!(plan(None, now, false, true, None, None), Plan::Clear);
    assert_eq!(
        plan(Some((now - 1).into()), now, false, false, None, None),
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
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + 2 * DAY + 60)))])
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
    assert_eq!(record.content.need, Need::Auth);
    assert_eq!(record.content.origin.how, How::Declared);
    assert!(record.content.title.contains("Work"));
    assert!(
        record
            .content
            .body
            .as_deref()
            .unwrap()
            .contains("`vapor harness login claude:work`")
    );
    assert_eq!(record.content.refs.harness.as_deref(), Some("claude:work"));

    // A later reading updates the same record.
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + 3_600 * 5 - 60)))])
        .await;
    let open = records(&state, false);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, record.id);
    assert_ne!(open[0].content.title, record.content.title);

    // `/login` elsewhere moved the expiry out of the window.
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + 28 * DAY)))])
        .await;
    assert!(records(&state, false).is_empty());
    let resolved = &records(&state, true)[0];
    assert_eq!(
        resolved.life.resolution.as_ref().unwrap().reason,
        Reason::Cleared
    );

    // Dismissed for one expiry: the record stays closed for it, and opens for the next.
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + DAY)))])
        .await;
    assert_eq!(records(&state, false).len(), 1);
    // The person answers Dismiss through the route, as every surface does.
    let answer = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(crate::tokens::Writer::Person),
        axum::Extension(crate::events_v2::HostRule::Socket),
        None,
        axum::extract::Path((records(&state, false)[0].id.clone(), "answer".into())),
        r#"{"request_id": "dismiss-1", "action": "dismiss"}"#.into(),
    )
    .await;
    assert_eq!(answer.status(), axum::http::StatusCode::OK);
    assert!(records(&state, false).is_empty());
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + DAY)))])
        .await;
    assert!(records(&state, false).is_empty());
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + DAY - 60)))])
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
    use vapor_proto::settings::Setting::RenewSignIns;

    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(RoutingPolicy::default(), None, None)
        .with_home_dir(home.path().to_owned());
    state.claude_logins().set_auto(true);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();
    let read = || state.note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + 7 * DAY)))]);
    let renew = |on| crate::settings::set(&state, [(RenewSignIns, on)].into(), false);
    renew(false).await.unwrap();
    read().await;
    assert!(!renewing(&state, &id));
    assert!(!lock(&state.claude_logins().failed).contains_key(&id));
    assert_eq!(records(&state, false).len(), 1);

    renew(true).await.unwrap();
    read().await;
    for _ in 0..2_000 {
        if !renewing(&state, &id) {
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
            .contains("Sign in again…")
    );
    read().await;
    assert!(!renewing(&state, &id));
    assert_eq!(records(&state, false).len(), 1);
}

/// Vapor 0.7.84 saved `config_dir: null` for `vapor harness add --provider claude`, also when
/// the shell's `CLAUDE_CONFIG_DIR` named another folder.
#[tokio::test]
async fn a_login_saved_without_a_folder_gets_one_only_with_proof_and_is_saved_as_it_was() {
    let home = tempfile::tempdir().unwrap();
    let own = home.path().join(".claude");
    std::fs::create_dir(&own).unwrap();
    let pool = home.path().join("pool.json");
    let id = AccountId("claude:old".into());
    let load = || {
        let policy = RoutingPolicy::default();
        let host = vapor_proto::HostId("local".into());
        DaemonState::load_for_host(policy, Some(pool.clone()), None, host)
            .unwrap()
            .with_home_dir(home.path().to_owned())
    };
    let folder_of = |state: DaemonState| {
        let id = id.clone();
        async move {
            state.find_claude_folder().await;
            let rows = state.accounts().await;
            rows.into_iter().find(|row| row.id == id).unwrap()
        }
    };
    let mut old = claude_row(&id.0, None);
    old.label = "ann@example.com (local)".into();
    load().upsert_account(old.clone()).await.unwrap();
    let saved = || {
        let rows = crate::state::load_snapshot(&pool).unwrap().accounts;
        rows.into_iter().find(|row| row.id == id).unwrap()
    };
    assert_eq!(saved().config_dir, None);

    // Nobody, or somebody else, is signed in there: the login may be in the shell's folder.
    assert_eq!(folder_of(load()).await.config_dir, None);
    let settings = |address: &str| {
        let account = serde_json::json!({"oauthAccount": {"emailAddress": address}});
        std::fs::write(home.path().join(".claude.json"), account.to_string()).unwrap();
    };
    settings("bob@example.com");
    assert_eq!(folder_of(load()).await.config_dir, None);

    // [usage.actions] The person can sign in after the daemon has started.
    let running = load();
    running.find_claude_folder().await;
    settings("Ann@example.com");
    let import = running.import_local_accounts().await.unwrap();
    assert!(import.imported.is_empty());
    let rows = running.accounts().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert!(local_profile(&running, &rows[0]).await.is_some());
    assert_eq!(saved().config_dir, None);

    // A concurrent add can be the first command to see the signed-in folder.
    let adding = load();
    let mut new = claude_row("claude:ann-example", Some(&own));
    new.label = "Ann@example.com".into();
    let (owner, added) = adding.save_account(new, true).await.unwrap();
    assert!(!added);
    assert_eq!(owner.id, id);
    assert!(local_profile(&adding, &owner).await.is_some());
    assert_eq!(saved().config_dir, None);

    let state = load();
    let row = folder_of(state.clone()).await;
    assert_eq!(row.config_dir.as_deref(), own.to_str());
    assert!(
        local_profile(&state, &row).await.is_some(),
        "it can be renewed"
    );
    // Vapor 0.7.84 starts this login from the file only while it has no folder there.
    state.hold_account(&id, "later".into()).await.unwrap();
    let held = saved();
    assert!(matches!(held.readiness, AccountReadiness::Held { .. }));
    assert_eq!(held.config_dir, None);

    // Another login of the same folder keeps it for itself.
    let mut other = claude_row("claude:work", Some(&own));
    other.label = "bob@example.com".into();
    load().upsert_account(other).await.unwrap();
    assert_eq!(folder_of(load()).await.config_dir, None);
}

#[tokio::test]
async fn a_signed_out_reading_drops_the_facet_and_the_record() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let now = DaemonState::now_secs();
    state
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + DAY)))])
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

// [queue.next] A previous sign-in can outlive the daemon. Failure to check
// its pane must leave a retry, including when the first attempt was automatic.
#[tokio::test]
async fn a_sign_in_that_rex_cannot_check_gets_a_request_and_a_retry_delay() {
    use crate::rex_link::tests::{FakeRex, groups, tab, until, willing};
    use vapor_proto::home::{LoginAct, Rex};
    let fake = FakeRex::new();
    let state = fake.daemon();
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let requests = fake.serve(groups(), |ask| {
        if ask["run"] == "look" {
            return Some(json!({"no":"code=refused status=409"}));
        }
        let mut answer = willing(ask)?;
        if ask["run"] == "open" {
            let group =
                json!({"id":"made-Sessions", "name":"Sessions", "tabs":[tab("w-9", "b-new")]});
            answer["layout"] = json!({"groups":[groups()[0],group]});
        }
        if ask["run"] == "focus" {
            answer["done"]["shown"] = true.into();
        }
        Some(answer)
    });
    until(&state, Rex::Connected).await;
    crate::home::usage::act(&state, id.0.clone(), LoginAct::SignIn)
        .await
        .unwrap();
    let guard = begin(&state, &id).unwrap();
    let expires = Expiry::from(DaemonState::now_secs() + DAY);
    state
        .note_claude_logins(vec![(id.clone(), Some(expires))])
        .await;
    assert!(records(&state, false).is_empty());
    let outcome = state
        .renew_with(
            &id,
            false,
            guard,
            "unused".into(),
            Arc::new(|| panic!("cannot open a second login")),
        )
        .await
        .unwrap();
    assert!(outcome.reason.unwrap().contains("Rex"));
    assert_eq!(records(&state, false).len(), 1);
    let failed_at = lock(&state.claude_logins().failed)[&id].0;
    assert_eq!(
        plan(
            Some(expires),
            failed_at + 1,
            false,
            true,
            Some(failed_at),
            None
        ),
        Plan::Notify
    );
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["run"] == "look")
            .count(),
        1
    );
}

/// The authorize page for `email`, with real time and a short poll.
struct Browser {
    profile: PathBuf,
    email: &'static str,
    clicks: Arc<AtomicUsize>,
    shown: Arc<StdMutex<Vec<bool>>>,
    closed: Arc<AtomicUsize>,
    remove: Option<(DaemonState, AccountId)>,
    /// `down`, `open-error`, or `panic` to fail that way; empty for a working browser.
    mode: &'static str,
}

impl BrowserTransport for Browser {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration.min(Duration::from_millis(5)));
    }
    fn list_connected_profiles(&self, _: Instant) -> Result<Vec<String>, String> {
        match self.mode {
            "missing" => Ok(vec!["claude:other".into()]),
            "down" => Err("failed connecting to vapor-browser at 127.0.0.1:7846".into()),
            "panic" => panic!("fixture browser failure"),
            _ => Ok(vec!["claude:work".into()]),
        }
    }
    fn open_tab(&self, url: &str, profile: &str, _: Instant) -> Result<String, String> {
        assert_eq!(profile, "claude:work");
        assert_eq!(url, "https://claude.com/cai/oauth/authorize?state=fixture");
        if self.mode == "open-error" {
            // Vapor Browser's own wording, which quotes the URL.
            return Err(format!("Navigation timed out while loading '{url}'"));
        }
        Ok("tab-1".into())
    }
    fn eval_js(&self, _: &str, expression: &str, _: Instant) -> Result<serde_json::Value, String> {
        if self.mode == "remove" && self.shown.lock().unwrap().is_empty() {
            return Ok(
                json!({"origin":"https://claude.ai","path":"/login","isLoginPage":true})
                    .to_string()
                    .into(),
            );
        }
        if self.mode == "code" {
            let shows = self.shown.lock().unwrap().len();
            if shows < 2 {
                assert!(!expression.contains("el.click()"));
                return Ok(json!({
                    "origin": "https://claude.ai",
                    "path": if shows == 0 { "/login" } else { "/verify" },
                    "isLoginPage": shows == 0,
                })
                .to_string()
                .into());
            }
        }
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
        if visible && let Some((state, id)) = &self.remove {
            tokio::runtime::Handle::current()
                .block_on(state.remove_account(id, false))
                .unwrap();
        }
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
    std::fs::write(profile.join("renewed"), status("2099-01-01T00:00:00.000Z")).unwrap();
    let bin = dir.path().join("claude");
    vapor_test_support::write_ready_script(
        &bin,
        r#"#!/bin/sh
case "$1 $2" in
"auth status") cat "$CLAUDE_CONFIG_DIR/status"; exit 0 ;;
"auth login")
    [ "$3 $4 $5" = "--claudeai --email builder@example.org" ] || exit 9
    : > "$CLAUDE_CONFIG_DIR/login-started"
    # The provider test launches the generated helper directly. Here the
    # renewal clock must cover the browser exchange, including the click.
    [ -x "$BROWSER" ] || exit 8
    /bin/sh "$BROWSER" "https://claude.com/cai/oauth/authorize?state=fixture" || exit 8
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
    let state =
        DaemonState::new(RoutingPolicy::default(), None, None).with_home_dir(dir.path().to_owned());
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
    browser_with(f, email, "")
}

fn browser_with(f: &Fixture, email: &'static str, mode: &'static str) -> Seen {
    let clicks = Arc::new(AtomicUsize::new(0));
    let shown = Arc::new(StdMutex::new(Vec::new()));
    let closed = Arc::new(AtomicUsize::new(0));
    let (profile, c, s, d) = (
        f.profile.clone(),
        clicks.clone(),
        shown.clone(),
        closed.clone(),
    );
    let remove = (mode == "remove").then(|| (f.state.clone(), f.id.clone()));
    let factory: BrowserFactory = Arc::new(move || {
        Box::new(Browser {
            profile: profile.clone(),
            email,
            clicks: c.clone(),
            shown: s.clone(),
            closed: d.clone(),
            remove: remove.clone(),
            mode,
        })
    });
    (factory, clicks, shown, closed)
}

// [queue.changed] The first browser request is in flight when the person removes the login.
#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn removing_a_login_before_its_first_prompt_cancels_the_renewal() {
    let f = fixture().await;
    let (browser, clicks, shown, closed) = browser_with(&f, EMAIL, "remove");
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, true, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert!(!response.renewed);
    assert!(f.state.account(&f.id).await.is_none());
    assert_eq!(*shown.lock().unwrap(), [true, false]);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
    assert!(records(&f.state, false).is_empty());
    assert!(!renewing(&f.state, &f.id));
}

// [queue.next] [queue.changed] [queue.answer-once]
#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn a_sign_in_can_return_from_needs_you_without_a_session() {
    use crate::home::needs;
    use vapor_proto::home::{Given, HomeReply, Reply};
    let f = fixture().await;
    let state = &f.state;
    let expiry = DaemonState::now_secs() + DAY;
    lock(&state.claude_logins().failed).insert(f.id.clone(), (0, login::SIGNED_OUT_PROFILE.into()));
    state
        .note_claude_logins(vec![(f.id.clone(), Some(expiry.into()))])
        .await;
    let before = needs::read(state).remove(0);
    let (browser, clicks, shown, closed) = browser_with(&f, EMAIL, "code");
    let guard = begin(state, &f.id).unwrap();
    let mut changes = state.home_signal().subscribe();
    let person = async {
        let step = loop {
            changes.changed().await.unwrap();
            if let Some(step) = needs::read(state)
                .into_iter()
                .find(|step| step.text != before.text)
            {
                break step;
            }
        };
        assert_eq!(step.id, before.id);
        assert!(step.session.is_none());
        assert!(step.until.is_some_and(|end| end > DaemonState::now_secs()));
        assert!(
            step.text.contains("Vapor Browser") && step.text.contains("code"),
            "{}",
            step.text
        );
        assert!(!step.text.contains("state="));
        let Reply::One { answers } = &step.reply else {
            panic!("expected an opening action")
        };
        assert_eq!(answers[0].label, "Open browser");
        assert!(answers[0].opens);
        assert!(
            !answers
                .iter()
                .any(|a| a.id == "sign_in" || a.id == RENEW_ACTION)
        );
        let press = |seen: String, id: &str| {
            needs::answer(state, step.id.clone(), seen, Given::One(id.into()))
        };
        state.note_claude_logins(vec![(f.id.clone(), None)]).await;
        assert_eq!(needs::read(state), std::slice::from_ref(&step));
        assert!(press(before.seen, "open").await.is_err());
        assert!(press(step.seen.clone(), "sign_in").await.is_err());
        assert_eq!(
            press(step.seen.clone(), &answers[0].id).await,
            Ok(HomeReply::Done)
        );
        step
    };
    let renew = state.renew_with(&f.id, true, guard, f.bin.clone(), browser);
    let (step, renewed) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(person, renew)
    })
    .await
    .unwrap();
    assert!(renewed.unwrap().renewed);
    assert_eq!(*shown.lock().unwrap(), [true, true, false]);
    assert_eq!(clicks.load(Ordering::SeqCst), 1);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(needs::read(state).is_empty());
    assert!(
        needs::answer(state, step.id, step.seen, Given::One("open".into()))
            .await
            .is_err()
    );
}

// [queue.next] [queue.changed] A manual renewal need not have a known expiry.
#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn a_sign_in_without_a_date_can_be_cancelled_and_retried() {
    use crate::home::needs;
    use vapor_proto::home::{Given, HomeReply, Reply};
    let f = fixture().await;
    std::fs::write(
        f.profile.join("status"),
        json!({"loggedIn":true,"email":EMAIL,"orgId":"org-1"}).to_string(),
    )
    .unwrap();
    let state = &f.state;
    let (browser, clicks, shown, closed) = browser_with(&f, EMAIL, "code");
    let guard = begin(state, &f.id).unwrap();
    let mut changes = state.home_signal().subscribe();
    let person = async {
        loop {
            changes.changed().await.unwrap();
            let Some(step) = needs::read(state).into_iter().next() else {
                continue;
            };
            if !step.text.contains("code") {
                continue;
            }
            assert!(
                !records(state, false)[0]
                    .content
                    .body
                    .as_ref()
                    .unwrap()
                    .contains(&step.text)
            );
            let answer = Given::One("cancel_sign_in".into());
            assert_eq!(
                needs::answer(state, step.id.clone(), step.seen.clone(), answer).await,
                Ok(HomeReply::Done)
            );
            break step;
        }
    };
    let renew = state.renew_with(&f.id, true, guard, f.bin.clone(), browser);
    let (step, result) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(person, renew)
    })
    .await
    .unwrap();
    assert!(!result.unwrap().renewed);
    assert_eq!(*shown.lock().unwrap(), [true, false]);
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    let [retry] = &needs::read(state)[..] else {
        panic!("expected a retry")
    };
    assert_eq!(step.id, retry.id);
    assert_ne!(step.seen, retry.seen);
    assert!(retry.text.contains("cancelled"));
    assert!(retry.until.is_none());
    let Reply::One { answers } = &retry.reply else {
        panic!("expected a retry action")
    };
    assert_eq!(answers[0].label, "Renew sign-in");
    assert_eq!(answers[1].label, "Use Claude Code…");
    state.note_claude_logins(vec![(f.id.clone(), None)]).await;
    assert_eq!(needs::read(state), std::slice::from_ref(retry));
    assert!(
        needs::answer(state, step.id, step.seen, Given::One("open".into()))
            .await
            .is_err()
    );
    let (browser, _, _, _) = browser_for(&f, EMAIL);
    let guard = begin(state, &f.id).unwrap();
    assert!(
        state
            .renew_with(&f.id, true, guard, f.bin.clone(), browser)
            .await
            .unwrap()
            .renewed
    );
    assert!(needs::read(state).is_empty());
}

#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn a_renewal_clicks_authorize_once_verifies_the_new_expiry_and_clears_the_record() {
    let f = fixture().await;
    let now = DaemonState::now_secs();
    f.state
        .note_claude_logins(vec![(f.id.clone(), Some(Expiry::from(now + DAY)))])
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
    assert_eq!(response.expires_at_secs, Some(4_070_908_800));
    assert_eq!(clicks.load(Ordering::SeqCst), 1);
    assert_eq!(*shown.lock().unwrap(), vec![true, false]);
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    assert!(records(&f.state, false).is_empty());
    assert_eq!(
        f.state
            .claude_logins()
            .reading(&f.id)
            .unwrap()
            .expiry
            .latest,
        4_070_908_800
    );
    assert!(
        begin(&f.state, &f.id).is_some(),
        "the guard ends with the renewal"
    );
    // A probe pass that read the old status during the renewal does not undo it.
    f.state
        .note_claude_logins(vec![(f.id.clone(), Some(Expiry::from(now + DAY)))])
        .await;
    assert_eq!(
        f.state
            .claude_logins()
            .reading(&f.id)
            .unwrap()
            .expiry
            .latest,
        4_070_908_800
    );
    assert!(records(&f.state, false).is_empty());
}

// Regression: a browser profile signed in to another Claude login is never
// authorized for this harness; the person gets the record instead.
#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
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
    // A second harness names the same folder through a symlink.
    let alias = f.profile.parent().unwrap().join("alias");
    std::os::unix::fs::symlink(&f.profile, &alias).unwrap();
    let mut twin = claude_row("claude:twin", Some(&alias));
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
async fn one_profile_folder_runs_one_login_at_a_time() {
    let f = fixture().await;
    let held = hold_profile(&f.state, &f.profile.canonicalize().unwrap()).unwrap();
    let (browser, clicks, ..) = browser_for(&f, EMAIL);
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, true, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert_eq!(response.reason.as_deref(), Some(PROFILE_BUSY));
    assert_eq!(clicks.load(Ordering::SeqCst), 0);
    assert!(
        !lock(&f.state.claude_logins().failed).contains_key(&f.id),
        "a busy folder is a refusal, not a failure"
    );
    drop(held);
}

#[tokio::test]
#[ignore = "after the timed run: starts mock Claude script for each probe (scripts/long-tests.sh)"]
async fn a_probe_pass_reads_the_expiry_of_a_profile_one_harness_owns() {
    let f = fixture().await;
    let home = f.profile.parent().unwrap().to_path_buf();
    let path = f.profile.join("status");
    let mut status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    status["loginExpiresAtEarliest"] = "2026-12-02T08:34:15Z".into();
    std::fs::write(path, status.to_string()).unwrap();
    f.state
        .probe_local_usage_with_home_and_bins(&home, "missing-agy", &f.bin, "missing-codex")
        .await
        .unwrap();
    let shown = f.state.local_snapshot().await;
    let row = shown.accounts.iter().find(|a| a.id == f.id).unwrap();
    assert_eq!(row.facets[FACET]["expires_at_secs"], 1_797_064_455);
    let reading = f.state.claude_logins().reading(&f.id).unwrap();
    assert_eq!(reading.expiry.renew_at(), 1_797_064_455 - 11 * DAY);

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
        .note_claude_logins(vec![(id.clone(), Some(Expiry::from(now + DAY)))])
        .await;
    let record = records(&state, false).remove(0);
    let answer = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(crate::tokens::Writer::Person),
        axum::Extension(crate::events_v2::HostRule::Socket),
        None,
        axum::extract::Path((record.id.clone(), "answer".into())),
        r#"{"request_id": "renew-1", "action": "approve"}"#.into(),
    )
    .await;
    assert_eq!(answer.status(), axum::http::StatusCode::OK);
    for _ in 0..2_000 {
        if lock(&state.claude_logins().failed).contains_key(&id) && !renewing(&state, &id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(lock(&state.claude_logins().failed).contains_key(&id));
    // The failed renewal opened the record again, with the reason.
    let reopened = records(&state, false);
    assert_eq!(reopened.len(), 1);
    assert_ne!(reopened[0].id, record.id);

    // Replaying the same request id returns the first response and starts nothing.
    lock(&state.claude_logins().failed).clear();
    let replay = crate::notifications_v2::change(
        axum::extract::State(state.clone()),
        axum::Extension(crate::tokens::Writer::Person),
        axum::Extension(crate::events_v2::HostRule::Socket),
        None,
        axum::extract::Path((record.id.clone(), "answer".into())),
        r#"{"request_id": "renew-1", "action": "approve"}"#.into(),
    )
    .await;
    assert_eq!(replay.status(), axum::http::StatusCode::OK);
    assert!(!renewing(&state, &id));
    tokio::task::yield_now().await;
    assert!(!lock(&state.claude_logins().failed).contains_key(&id));
}

// Regression: Vapor Browser's navigation errors quote the sign-in URL, which carries
// OAuth state. Neither the response nor the record may repeat them.
#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn a_browser_error_never_reaches_the_response_or_the_record() {
    let f = fixture().await;
    let (browser, ..) = browser_with(&f, EMAIL, "open-error");
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, true, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert_eq!(response.reason.as_deref(), Some(login::NOT_OPENED));
    let wire = serde_json::to_string(&response).unwrap();
    let record = serde_json::to_string(&records(&f.state, false)[0].to_json()).unwrap();
    for text in [
        &wire,
        &record,
        &lock(&f.state.claude_logins().failed)[&f.id].1,
    ] {
        assert!(!text.contains("state="), "{text}");
        assert!(!text.contains("https://claude.com"), "{text}");
    }
}

#[tokio::test]
#[ignore = "after the timed run: starts mock Claude and browser scripts (scripts/long-tests.sh)"]
async fn a_sign_in_that_lands_inside_the_window_counts_as_a_failure() {
    let f = fixture().await;
    let status = |at: &str| {
        json!({"loggedIn": true, "email": EMAIL, "orgId": "org-1", "loginExpiresAt": at})
            .to_string()
    };
    std::fs::write(f.profile.join("status"), status("2020-01-01T00:00:00Z")).unwrap();
    std::fs::write(f.profile.join("renewed"), status("2020-01-29T00:00:00Z")).unwrap();
    let (browser, clicks, ..) = browser_for(&f, EMAIL);
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, false, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert_eq!(clicks.load(Ordering::SeqCst), 1);
    assert!(!response.renewed);
    assert_eq!(response.reason.as_deref(), Some(login::SHORT_SIGN_IN));
    assert!(lock(&f.state.claude_logins().failed).contains_key(&f.id));
}

#[tokio::test]
#[ignore = "after the timed run: starts mock Claude script (scripts/long-tests.sh)"]
async fn an_unreachable_browser_stops_before_claude_code_starts() {
    use vapor_proto::home::{NeedKind, Reply};

    for (mode, reason) in [
        ("down", login::NOT_RUNNING),
        ("missing", login::SIGNED_OUT_PROFILE),
    ] {
        let f = fixture().await;
        let now = DaemonState::now_secs();
        let expires = Expiry::from(now + 7 * DAY);
        let read = |at| f.state.note_claude_logins(vec![(f.id.clone(), Some(at))]);
        let guard = begin(&f.state, &f.id).unwrap();
        read(expires).await;
        let (browser, ..) = browser_with(&f, EMAIL, mode);
        let response = f
            .state
            .renew_with(&f.id, false, guard, f.bin.clone(), browser)
            .await
            .unwrap();
        assert_eq!(response.reason.as_deref(), Some(reason));
        assert!(!f.profile.join("login-started").exists());
        let first = records(&f.state, false).remove(0);
        read(expires).await;
        let items = crate::home::needs::read(&f.state);
        let [item] = items.as_slice() else {
            panic!("expected one sign-in request")
        };
        assert_eq!(item.kind, NeedKind::SignIn);
        assert_eq!(item.id, first.id);
        assert_eq!(records(&f.state, false)[0].life.count, first.life.count);
        assert!(item.text.ends_with(reason), "{}", item.text);
        let Reply::One { answers } = &item.reply else {
            panic!("missing renewal action")
        };
        let answers: Vec<_> = answers.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(answers, ["Renew sign-in", "Use Claude Code…", "Dismiss"]);
        read(Expiry::from(now + 28 * DAY)).await;
        assert!(crate::home::needs::read(&f.state).is_empty());
    }
}

#[tokio::test]
#[ignore = "after the timed run: starts mock Claude script (scripts/long-tests.sh)"]
async fn a_panicking_renewal_is_a_failure_with_the_retry_wait() {
    let f = fixture().await;
    let (browser, ..) = browser_with(&f, EMAIL, "panic");
    let guard = begin(&f.state, &f.id).unwrap();
    let response = f
        .state
        .renew_with(&f.id, false, guard, f.bin.clone(), browser)
        .await
        .unwrap();
    assert!(!response.renewed);
    assert!(lock(&f.state.claude_logins().failed).contains_key(&f.id));
    assert!(lock(&f.state.claude_logins().profiles).is_empty());
}

#[tokio::test]
async fn the_same_reading_does_not_rewrite_the_record() {
    let state = DaemonState::new(RoutingPolicy::default(), None, None);
    let id = AccountId("claude:work".into());
    state.upsert_account(claude_row(&id.0, None)).await.unwrap();
    let at = DaemonState::now_secs() + DAY + 1_800;
    let expires = Expiry::from(at);
    state
        .note_claude_logins(vec![(id.clone(), Some(expires))])
        .await;
    let first = records(&state, false).remove(0);
    let later = content(&id, "Work", Some(expires), at - 60, None);
    assert_eq!(
        first.content.title, later.title,
        "the countdown must not reopen the request"
    );
    state
        .note_claude_logins(vec![(id.clone(), Some(expires))])
        .await;
    let second = records(&state, false).remove(0);
    assert_eq!(first.life.count, second.life.count);
    assert_eq!(first.life.updated, second.life.updated);
}
