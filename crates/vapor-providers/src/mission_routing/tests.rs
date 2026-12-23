// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;
use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

const NOW: u64 = 1_000;

struct Installation(PathBuf);
impl Drop for Installation {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Installation {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("vapor-catalog-{:032x}", rand::random::<u128>()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn script(&self, name: &str, src: &str) -> PathBuf {
        let p = self.0.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        vapor_test_support::write_executable(&p, src, 0o700);
        p
    }
    fn account(&self, kind: ProviderKind) -> AccountRecord {
        let dir = self.0.join(match kind {
            ProviderKind::Claude => "claude-profile",
            ProviderKind::Codex => "codex-profile",
            ProviderKind::Antigravity => ".gemini/antigravity-cli",
        });
        fs::create_dir_all(&dir).unwrap();
        AccountRecord {
            facets: BTreeMap::new(),
            id: AccountId(kind.as_str().into()),
            label: kind.as_str().into(),
            provider: kind,
            host_id: None,
            pinned_host: None,
            config_dir: Some(dir.to_string_lossy().into_owned()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }
}

/// What these logins offer at a time, with the programs of this installation.
fn offered(
    env: &Installation,
    accounts: &[AccountRecord],
    check: SummaryCheck,
    family: ModelFamily,
    now: u64,
) -> Result<Vec<ModelRoute>, String> {
    let find = |name: &str| Some(env.0.join(name));
    routes_at(&env.0, accounts, check, family, now, find)
}

fn install_claude(env: &Installation) {
    env.script("claude",r#"#!/bin/sh
case "$1" in
auth) printf '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","configDirectory":"%s","orgId":"test-org","email":"fixture@example.test"}\n' "$CLAUDE_CONFIG_DIR";;
*) read -r msg
   case "$msg" in *vapor-models*) printf '%s\n' '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"sonnet","resolvedModel":"claude-sonnet-13-7[1m]","supportedEffortLevels":["low","max"]},{"value":"opus","resolvedModel":"claude-opus-21","supportedEffortLevels":["max","low"]}]}}}';; *) exit 1;; esac;;
esac
"#);
}

fn window(used: BasisPoints, resets_at_secs: Option<u64>) -> QuotaWindow {
    QuotaWindow {
        used,
        resets_at_secs,
        window_secs: 7 * 86400,
    }
}

fn group(name: &str, models: &[&str], weekly: QuotaWindow) -> QuotaGroup {
    QuotaGroup {
        name: name.into(),
        models: models.iter().map(|model| (*model).into()).collect(),
        five_hour: None,
        weekly: Some(weekly),
    }
}

#[test]
fn a_models_own_limit_skips_it_on_that_login_only() {
    use ModelFamily::{Opus, Sonnet};
    let env = Installation::new();
    install_claude(&env);
    let mut limited = env.account(ProviderKind::Claude);
    let mut other = limited.clone();
    let other_dir = env.0.join("other-profile");
    fs::create_dir(&other_dir).unwrap();
    other.config_dir = Some(other_dir.to_string_lossy().into_owned());
    other.id = AccountId("other".into());
    let reset = window(BasisPoints::FULL, Some(NOW + 3600));
    limited.usage = Some(UsageSnapshot {
        observed_at_secs: NOW,
        groups: vec![group("sonnet", &["sonnet"], reset)],
        ..Default::default()
    });
    let logins = |family, now| {
        let accounts = [limited.clone(), other.clone()];
        let routes = offered(&env, &accounts, SummaryCheck::Preview, family, now).unwrap();
        let mut ids: Vec<_> = routes.into_iter().map(|r| r.account_id).collect();
        ids.sort();
        ids
    };
    let both = [limited.id.clone(), other.id.clone()];
    assert_eq!(logins(Sonnet, NOW), both[1..]);
    assert_eq!(logins(Opus, NOW), both);
    assert_eq!(logins(Sonnet, NOW + 3600), both);
}

#[test]
fn a_login_at_its_limit_is_skipped_until_the_reset() {
    let env = Installation::new();
    install_claude(&env);
    let mut account = env.account(ProviderKind::Claude);
    let reset = Some(window(BasisPoints::FULL, Some(NOW + 3600)));
    // Without a time, a full meter counts while the reading is fresh.
    let undated = Some(window(BasisPoints::FULL, None));
    for (five_hour, weekly) in [(reset.clone(), None), (None, reset), (None, undated)] {
        account.usage = Some(UsageSnapshot {
            observed_at_secs: NOW,
            five_hour,
            weekly,
            ..Default::default()
        });
        let accounts = std::slice::from_ref(&account);
        let count = [NOW, NOW + 3600].map(|now| {
            let check = SummaryCheck::Preview;
            let routes = offered(&env, accounts, check, ModelFamily::Sonnet, now);
            routes.unwrap().len()
        });
        assert_eq!(count, [0, 1]);
    }
}

#[test]
fn a_gemini_model_waits_for_geminis_quota_and_not_for_another_groups() {
    let env = Installation::new();
    env.script("agy", OLD);
    let mut account = env.account(ProviderKind::Antigravity);
    let full = |secs| window(BasisPoints::FULL, Some(NOW + secs));
    let free = window(BasisPoints(0), Some(NOW + 3600));
    for (gemini, other, expected) in [
        (full(3600), full(60), [0, 0, 1]),
        (full(3600), free.clone(), [0, 0, 1]),
        (free, full(3600), [1, 1, 1]),
    ] {
        account.usage = Some(UsageSnapshot {
            observed_at_secs: NOW,
            groups: vec![group("Gemini Models", &[], gemini), group("3p", &[], other)],
            ..Default::default()
        });
        let accounts = std::slice::from_ref(&account);
        let count = [NOW, NOW + 60, NOW + 3600].map(|now| {
            let check = SummaryCheck::Preview;
            let routes = offered(&env, accounts, check, ModelFamily::Hydrogen, now);
            routes.unwrap().len()
        });
        assert_eq!(count, expected);
    }
}

#[test]
fn a_login_that_cannot_work_now_is_not_asked() {
    use vapor_core::ranking::{LIMIT_SEEN, hold_readiness};
    let env = Installation::new();
    let (check, family) = (SummaryCheck::Confirm, ModelFamily::Terra);
    let ask = |account: &AccountRecord| {
        let accounts = std::slice::from_ref(account);
        routes_at(&env.0, accounts, check, family, NOW, |_| None)
    };
    let ready = env.account(ProviderKind::Codex);
    assert_eq!(ask(&ready), Err("codex is not installed".into()));
    let skipped = |change: &dyn Fn(&mut AccountRecord)| {
        let mut account = ready.clone();
        change(&mut account);
        assert_eq!(ask(&account), Ok(Vec::new()), "{account:?}");
    };
    for state in [
        AccountReadiness::SignedOut,
        hold_readiness("manual".into(), None),
        hold_readiness("temporary".into(), Some(u64::MAX)),
        AccountReadiness::Limited {
            reason: LIMIT_SEEN.into(),
            resets_at_secs: Some(u64::MAX),
        },
    ] {
        skipped(&|account| account.readiness = state.clone());
    }
    skipped(&|account| {
        account.pinned_host = Some(vapor_proto::HostId("another-test-host".into()));
    });
    for state in ["parked", "switching", "invalid"] {
        skipped(&|account| {
            let slot = serde_json::json!({"state": state});
            account
                .facets
                .insert(vapor_proto::EXCLUSIVE_SLOT_FACET.into(), slot);
        });
    }
    let other_client = env.account(ProviderKind::Claude);
    assert_eq!(ask(&other_client), Ok(Vec::new()));
}

#[test]
fn missing_effort_or_unrelated_alias_is_ineligible() {
    let value = serde_json::json!({"response":{"response":{"models":[
        {"value":"opus","resolvedModel":"claude-haiku-12","supportedEffortLevels":["max"]},
        {"value":"fable","resolvedModel":"claude-fable-11"}]}}});
    assert!(claude_offers(&value).is_empty());
    assert!(
        codex_offers(&[serde_json::json!({"model":"gpt-9-astra","supportedReasoningEfforts":[]})])
            .is_empty()
    );
    assert!(agy_offers("gemini-pro-orchestrator-neon\tNeon").is_empty());
}

#[test]
fn refresh_uses_native_updater_once_and_leaves_external_tools_alone() {
    let env = Installation::new();
    let cmd = env.script(
        ".local/share/claude/versions/9.1",
        r#"#!/bin/sh
case "$1" in
    --version) echo "9.1";;
    update) echo update >> updates;;
    *) exit 2;;
