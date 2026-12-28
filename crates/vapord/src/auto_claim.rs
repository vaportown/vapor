// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! After each reading of Codex's own numbers, Vapor claims the free reset of a login that has run
//! out, or whose offer is about to end.
//!
//! Reset credits are consumable, so every condition must hold on a native reading from
//! this probe pass, and an attempt that may have spent a credit is never retried here.

use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};
use vapor_providers::codex_rpc::{ClaimRequester, automatic_claim_blocked};

use crate::resets::codex::codex_due;
use crate::state::DaemonState;

/// `VAPOR_AUTO_CLAIM_RESET`: unset, empty, or a plain "on" leaves automatic claims on.
pub(crate) fn enabled(value: Option<&str>) -> bool {
    matches!(value, None | Some("" | "1" | "true" | "on" | "yes"))
}

/// A quota can hide a duplicate, a lost login, or a restriction on another machine.
/// A timed hold also hides the login, so check the visible hold first.
pub(crate) fn unattended_allowed(row: &AccountRecord) -> bool {
    !vapor_core::ranking::operator_hold(&row.readiness)
        && *vapor_core::lease::provider_readiness(row) == AccountReadiness::Ready
}

/// Whether to claim the reset that this login has until `ends`.
fn due(row: &AccountRecord, ends: Option<u64>, now: u64) -> bool {
    row.provider == ProviderKind::Codex
        && !vapor_providers::onboarding::is_retired_managed_codex(row)
        && unattended_allowed(row)
        && codex_due(row, ends, now)
}

impl DaemonState {
    /// The service may forbid claims. The person's choice can change between logins.
    pub(crate) fn claims_resets(&self) -> bool {
        crate::settings::is_on(self, vapor_proto::settings::Setting::ClaimResets)
    }

