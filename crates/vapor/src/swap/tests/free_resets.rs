// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Free resets at a limit. The pool here is the daemon's list of logins, and a claim changes it
//! as the daemon does.

use super::*;
use vapor_core::order::FreeReset;
use vapor_proto::LimitKind;
use vapor_providers::at_limit::Notes;

const DAY: u64 = 24 * 60 * 60;

/// A login that has used this share of its week, which ends in four days.
pub(super) fn login(id: &str, percent: u16, reset: Option<FreeReset>) -> AccountRecord {
    let now = now_secs();
    let usage = UsageSnapshot {
        observed_at_secs: now,
        weekly: Some(window(percent * 100, Some(now + 4 * DAY))),
        ..Default::default()
    };
    let mut login = metered(id, Path::new("/logins"), usage);
    if id.starts_with("codex") {
        login.provider = ProviderKind::Codex;
    }
    Notes { at_work: 0, reset }.put_on(&mut login);
    login
}

pub(super) fn free(claimed_at: Option<u64>) -> Option<FreeReset> {
    let ends = None;
    Some(FreeReset { ends, claimed_at })
}

/// A session whose client refused a turn a minute ago, on the first of its logins.
struct Scene {
    runner: PtySessionRunner<LocalPoolStore>,
    own: AccountRecord,
    claims: Arc<Mutex<Vec<String>>>,
    before: availability::Snapshot,
}

impl Scene {
    /// `answer` and `after` are what the daemon says to a claim, and the login after it.
    fn new(
        logins: &[AccountRecord],
        answer: ClaimResetStatus,
        after: Option<AccountRecord>,
    ) -> Self {
        let pool = Arc::new(LocalPoolStore::in_memory());
        for login in logins {
            pool.upsert_account(login.clone()).unwrap();
        }
        let own = logins[0].clone();
        let claims = Arc::<Mutex<Vec<String>>>::default();
        let (daemon, asked) = (Arc::clone(&pool), Arc::clone(&claims));
        let config = RunnerConfig::new(own.provider, "/work");
        let runner = PtySessionRunner::from_shared(config, pool);
        let runner = runner.with_claim_reset_callback(move |row| {
            asked.lock().unwrap().push(row.id.0.clone());
            if let Some(after) = &after {
                daemon.upsert_account(after.clone()).unwrap();
            }
            Some(ClaimResetResponse {
                account_id: row.id.clone(),
                provider: row.provider,
                status: answer,
                reason: None,
                reason_code: None,
                claim_url: None,
                source: "test".into(),
            })
        });
        let wait = own_login::OwnWait::new(&own, now_secs() - 60, None, 0);
        runner.own_wait.replace(Some(wait));
        Self {
            runner,
            own,
            claims,
            before: availability::Snapshot::default(),
        }
    }

    /// Goes through the list once, and names the login that the session moves to.
    fn walk(&mut self) -> Option<String> {
        let mut request = asks(&self.runner.config);
        request.exclude_accounts.push(self.own.id.clone());
        let replacement = Some((&self.own.id, &mut self.before, false));
        let lease = self.runner.acquire(request, replacement).unwrap()?;
        self.runner.transport.release_lease(lease.token).unwrap();
        Some(lease.account_id.0)
    }

    fn claims(&self) -> Vec<String> {
        self.claims.lock().unwrap().clone()
    }

    fn says(&self) -> Option<String> {
        let park = self.runner.park_at_limit(&self.own, false, 1, &self.before);
        park.waits.says
    }

    fn goes_on(&self) -> bool {
        self.runner.own_ready(Instant::now())
    }
}

// [limit.claim] [limit.wait] The week of a login comes back with its free reset, so the session
// stays there, although another login has room. Codex confirms the claim with new numbers.
// Claude's come seconds later.
#[test]
fn a_session_claims_its_own_free_reset_before_it_leaves() {
    let (a, b) = (
        login("codex:a", 100, free(None)),
        login("codex:b", 20, None),
    );
    let after = Some(login("codex:a", 0, None));
    let mut scene = Scene::new(&[a, b], ClaimResetStatus::Restored, after);
    assert_eq!(scene.walk(), None);
    assert_eq!(scene.claims(), ["codex:a"]);
    let _ = scene.says();
    assert!(scene.goes_on());

    let (a, b) = (
        login("claude:a", 100, free(None)),
        login("claude:b", 20, None),
    );
    let after = Some(login("claude:a", 100, free(Some(now_secs()))));
    let mut scene = Scene::new(&[a, b], ClaimResetStatus::Submitted, after);
    assert_eq!(scene.walk(), None);
    let says = scene.says();
    assert_eq!(
        says.as_deref(),
        Some("Vapor is claiming the free reset of claude:a.")
    );
    assert!(!scene.goes_on());
    // A second look claims nothing, and the new reading ends the wait.
    assert_eq!(scene.walk(), None);
    assert_eq!(scene.claims(), ["claude:a"]);
    let back = login("claude:a", 0, None);
    scene.runner.transport.upsert_account(back).unwrap();
    assert_eq!(scene.walk(), None);
    let _ = scene.says();
    assert!(scene.goes_on());
}