esac
"#,
    );
    refresh(&env.0, &cmd, ProviderKind::Claude).unwrap();
    refresh(&env.0, &cmd, ProviderKind::Claude).unwrap();
    assert_eq!(
        fs::read_to_string(env.0.join("updates")).unwrap(),
        "update\n"
    );
    let external = env.script("other/claude", "#!/bin/sh\nexit 11\n");
    refresh(&env.0, &external, ProviderKind::Claude).unwrap();
}

#[test]
fn failed_native_update_is_never_reported_as_current() {
    let env = Installation::new();
    let cmd = env.script(".local/share/claude/versions/9.1",
        "#!/bin/sh\ncase \"$1\" in update) echo attempted >> updates; exit 1;; *) echo 9.1;; esac\n");
    assert!(refresh(&env.0, &cmd, ProviderKind::Claude).is_err());
    assert!(refresh(&env.0, &cmd, ProviderKind::Claude).is_err());
    assert_eq!(
        fs::read_to_string(env.0.join("updates")).unwrap(),
        "attempted\n"
    );
}

proptest! {
    #[test]
    fn capability_parser_does_not_execute_unrecognized_text(bytes in proptest::collection::vec(any::<u8>(),0..600)){
        let data=String::from_utf8_lossy(&bytes);
        for offer in agy_offers(&data) {
            prop_assert!(offer.model.is_ascii());
            prop_assert_eq!(offer.efforts.len(), 1);
        }
    }
}