    /// Claims for each natively observed account that qualifies. The caller holds the
    /// probe lock, so automatic claims never overlap.
    pub(crate) async fn auto_claim_resets(&self, observed: &[(AccountId, u64)], codex_bin: &str) {
        // Without persisted state there is no private journal to remember an attempt.
        if self.state_path().is_none() || self.allow_subscriptions().is_err() {
            return;
        }
        self.ask_about_codex_resets(observed).await;
        let journal = self.state_dir().join("codex-resets.json");
        for (id, revision) in observed {
            let now = Self::now_secs();
            // A count alone names no credit to claim.
            let Some((ends, _)) = self.usage_notes().offer(id, now) else {
                continue;
            };
            let Some(row) = self.account(id).await.filter(|row| due(row, ends, now)) else {
                continue;
            };
            if !self.claims_resets() {
                return;
            }
            if automatic_claim_blocked(&journal, &id.0, now)
                || !self.begin_auto_claim(id, *revision, now).await
            {
                continue;
            }
            match self
                .claim_codex_reset(row, *revision, codex_bin, ClaimRequester::Unattended)
                .await
            {
                Ok(response) => eprintln!(
                    "vapord: automatic reset claim for {}: {:?} ({})",
                    crate::probe::log_id(id),
                    response.status,
                    response.reason.as_deref().unwrap_or("no reason given")
                ),
                Err(err) => eprintln!(
                    "vapord: automatic reset claim for {} failed: {err}",
                    crate::probe::log_id(id)
                ),
            }
            // The journal names each claim that may have reached Codex.
            if !automatic_claim_blocked(&journal, &id.0, now) {
                self.wait_to_claim(id, now + crate::resets::TRY_AGAIN).await;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::state::DaemonState;
    use futures_util::future::join_all;
    use std::fs;
    use std::path::PathBuf;
    use vapor_proto::{AccountId, AccountReadiness, AccountRecord, ProviderKind};

    /// A disposable Codex app-server. Control files beside it choose the meter and the
    /// consume result, and every consume request appends one line to `consumed`. It is a
    /// shell script because each probe starts it: a Python one cost an interpreter start
    /// per probe. Requests arrive as compact JSON with sorted keys, so `id` comes first.
    const MOCK: &str = r#"#!/bin/sh
case "$*" in *'features list') exit 0 ;; esac
root=${0%/*}
IFS= read -r now < "$root/now" || exit 1
setting() { value=$2; [ -f "$root/$1" ] && IFS= read -r value < "$root/$1"; }
while IFS= read -r line; do
    case "$line" in '{"id":'[0-9]*) ;; *) continue ;; esac
    id=${line#'{"id":'}
    id=${id%%,*}
    case "$line" in
    *'"method":"account/rateLimits/read"'*)
        if [ -f "$root/display" ]; then
            setting display normal
            [ "$value" = notify ] && echo '{"method":"account/updated","params":{}}'
            payer='"accountId":"seat",'
            [ "$value" = missing ] && payer=''
            printf '{"id":%s,"result":{%s"rateLimits":{"planType":"pro","primary":{"usedPercent":10,"windowDurationMins":10080,"resetsAt":%s}}}}\n' "$id" "$payer" "$((now + 86400))"
            continue
        fi
        ;;
    esac
    case "$line" in
    *'"method":"initialize"'*) reply='"result":{}' ;;
    *'"method":"account/read"'*)
        if [ -f "$root/display" ]; then
            email=active
            workspace=home
            setting display normal
            case "$value $*" in
                store*cli_auth_credentials_store*) email=old ;;
                workspace*) [ "$CODEX_HOME" = "$root/other" ] && workspace=other ;;
                paths*)
                    case "$CODEX_HOME" in
                        *' ') email=space ;;
                        *'\') email=backslash ;;
                    esac ;;
            esac
            printf '{"id":%s,"result":{"account":{"type":"chatgpt","accountId":"seat","email":"%s@example.test","planType":"pro","workspaceName":"%s"}}}\n' "$id" "$email" "$workspace"
            continue
        fi
        setting tier pro
        reply='"result":{"account":{"type":"chatgpt","email":"seat@example.test","planType":"'"$value"'"}}'
        [ -f "$root/signed_out" ] && reply='"result":{"account":null,"requiresOpenaiAuth":true}' ;;
    *'"method":"account/rateLimits/read"'*)
        if [ -f "$root/reads" ]; then echo 1 >> "$root/reads"; fi
        if [ -f "$root/restored" ]; then used=0; else setting used 100; used=$value; fi
        setting reset_in 432000
        if [ "$used" -lt 100 ]; then allowed=true; else allowed=false; fi
        credit='"creditId":"credit","status":"available","resetType":"codexRateLimits"'
        credits="{$credit}"
        if [ -f "$root/ends_in" ]; then
            ends=$value
            setting ends_in
            credits="{$credit,\"expiresAt\":$((now + value))}"
            value=$ends
        fi
        [ -f "$root/no_credit" ] && credits=''
        if [ -f "$root/other_tier" ]; then
            reply='"result":{"rateLimits":{"planType":"plus","secondary":{"usedPercent":10,"windowDurationMins":10080}}}'
            printf '{"id":%s,%s}\n' "$id" "$reply"
            continue
        fi
        reply="\"result\":{\"rateLimits\":{\"secondary\":{\"usedPercent\":$used,\"windowDurationMins\":10080,\"resetsAt\":$((now + value))}},\"ordinaryUsageAllowed\":$allowed,\"rateLimitResetCredits\":{\"credits\":[$credits]}}" ;;
    *'"method":"account/rateLimitResetCredit/consume"'*)
        echo 1 >> "$root/consumed"
        setting mode ok
        reply='"result":{"outcome":"reset"}'
        [ "$value" = ok ] && : > "$root/restored"
        [ "$value" = nothing ] && reply='"result":{"outcome":"nothingToReset"}'
        [ "$value" = error ] && reply='"error":{"code":1,"message":"lost"}' ;;
    *) printf '{"id":%s}\n' "$id"; continue ;;
    esac
    printf '{"id":%s,%s}\n' "$id" "$reply"
done
"#;

    struct Fixture {
        home: PathBuf,
        bin: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().to_path_buf();
            fs::create_dir_all(home.join(".codex")).unwrap();
            fs::write(home.join(".codex/auth.json"), "{}\n").unwrap();
            // Give all probes the same reset times without spawning date per request.
            fs::write(home.join("now"), format!("{}\n", DaemonState::now_secs())).unwrap();
            let bin = home.join("codex");
            vapor_test_support::write_ready_script(&bin, MOCK, 0o755);
            Self {
                home,
                bin,
                _dir: dir,
            }
        }

        fn set(&self, name: &str, value: &str) {
            fs::write(self.home.join(name), value).unwrap();
        }

        fn consumed(&self) -> usize {
            fs::read_to_string(self.home.join("consumed")).map_or(0, |log| log.lines().count())
        }

        async fn state(&self) -> DaemonState {
            let state = DaemonState::load_or_new(
                Default::default(),
                Some(self.home.join("pool.json")),
                None,
            )
            .unwrap()
            .with_home_dir(self.home.clone());
            if state.snapshot().await.accounts.is_empty() {
                state.upsert_account(self.account()).await.unwrap();
            }
            state
        }

        fn account(&self) -> AccountRecord {
            AccountRecord {
                facets: Default::default(),
                id: AccountId("codex:default".into()),
                provider: ProviderKind::Codex,
                label: "Codex (default)".into(),
                host_id: None,
                pinned_host: None,
                config_dir: Some(self.home.join(".codex").to_string_lossy().into_owned()),
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            }
        }

        async fn probe(&self, state: &DaemonState) {
            let bin = self.bin.to_str().unwrap();
            state
                .probe_local_usage_with_home_and_bins(&self.home, "missing", "missing", bin)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts mock Codex profiles (scripts/long-tests.sh)"]
    async fn login_display_keeps_distinct_unix_profile_names_separate() {
        let fixture = Fixture::new();
        fixture.set("display", "paths");
        let state = fixture.state().await;
        for (name, suffix) in [("space", " "), ("backslash", "\\")] {
            let profile = fixture.home.join(format!(".codex{suffix}"));
            fs::create_dir(&profile).unwrap();
            fs::write(profile.join("auth.json"), "{}").unwrap();
            let mut other = fixture.account();
            other.config_dir = Some(profile.to_string_lossy().into_owned());
            other.id = AccountId(format!("codex:{name}"));
            state.upsert_account(other).await.unwrap();
        }
        fixture.probe(&state).await;
        let rows = state.local_snapshot().await.accounts;
        assert_eq!(rows.len(), 3);
        for row in rows {
            let expected = match row.id.0.as_str() {
                "codex:default" => "active@example.test",
                "codex:space" => "space@example.test",
                "codex:backslash" => "backslash@example.test",
                _ => unreachable!(),
            };
            assert_eq!(row.login_email(), Some(expected), "{}", row.id.0);
            assert_eq!(row.same_login_as().count(), 0, "{}", row.id.0);
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts mock Codex profiles (scripts/long-tests.sh)"]
    async fn login_display_uses_the_effective_store_and_onboarding_comparison() {
        let mut cases = Vec::new();
        for mode in ["normal", "missing", "notify", "workspace", "store", "warm"] {
            let fixture = Fixture::new();
            fixture.set("display", mode);
            let state = fixture.state().await;
            if mode == "warm" {
                fixture.probe(&state).await;
                let row = state.local_snapshot().await.accounts.remove(0);
                assert_eq!(row.login_email(), Some("active@example.test"));
                assert_eq!(row.same_login_as().count(), 0);
            }
            let profile = fixture.home.join("other");
            fs::create_dir_all(&profile).unwrap();
            fs::write(profile.join("auth.json"), "{}").unwrap();
            let mut other = fixture.account();
            other.config_dir = Some(profile.to_string_lossy().into_owned());
            other.id = AccountId("codex:other".into());
            other.label = "Other".into();
            state.upsert_account(other).await.unwrap();
            fixture.probe(&state).await;
            let rows = state.local_snapshot().await.accounts;
            assert_eq!(rows.len(), 2);
            for row in rows {
                cases.push((
                    mode,
                    row.login_email().map(str::to_owned),
                    row.same_login_as().count(),
                ));
            }
            assert_eq!(fixture.consumed(), 0);
        }
        for (mode, email, peers) in &cases {
            assert_eq!(email.as_deref(), Some("active@example.test"), "{cases:?}");
            assert_eq!(
                *peers,
                usize::from(matches!(*mode, "normal" | "store" | "warm")),
                "{cases:?}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts a local Codex usage probe (scripts/long-tests.sh)"]
    async fn managed_login_is_local_and_follows_the_profile_that_was_probed() {
        let fixture = Fixture::new();
        fixture.set("used", "10");
        let profile = fixture.home.join(".config/vapor/profiles/codex/work");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join("auth.json"), "{}").unwrap();
        let mut account = fixture.account();
        account.id = AccountId("codex:work".into());
        account.label = "Work".into();
        account.config_dir = Some(profile.to_string_lossy().into_owned());
        let state = DaemonState::new(Default::default(), None, None);
        state.upsert_account(account).await.unwrap();
        fixture.probe(&state).await;

        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(row.label, "Work");
        let display = row
            .facets
            .get("vapor-native-login")
            .expect("verified profile login");
        assert_eq!(display["email"], "seat@example.test");
        assert_eq!(display["plan"], "pro");
        assert!(
            !serde_json::to_string(&state.snapshot().await)
                .unwrap()
                .contains("seat@example.test")
        );
        fs::write(profile.join("auth.json"), "{}\n").unwrap();
        assert!(
            !state.local_snapshot().await.accounts[0]
                .facets
                .contains_key("vapor-native-login")
        );
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server script for each probe (scripts/long-tests.sh)"]
    async fn probe_claims_once_for_an_exhausted_native_account() {
        let fixture = Fixture::new();
        let state = fixture.state().await;
        fixture.probe(&state).await;
        assert_eq!(fixture.consumed(), 1);
        let row = state.snapshot().await.accounts.remove(0);
        assert_eq!(row.usage.unwrap().weekly.unwrap().used.0, 0);
        // A second exhaustion inside the cooldown waits, including after a restart.
        fs::remove_file(fixture.home.join("restored")).unwrap();
        fixture.probe(&state).await;
        fixture.probe(&fixture.state().await).await;
        assert_eq!(fixture.consumed(), 1);
    }

    #[tokio::test]
    async fn a_running_daemon_checks_the_replacement_codex_before_using_a_subscription() {
        // The provider shares its on-disk cache with other processes. Give this
        // test its own HOME without changing the other tests' environment.
        const CHILD: &str = "VAPOR_CODEX_OPTIONS_TEST";
        const NAME: &str = "auto_claim::tests::a_running_daemon_checks_the_replacement_codex_before_using_a_subscription";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME])
                .env_clear()
                .env(CHILD, "1")
                .env("HOME", home.path())
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            let report = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && report.contains("1 passed"),
                "{report}"
            );
            return;
        }
        let fixture = Fixture::new();
        fixture.set("used", "50");
        fixture.set("reads", "");
        let state = fixture.state().await;
        let reads = || fs::read_to_string(fixture.home.join("reads")).unwrap();
        fixture.probe(&state).await;
        assert_eq!(reads(), "1\n");

        // The next release at the same path rejects a pin. The native sign-in
        // check can still run, but no pinned app-server may start.
        vapor_test_support::write_ready_script(
            &fixture.bin,
            r#"#!/bin/sh
case "$*" in
    --version) echo 'codex-cli 0.181.0' ;;
    *forced_login_method=*'features list')
        echo 'Error: unknown configuration field `forced_login_method` for -c/--config.' >&2
        exit 1 ;;
    *'features list') exit 0 ;;
    *model_provider=*'app-server'*) echo unexpected >> "${0%/*}/reads"; exit 2 ;;
esac
"#,
            0o700,
        );
        fixture.probe(&state).await;
        let trouble = state.usage_trouble().all();
        let reason = &trouble[&fixture.account().id];
        assert!(reason.contains("forced_login_method") && reason.contains("0.181.0"));
        assert!(reason.contains("vapor update") && reason.contains("older Codex"));
        assert_eq!(reads(), "1\n");

        vapor_test_support::write_ready_script(&fixture.bin, MOCK, 0o700);
        fixture.probe(&state).await;
        assert!(state.usage_trouble().all().is_empty());
        assert_eq!(reads(), "1\n1\n");
        assert_eq!(fixture.consumed(), 0);
    }

    #[tokio::test]
    async fn a_wrapper_cannot_spend_a_reset_that_the_person_kept() {
        use vapor_proto::ClaimResetStatus;
        use vapor_proto::settings::Setting::ClaimResets;
        use vapor_providers::codex_rpc::ClaimRequester::{Person, Unattended};

        let fixture = Fixture::new();
        let state = fixture.state().await;
        let row = fixture.account();
        let revision = state
            .ledger()
            .read()
            .await
            .account_revision(&row.id)
            .unwrap();
        let bin = fixture.bin.to_str().unwrap();
        let claim = |who| state.claim_codex_reset(row.clone(), revision, bin, who);
        crate::settings::set(&state, [(ClaimResets, false)].into(), false)
            .await
            .unwrap();
        assert_eq!(
            claim(Unattended).await.unwrap().status,
            ClaimResetStatus::NotClaimed
        );
        assert_eq!(fixture.consumed(), 0);
        assert_eq!(
            claim(Person).await.unwrap().status,
            ClaimResetStatus::Restored
        );
        assert_eq!(fixture.consumed(), 1);
    }

    #[tokio::test]
    async fn settings_now_the_next_probe_and_forecast_follow_claim_resets() {
        use vapor_proto::settings::Setting::ClaimResets;

        let fixture = Fixture::new();
        fixture.set("used", "99");
        let state = fixture.state().await;
        let listed = || {
            let login = crate::home::usage::read(&state).logins.remove(0);
            (login.to_claim, login.claims_itself)
        };
        assert_eq!(listed(), (0, false));
        fixture.probe(&state).await;
        assert_eq!(listed(), (1, true));
        assert_eq!(fixture.consumed(), 0);

        // Turning claims off keeps the offer visible, without starting a cooldown.
        let claims = |on| crate::settings::set(&state, [(ClaimResets, on)].into(), false);
        claims(false).await.unwrap();
        assert_eq!(listed(), (1, false));
        fixture.set("used", "100");
        fixture.probe(&state).await;
        assert_eq!(fixture.consumed(), 0);
        assert_eq!(listed(), (1, false));

        claims(true).await.unwrap();
        assert_eq!(listed(), (1, true));
        fixture.probe(&state).await;
        assert_eq!(fixture.consumed(), 1);
        assert_eq!(listed(), (0, false));
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server script for each probe (scripts/long-tests.sh)"]
    async fn nothing_uses_a_codex_login_while_nobody_is_signed_in_to_it() {
        use vapor_proto::home::LoginState;
        for used in ["10", "100"] {
            let fixture = Fixture::new();
            fixture.set("used", used);
            fixture.set("no_credit", "");
            let state = fixture.state().await;
            let login = || crate::home::usage::read(&state).logins.remove(0);
            fixture.probe(&state).await;
            let before = login();
            fixture.set("signed_out", "");
            fixture.probe(&state).await;
            let out = login();
            assert_eq!(out.state, LoginState::SignedOut, "{used}");
            assert_eq!(out.windows, before.windows, "its last numbers stay");
            let row = state.snapshot().await.accounts.remove(0);
            assert_ne!(row.readiness, AccountReadiness::Ready);
            fs::remove_file(fixture.home.join("signed_out")).unwrap();
            fixture.probe(&state).await;
            assert_eq!(login().state, before.state, "{used}");
        }
    }

    // Each case has its own home, mock, and daemon state, so the cases run at once.
    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server script for each probe (scripts/long-tests.sh)"]
    async fn probe_keeps_the_credit_when_a_condition_is_missing() {
        // Codex starts a new week, so two days of the old one are too little.
        let missing = [("used", "99"), ("reset_in", "172800"), ("no_credit", "")].map(
            |(file, value)| async move {
                let fixture = Fixture::new();
                fixture.set(file, value);
                fixture.probe(&fixture.state().await).await;
                assert_eq!(fixture.consumed(), 0, "{file}={value}");
            },
        );
        let held = async {
            let fixture = Fixture::new();
            let state = fixture.state().await;
            let id = fixture.account().id;
            state.hold_account(&id, "maintenance".into()).await.unwrap();
            fixture.probe(&state).await;
            assert_eq!(fixture.consumed(), 0, "held");
        };
        let opted_out = async {
            let fixture = Fixture::new();
            let state = fixture.state().await;
            use vapor_proto::settings::Setting::ClaimResets;
            crate::settings::set(&state, [(ClaimResets, false)].into(), false)
                .await
                .unwrap();
            fixture.probe(&state).await;
            assert_eq!(fixture.consumed(), 0, "opted out");
        };
        tokio::join!(join_all(missing), held, opted_out);
    }

    // [limit.claim] [usage.actions]
    /// A reset that nobody uses is lost. What Codex answers before a limit is full is unknown, so
    /// that answer costs nothing at the limit.
    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server script for each probe (scripts/long-tests.sh)"]
    async fn a_codex_reset_is_used_before_it_is_lost() {
        // Five days of the week are left.
        for (used, minutes, mode, claims) in [
            ("70", 70, "ok", 1),
            ("50", 70, "ok", 0),
            ("50", 50, "ok", 1),
            ("20", 50, "ok", 0),
            ("70", 70, "nothing", 1),
        ] {
            let fixture = Fixture::new();
            fixture.set("used", used);
            fixture.set("ends_in", &(minutes * 60).to_string());
            fixture.set("mode", mode);
            fixture.probe(&fixture.state().await).await;
            assert_eq!(
                fixture.consumed(),
                claims,
                "{used} used, {minutes} minutes left"
            );
            if mode == "nothing" {
                fixture.set("used", "100");
                fixture.set("mode", "ok");
                fixture.probe(&fixture.state().await).await;
                assert_eq!(fixture.consumed(), 2, "at the limit");
            }
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server script for each probe (scripts/long-tests.sh)"]
    async fn uncertain_or_unconfirmed_claims_are_not_retried_after_the_cooldown() {
        join_all(["error", "unconfirmed"].map(|mode| async move {
            let fixture = Fixture::new();
            fixture.set("mode", mode);
            fixture.probe(&fixture.state().await).await;
            assert_eq!(fixture.consumed(), 1);
            // Age the journal past the cooldown, then restart.
            let path = fixture.home.join("codex-resets.json");
            let mut journal: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let past = DaemonState::now_secs() - 2 * 86_400;
            journal["entries"][0]["created_at_secs"] = past.into();
            journal["entries"][0]["updated_at_secs"] = past.into();
            fs::write(&path, journal.to_string()).unwrap();
            fixture.probe(&fixture.state().await).await;
            assert_eq!(fixture.consumed(), 1, "{mode}");
        }))
        .await;
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts a mock app-server script (scripts/long-tests.sh)"]
    async fn probe_refreshes_the_native_login_display() {
        let fixture = Fixture::new();
        fixture.set("used", "10");
        let state = fixture.state().await;
        fixture.probe(&state).await;
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(row.label, "seat@example.test (local)");
        assert_eq!(row.facets["vapor-native-login"]["plan"], "pro");
        fixture.set("tier", "promax");
        fixture.probe(&state).await;
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(row.facets["vapor-native-login"]["plan"], "promax");
        fixture.set("tier", "pro");
        fixture.probe(&state).await;
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(row.login_plan(), Some("Pro 200"));
        fixture.set("other_tier", "");
        fixture.probe(&state).await;
        let row = state.local_snapshot().await.accounts.remove(0);
        assert_eq!(row.login_plan(), None);
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts the mock app-server for reset checks (scripts/long-tests.sh)"]
    async fn sessions_at_the_same_limit_share_only_the_outstanding_check() {
        use vapor_proto::ClaimResetStatus;
        use vapor_providers::codex_rpc::ClaimRequester::{Person, Unattended};
        let fixture = Fixture::new();
        let state = fixture.state().await;
        let row = fixture.account();
        let revision = state
            .ledger()
            .read()
            .await
            .account_revision(&row.id)
            .unwrap();
        fixture.set("reads", "");
        fixture.set("no_credit", "");
        let bin = fixture.bin.to_str().unwrap();
        let check = |who| state.claim_codex_reset(row.clone(), revision, bin, who);
        let reads = || {
            fs::read_to_string(fixture.home.join("reads"))
                .unwrap()
                .lines()
                .count()
        };
        for answer in join_all((0..9).map(|_| check(Unattended))).await {
            assert_eq!(answer.unwrap().status, ClaimResetStatus::NotOffered);
        }
        assert_eq!(reads(), 1);
        let (person, next) = tokio::join!(check(Person), check(Unattended));
        assert_eq!(person.unwrap().status, ClaimResetStatus::NotOffered);
        assert_eq!(next.unwrap().status, ClaimResetStatus::NotOffered);
        assert_eq!(reads(), 3);
        assert_eq!(fixture.consumed(), 0);
        fs::remove_file(fixture.home.join("no_credit")).unwrap();
        for answer in join_all((0..9).map(|_| check(Unattended))).await {
            assert_eq!(answer.unwrap().status, ClaimResetStatus::Restored);
        }
        assert_eq!(fixture.consumed(), 1);
        // One look before the claim and one to confirm it.
        assert_eq!(reads(), 5);
        state.ledger().read().await.verify_invariants().unwrap();
    }

    #[test]
    fn ineligible_rows_never_qualify() {
        let fixture = Fixture::new();
        let now = 1_000;
        let mut row = fixture.account();
        row.usage = Some(vapor_proto::UsageSnapshot {
            observed_at_secs: now,
            weekly: Some(vapor_proto::QuotaWindow {
                used: vapor_proto::BasisPoints(10_000),
                resets_at_secs: Some(now + 3 * 86_400),
                window_secs: 604_800,
            }),
            earned_reset_available: true,
            ..Default::default()
        });
        assert!(super::due(&row, None, now));
        let mut retired = row.clone();
        retired.id = AccountId(format!("codex:managed:{}", "a".repeat(64)));
        retired.config_dir = None;
        let mut ledger = vapor_core::PoolLedger::new();
        ledger.upsert_account(row.clone());
        assert!(ledger.sync_meter_readiness(&row.id, now));
        let limited = ledger.get_account(&row.id).unwrap();
        assert!(super::due(limited, None, now));
        for reason in [
            "Local seat identity unavailable",
            "Duplicate provider seat",
            "Local login unavailable",
        ] {
            let mut other = row.clone();
            other.readiness = AccountReadiness::Limited {
                reason: reason.into(),
                resets_at_secs: None,
            };
            assert!(!super::due(&other, None, now), "{reason}");
            let limited = ledger
                .observe_account_readiness(&row.id, other.readiness)
                .unwrap();
            assert!(!super::due(&limited, None, now), "meter over {reason}");
        }
        let mut signed_out = row.clone();
        signed_out.readiness = AccountReadiness::SignedOut;
        let mut unknown_reset = row.clone();
        unknown_reset
            .usage
            .as_mut()
            .and_then(|usage| usage.weekly.as_mut())
            .unwrap()
            .resets_at_secs = None;
        let mut timed_hold = row.clone();
        timed_hold.readiness =
            vapor_core::ranking::hold_readiness("maintenance".into(), Some(now + 4_000));
        for other in [retired, signed_out, unknown_reset, timed_hold] {
            assert!(!super::due(&other, None, now), "{other:?}");
        }
    }

    // models.md, part 4: a full five-hour limit alone never uses a reset up.
    // [limit.claim]
    #[test]
    fn five_full_hours_alone_use_no_reset_up() {
        let fixture = Fixture::new();
        let now = 1_000;
        let window = |used, hours: u64| vapor_proto::QuotaWindow {
            used: vapor_proto::BasisPoints(used),
            resets_at_secs: Some(now + hours * 3_600 * 4 / 5),
            window_secs: hours * 3_600,
        };
        let mut row = fixture.account();
        let mut claims = |five_hour, weekly| {
            row.usage = Some(vapor_proto::UsageSnapshot {
                observed_at_secs: now,
                five_hour,
                weekly,
                earned_reset_available: true,
                ..Default::default()
            });
            super::due(&row, None, now)
        };
        assert!(!claims(Some(window(10_000, 5)), None));
        assert!(!claims(Some(window(10_000, 5)), Some(window(3_000, 168))));
        assert!(claims(Some(window(10_000, 5)), Some(window(10_000, 168))));
        // A plan that has one limit for the month shows it in the place of the five hours.
        assert!(claims(Some(window(10_000, 720)), None));
    }

    #[test]
    fn opt_out_values() {
        for on in [
            None,
            Some(""),
            Some("1"),
            Some("true"),
            Some("on"),
            Some("yes"),
        ] {
            assert!(super::enabled(on), "{on:?}");
        }
        for off in [Some("0"), Some("false"), Some("off"), Some("no")] {
            assert!(!super::enabled(off), "{off:?}");
        }
    }
}