/// Codex's app server for a login with a full week and a free reset. It confirms the claim once
/// the test lets it.
#[cfg(unix)]
const CODEX: &str = r#"#!/bin/sh
root=${0%/*}
used=100 open=false
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"account/read"'*)
        result='{"account":{"type":"chatgpt","email":"seat@example.com"}}' ;;
    *'"method":"account/rateLimits/read"'*)
        result='{"ordinaryUsageAllowed":'$open',"rateLimits":{"primary":{"usedPercent":'$used',"windowDurationMins":10080,"resetsAt":END}},"rateLimitResetCredits":{"credits":[{"creditId":"free","status":"available","resetType":"codexRateLimits"}]}}' ;;
    *'"method":"account/rateLimitResetCredit/consume"'*)
        touch "$root/asked"
        until [ -f "$root/go" ]; do sleep 0.02; done
        used=0 open=true
        result='{"outcome":"reset"}' ;;
    *) result='{}' ;;
    esac
    printf '{"id":%s,"result":%s}\n' "$id" "$result"
done
"#;

// [limit.wait] Vapor is claiming the free reset of a login when a second session there is refused.
// Codex confirms the claim after that, so the session goes on in the new week. It doesn't leave
// for another login.
#[cfg(unix)]
#[test]
#[ignore = "waits for the second after a refusal (scripts/long-tests.sh)"]
fn a_session_refused_during_a_claim_goes_on_in_the_new_week() {
    use vapor_providers::codex_rpc::{ClaimRequester, claim_codex_reset_sync};
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let (codex, journal) = (file("codex"), file("codex-resets.json"));
    let end = (now_secs() + 4 * DAY).to_string();
    vapor_test_support::write_executable(&codex, CODEX.replace("END", &end), 0o755);
    let began = now_secs();
    let claim = std::thread::spawn(move || {
        let (bin, within) = (codex.to_str().unwrap(), Duration::from_secs(15));
        let by = ClaimRequester::Unattended;
        claim_codex_reset_sync(bin, None, "codex:a", &journal, began, within, by).unwrap()
    });
    while !file("asked").exists() {
        assert!(!claim.is_finished());
        std::thread::sleep(Duration::from_millis(5));
    }

    let (a, b) = (
        login("codex:a", 100, free(Some(began))),
        login("codex:b", 20, None),
    );
    let mut scene = Scene::new(&[a.clone(), b], ClaimResetStatus::NotClaimed, None);
    let refused = now_secs();
    let wait = own_login::OwnWait::new(&a, refused, None, 0);
    scene.runner.own_wait.replace(Some(wait));
    assert_eq!(scene.walk(), None);
    let _ = scene.says();
    assert!(!scene.goes_on());

    std::thread::sleep(Duration::from_secs(refused + 1 - began));
    std::fs::write(file("go"), "").unwrap();
    let confirmed = claim.join().unwrap();
    assert_eq!(confirmed.status, ClaimResetStatus::Restored);
    // The daemon keeps the reading that confirms the claim.
    let mut back = login("codex:a", 0, None);
    back.usage = confirmed.updated_usage;
    scene.runner.transport.upsert_account(back).unwrap();
    assert_eq!(scene.walk(), None);
    let _ = scene.says();
    assert!(scene.goes_on());
    assert!(scene.claims().is_empty());
}

// [limit.switch] The daemon claims nothing. The session goes on elsewhere, and doesn't ask again
// and again while it waits.
#[test]
fn a_claim_that_comes_to_nothing_leaves_the_other_logins() {
    let a = login("claude:a", 100, free(None));
    let b = login("claude:b", 20, None);
    let refused = ClaimResetStatus::NotClaimed;
    let mut scene = Scene::new(&[a.clone(), b], refused, None);
    assert_eq!(scene.walk().as_deref(), Some("claude:b"));
    assert_eq!(scene.claims(), ["claude:a"]);

    let mut scene = Scene::new(&[a], refused, None);
    assert_eq!((scene.walk(), scene.walk()), (None, None));
    assert_eq!(scene.claims(), ["claude:a"]);
}

// [limit.claim] [limit.switch] Without room anywhere, the free reset of another login makes some.
#[test]
fn a_free_reset_on_another_login_makes_room_there() {
    let (a, b) = (
        login("codex:a", 100, None),
        login("codex:b", 100, free(None)),
    );
    let after = Some(login("codex:b", 0, None));
    let mut scene = Scene::new(&[a, b], ClaimResetStatus::Restored, after);
    assert_eq!(scene.walk().as_deref(), Some("codex:b"));
    assert_eq!(scene.claims(), ["codex:b"]);

    // Claude's numbers come later, and the session waits for them.
    let (a, b) = (
        login("claude:a", 100, None),
        login("claude:b", 100, free(None)),
    );
    let after = Some(login("claude:b", 100, free(Some(now_secs()))));
    let mut scene = Scene::new(&[a, b], ClaimResetStatus::Submitted, after);
    assert_eq!((scene.walk(), scene.walk()), (None, None));
    let says = scene.says();
    assert_eq!(
        says.as_deref(),
        Some("Vapor is claiming the free reset of claude:b.")
    );
    let back = login("claude:b", 0, None);
    scene.runner.transport.upsert_account(back).unwrap();
    assert_eq!(scene.walk().as_deref(), Some("claude:b"));
    assert_eq!(scene.claims(), ["claude:b"]);
}

// A reset can't be taken back. A client that only warns has refused nothing, and a login whose
// sign-in ended has another problem.
#[test]
fn a_warning_or_an_ended_sign_in_claims_no_free_reset() {
    for signed_in in [true, false] {
        let a = login("codex:a", 95, free(None));
        let logins = [a, login("codex:b", 20, None)];
        let mut scene = Scene::new(&logins, ClaimResetStatus::Restored, None);
        if signed_in {
            scene.runner.own_wait.take();
        } else {
            let mut wait = scene.runner.own_wait.borrow_mut();
            wait.as_mut().unwrap().require_recovery();
        }
        assert_eq!(scene.walk().as_deref(), Some("codex:b"));
        assert!(scene.claims().is_empty());
    }
}

// [limit.claim] The reading can be minutes older than the refusal. The client's words say which
// limit is full, and five hours alone are not worth a free reset. Codex says only when its limit
// ends, and no five hours end days from now.
#[test]
fn the_refusal_says_which_limit_is_full_before_the_next_reading_does() {
    let (week, session) = (Some(LimitKind::Week), Some(LimitKind::Session));
    for (client, limit, ends_in, stays) in [
        ("claude", week, None, true),
        ("claude", session, None, false),
        ("claude", None, None, false),
        ("codex", None, Some(4 * DAY), true),
        ("codex", None, Some(DAY / 6), false),
        ("codex", None, None, false),
        ("codex", Some(LimitKind::Model), Some(4 * DAY), false),
    ] {
        let [own, other] = ["a", "b"].map(|name| format!("{client}:{name}"));
        let mut a = login(&own, 60, free(None));
        a.usage.as_mut().unwrap().observed_at_secs -= 120;
        let logins = [a.clone(), login(&other, 20, None)];
        let after = Some(login(&own, 0, None));
        let mut scene = Scene::new(&logins, ClaimResetStatus::Submitted, after);
        let refused = now_secs() - 60;
        let mut wait = own_login::OwnWait::new(&a, refused, ends_in.map(|s| refused + s), 0);
        wait.limit = limit;
        scene.runner.own_wait.replace(Some(wait));
        let case = format!("{client} {limit:?} {ends_in:?}");
        let goes_to = (!stays).then_some(other);
        assert_eq!(scene.walk(), goes_to, "{case}");
        let claimed = if stays { vec![own] } else { vec![] };
        assert_eq!(scene.claims(), claimed, "{case}");
    }
}

#[test]
fn a_refusal_names_its_limit() {
    use vapor_vt::samples;
    let named = |frame: &str| {
        let (mut client, ..) = idle_handoff_client();
        client.draw(frame.as_bytes());
        own_login::named_limit(&client)
    };
    let menu = |limit: &str| samples::CLAUDE_LIMIT_MENU.replace("limit for this model", limit);
    let model = Some(LimitKind::Model);
    assert_eq!(named(samples::CLAUDE_LIMIT_MENU), model);
    assert_eq!(named(&menu("weekly limit")), Some(LimitKind::Week));
    assert_eq!(named(&menu("session limit")), Some(LimitKind::Session));
    assert_eq!(named(samples::CLAUDE_LIMIT_HISTORY), Some(LimitKind::Week));
    assert_eq!(named(samples::CLAUDE_LIMIT_WAIT), None);
    assert_eq!(named(samples::CODEX_USAGE_LIMIT), None);
    for space in [" ", "\r\n"] {
        let of_a_model = format!("usage limit for{space}GPT-6.3-Astra.");
        let frame = samples::CODEX_USAGE_LIMIT.replace("usage limit.", &of_a_model);
        assert_eq!(named(&frame), model, "{space:?}");
    }
}