fn hydrogen(env: &Installation) -> Result<Vec<ModelRoute>, String> {
    let accounts = [env.account(ProviderKind::Antigravity)];
    let check = SummaryCheck::Preview;
    offered(env, &accounts, check, ModelFamily::Hydrogen, NOW)
}

const OLD: &str = "#!/bin/sh\nprintf 'gemini-9-hydrogen-high\\tHydrogen\\n'\n";
const NEW: &str = "#!/bin/sh\nprintf 'gemini-10-hydrogen-max\\tHydrogen\\n'\n";

#[test]
fn discovery_retries_an_atomic_upgrade_and_discards_the_old_answer() {
    let env = Installation::new();
    env.script("replacement", NEW);
    env.script(
        "agy",
        &OLD.replace("printf", "/bin/mv ./replacement \"$0\" || exit 2\nprintf"),
    );
    let routes = hydrogen(&env).unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].model, "gemini-10-hydrogen-max");
}

#[test]
fn repeated_installs_and_profile_replacement_cannot_supply_a_route() {
    let env = Installation::new();
    let swap = |file: &str| {
        OLD.replace(
            "printf",
            &format!("/bin/mv ./{file} \"$0\" || exit 2\nprintf"),
        )
    };
    env.script("agy", &swap("next"));
    env.script("next", &swap("last"));
    env.script("last", NEW);
    assert!(hydrogen(&env).is_err());
    assert_eq!(hydrogen(&env).unwrap()[0].model, "gemini-10-hydrogen-max");
    env.script(
        "agy",
        &OLD.replace(
            "printf",
            "/bin/mv .gemini other && /bin/mkdir -p .gemini/antigravity-cli || exit 2\nprintf",
        ),
    );
    assert!(hydrogen(&env).is_err());
}

#[test]
fn replacing_a_program_invalidates_the_preview_and_the_unstarted_route() {
    let env = Installation::new();
    let bin = env.script("agy", OLD);
    let route = hydrogen(&env).unwrap().remove(0);
    let mtime = bin.metadata().unwrap().modified().unwrap();
    let replacement = env.script("replacement", &OLD.replace("9-hydrogen", "8-hydrogen"));
    File::open(&replacement)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    fs::rename(replacement, bin).unwrap();
    let a = env.account(ProviderKind::Antigravity);
    let mut spec = adapter_for(a.provider)
        .build_spawn_spec(&a, ".", None, &[])
        .unwrap();
    assert!(route.bind_spawn(&mut spec).is_err());
    assert_eq!(hydrogen(&env).unwrap()[0].model, "gemini-8-hydrogen-high");
}

#[test]
fn codex_is_asked_for_every_page_of_its_list() {
    let env = Installation::new();
    // It starts like the offline server that the tests of the summaries use.
    let server = include_str!("../digest/codex/fixture.sh");
    let start = server.split("receive thread/start").next().unwrap();
    let list = r#"
account() {
    receive account/read
    send '{"id":'"$1"',"result":{"account":{"type":"chatgpt","accountId":"expected"}}}'
}
page() {
    receive model/list
    send '{"id":'"$1"',"result":{"data":[{"model":"'"$2"'","supportedReasoningEfforts":[{"reasoningEffort":"low"}]}],"nextCursor":'"$3"'}}'
}
account 3
page 4 gpt-6.1-terra '"second"'
page 5 gpt-6.2-terra null
case "$packet" in *'"cursor":"second"'*) ;; *) exit 85 ;; esac
account 6
"#;
    env.script("codex", &format!("{start}{list}"));
    let accounts = [env.account(ProviderKind::Codex)];
    let check = SummaryCheck::Confirm;
    let routes = offered(&env, &accounts, check, ModelFamily::Terra, NOW).unwrap();
    let models: Vec<_> = routes.iter().map(|route| route.model.as_str()).collect();
    assert_eq!(models, ["gpt-6.2-terra", "gpt-6.1-terra"]);
    assert_eq!(routes[0].summary_efforts().collect::<Vec<_>>(), ["low"]);
}

#[test]
fn malformed_visibility_or_native_id_cannot_promote_an_unusable_codex_row() {
    let effort = serde_json::json!([{"reasoningEffort":"high"}]);
    let rows = [
        serde_json::json!({"id":"gpt-9-astra","supportedReasoningEfforts":effort}),
        serde_json::json!({"model":"gpt-11-astra","hidden":false,"supportedReasoningEfforts":effort}),
        serde_json::json!({"model":"gpt-12-astra","hidden":true,"supportedReasoningEfforts":effort}),
        serde_json::json!({"model":"gpt-13-astra","hidden":"false","supportedReasoningEfforts":effort}),
        serde_json::json!({"model":"gpt-14-astra","hidden":null,"supportedReasoningEfforts":effort}),
        serde_json::json!({"model":null,"id":"gpt-15-astra","supportedReasoningEfforts":effort}),
    ];
    assert_eq!(
        codex_offers(&rows)
            .iter()
            .map(|o| o.model.as_str())
            .collect::<Vec<_>>(),
        ["gpt-9-astra", "gpt-11-astra"]
    );
}

#[test]
fn forecast_ids_preserve_exact_versions_and_strip_only_native_google_effort() {
    use ProviderKind::*;
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        let id = format!("gemini-4-carbon-{effort}");
        assert_eq!(forecast_model(Antigravity, &id), Some("gemini-4-carbon"));
    }
    assert_eq!(
        forecast_model(Antigravity, "gemini-4-neon-xhigh"),
        Some("gemini-4-neon")
    );
    assert_eq!(
        forecast_model(Antigravity, "gemini-99-neon"),
        Some("gemini-99-neon")
    );
    assert_eq!(
        forecast_model(Codex, "gpt-6.2-astra"),
        Some("gpt-6.2-astra")
    );
    assert_eq!(
        forecast_model(Claude, "claude-fable-6-1"),
        Some("claude-fable-6-1")
    );
    for id in [
        "gemini-4-carbon-preview",
        "gemini-4-carbon-ultra",
        "gemini-4-neon-low-low",
        "gpt-6.2-astra",
        "gemini-4-unknown-high",
    ] {
        assert_eq!(forecast_model(Antigravity, id), None);
    }
    assert_eq!(forecast_model(Codex, "gpt-6.2-astra-high"), None);
}

#[test]
fn picker_reuses_one_probe_but_saving_and_launching_recheck_all_sonnet_releases() {
    let env = Installation::new();
    let account = env.account(ProviderKind::Claude);
    let profile = Path::new(account.config_dir.as_deref().unwrap());
    env.script("claude", r#"#!/bin/sh
case "$1" in
auth) printf '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","configDirectory":"%s","orgId":"test-org","email":"fixture@example.test","subscriptionType":"max","planTier":"max_20x"}\n' "$CLAUDE_CONFIG_DIR";;
*) read -r msg
   printf 'x' >> "$CLAUDE_CONFIG_DIR/checks"
   if test -f "$CLAUDE_CONFIG_DIR/withdrawn"; then
       printf '%s\n' '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[]}}}'
   else
       printf '%s\n' '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"sonnet","resolvedModel":"claude-sonnet-4-5","supportedEffortLevels":["low","high"]},{"value":"sonnet","resolvedModel":"claude-sonnet-4-6","supportedEffortLevels":["medium"]}]}}}'
   fi;;
esac
"#);
    let discover = |check| {
        let accounts = std::slice::from_ref(&account);
        offered(&env, accounts, check, ModelFamily::Sonnet, NOW).unwrap()
    };
    for _ in 0..2 {
        let models = discover(SummaryCheck::Preview);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model, "claude-sonnet-4-6");
        assert_eq!(models[0].summary_efforts().collect::<Vec<_>>(), ["medium"]);
        assert_eq!(
            models[1].summary_efforts().collect::<Vec<_>>(),
            ["low", "high"]
        );
    }
    assert_eq!(fs::read(profile.join("checks")).unwrap(), b"x");
    let subject = r#"["test-org","fixture@example.test"]"#;
    let key = trail::account_key(ProviderKind::Claude, subject);
    let preview = discover(SummaryCheck::Preview);
    assert!(!preview[0].matches_meter(&key, Some("max_20x")));
    let confirmed = discover(SummaryCheck::Confirm);
    assert_eq!(confirmed.len(), 2);
    let route = &confirmed[0];
    assert!(route.matches_meter(&key, Some("max_20x")));
    assert!(!route.matches_meter(&key, Some("max_5x")));
    assert!(!route.matches_meter("other", Some("max_20x")));
    assert!(!route.matches_meter(&key, None));
    fs::write(profile.join("withdrawn"), []).unwrap();
    assert!(discover(SummaryCheck::Confirm).is_empty());
    assert_eq!(fs::read(profile.join("checks")).unwrap(), b"xxx");
}

#[test]
fn a_release_has_the_efforts_that_its_client_lists_least_first() {
    let catalog = serde_json::json!({"response":{"response":{"models":[
        {"value":"sonnet", "resolvedModel":"claude-sonnet-4-6[1m]",
         "supportedEffortLevels":["max","unknown","low","low"]},
        {"value":"sonnet", "resolvedModel":"claude-sonnet-4-5",
         "supportedEffortLevels":["medium"]},
        {"value":"sonnet", "resolvedModel":"claude-opus-4-6",
         "supportedEffortLevels":["high"]}
    ]}}});
    let offers = claude_offers(&catalog);
    assert_eq!(offers.len(), 2);
    assert_eq!(offers[0].efforts, ["low", "max"]);
    assert_eq!(offers[1].efforts, ["medium"]);
    let codex = codex_offers(&[serde_json::json!({
        "model":"gpt-6.3-astra",
        "supportedReasoningEfforts":[
            {"reasoningEffort":"ultra"},{"reasoningEffort":"none"},{"reasoningEffort":"low"}]
    })]);
    assert_eq!(codex[0].efforts, ["low", "ultra"]);
}

#[test]
fn only_the_options_that_vapor_adds_are_metered() {
    use ProviderKind::*;
    let metered = |kind, options: &str| metered_options(kind, options.split(' '));
    assert!(metered(Claude, "--model claude-fable-13-7 --effort max"));
    let codex = "--model gpt-12.11-astra -c";
    let effort = format!(r#"{codex} model_reasoning_effort="ultra""#);
    assert!(metered(Codex, &effort));
    let policy = format!(r#"{codex} approval_policy="never""#);
    assert!(!metered(Codex, &policy));
    for other in [
        "--model claude-fable-13-7 --effort max --dangerously-skip-permissions",
        "--model another-model --effort max",
        "--model claude-fable-13-7 --effort none",
        "--model gpt-12.11-astra --effort max",
    ] {
        assert!(!metered(Claude, other), "{other}");
    }
}
