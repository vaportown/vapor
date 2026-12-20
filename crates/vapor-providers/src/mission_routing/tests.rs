// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;

mod quota;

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

fn install_claude(env: &Installation) {
    env.script("claude",r#"#!/bin/sh
case "$1" in
auth) printf '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","configDirectory":"%s","orgId":"test-org","email":"fixture@example.test"}\n' "$CLAUDE_CONFIG_DIR";;
*) read -r msg
   case "$msg" in *vapor-models*) printf '%s\n' '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"fable","resolvedModel":"claude-fable-13-7[1m]","supportedEffortLevels":["low","max"]},{"value":"opus","resolvedModel":"claude-opus-21","supportedEffortLevels":["max","low"]}]}}}';; *) exit 1;; esac;;
esac
"#);
}

#[test]
fn model_limit_skips_only_the_exhausted_family_on_its_account() {
    use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};

    let env = Installation::new();
    install_claude(&env);
    let mut limited = env.account(ProviderKind::Claude);
    let mut other = limited.clone();
    let other_dir = env.0.join("other-profile");
    fs::create_dir(&other_dir).unwrap();
    other.config_dir = Some(other_dir.to_string_lossy().into_owned());
    other.id = AccountId("other".into());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    limited.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        groups: vec![QuotaGroup {
            name: "fable".into(),
            models: vec!["fable".into()],
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(now + 3600),
                window_secs: 7 * 86400,
            }),
        }],
        ..Default::default()
    });
    let choices = |limited: &AccountRecord| {
        resolve_using(
            &env.0,
            &env.0,
            WorkClass::Taste,
            &[limited.clone(), other.clone()],
            Discovery::Preview,
            None,
            |name| Some(env.0.join(name)),
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.family, r.account_id))
        .collect::<Vec<_>>()
    };
    use ModelFamily::{Fable, Opus};
    assert_eq!(
        choices(&limited),
        [
            (Fable, other.id.clone()),
            (Opus, limited.id.clone()),
            (Opus, other.id.clone()),
        ]
    );

    let preview = preview_using(
        &env.0,
        &env.0,
        WorkClass::Taste,
        std::slice::from_ref(&limited),
        None,
        |name| Some(env.0.join(name)),
    )
    .unwrap();
    assert_eq!(preview.routes.len(), 1);
    assert_eq!(preview.routes[0].family, Opus);
    assert_eq!(preview.waiting.len(), 1);
    assert_eq!(preview.waiting[0].family, Fable);
    assert_eq!(preview.waiting[0].retry_at_secs, Some(now + 3600));
    let mut both = limited.clone();
    both.usage.as_mut().unwrap().weekly = Some(QuotaWindow {
        used: BasisPoints::FULL,
        resets_at_secs: Some(now + 600),
        window_secs: 7 * 86400,
    });
    let preview = preview_using(
        &env.0,
        &env.0,
        WorkClass::Taste,
        std::slice::from_ref(&both),
        None,
        |name| Some(env.0.join(name)),
    )
    .unwrap();
    assert!(preview.routes.is_empty());
    assert_eq!(
        preview
            .waiting
            .iter()
            .map(|r| (r.family, r.retry_at_secs))
            .collect::<Vec<_>>(),
        [(Fable, Some(now + 3600)), (Opus, Some(now + 600))],
    );
    both.usage.as_mut().unwrap().groups[0]
        .weekly
        .as_mut()
        .unwrap()
        .resets_at_secs = None;
    let preview = preview_using(&env.0, &env.0, WorkClass::Taste, &[both], None, |name| {
        Some(env.0.join(name))
    })
    .unwrap();
    assert_eq!(preview.waiting[0].family, Fable);
    assert_eq!(preview.waiting[0].retry_at_secs, None);
    assert_eq!(preview.waiting[1].retry_at_secs, Some(now + 600));
    limited.usage.as_mut().unwrap().groups[0].models.clear();
    assert!(claude_usage::model_limit(&limited, None, now));
    assert_eq!(choices(&limited)[0], (Fable, limited.id));
}

#[test]
fn account_limit_excludes_both_claude_families_until_reset() {
    use vapor_proto::{BasisPoints, QuotaWindow, UsageSnapshot};
    let env = Installation::new();
    install_claude(&env);
    let mut account = env.account(ProviderKind::Claude);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let window = QuotaWindow {
        used: BasisPoints::FULL,
        resets_at_secs: Some(now + 3600),
        window_secs: 5 * 3600,
    };
    account.usage = Some(UsageSnapshot {
        observed_at_secs: now,
        five_hour: Some(window),
        ..Default::default()
    });
    let routes = |account| {
        resolve_using(
            &env.0,
            &env.0,
            WorkClass::Taste,
            &[account],
            Discovery::Preview,
            None,
            |name| Some(env.0.join(name)),
        )
        .unwrap()
    };
    assert!(routes(account.clone()).is_empty());
    let usage = account.usage.as_mut().unwrap();
    usage.weekly = usage.five_hour.take();
    assert!(routes(account.clone()).is_empty());
    account
        .usage
        .as_mut()
        .unwrap()
        .weekly
        .as_mut()
        .unwrap()
        .resets_at_secs = None;
    let preview = preview_using(
        &env.0,
        &env.0,
        WorkClass::Taste,
        std::slice::from_ref(&account),
        None,
        |name| Some(env.0.join(name)),
    )
    .unwrap();
    assert!(preview.routes.is_empty());
    assert_eq!(preview.waiting.len(), 2);
    assert!(preview.waiting.iter().all(|r| r.retry_at_secs.is_none()));
    account
        .usage
        .as_mut()
        .unwrap()
        .weekly
        .as_mut()
        .unwrap()
        .resets_at_secs = Some(now);
    assert_eq!(routes(account).len(), 2);
}

// spec[verify routing.explain.output]
#[test]
fn preview_does_not_query_unrelated_or_unavailable_logins() {
    use vapor_core::ranking::{LIMIT_SEEN, METER_LIMIT, hold_readiness};
    let env = Installation::new();
    let mut account = env.account(ProviderKind::Codex);
    let skip = |account: &AccountRecord| {
        let result = preview_using(
            &env.0,
            &env.0,
            WorkClass::Complex,
            std::slice::from_ref(account),
            None,
            |_| panic!("ineligible account reached discovery"),
        )
        .unwrap();
        assert!(result.waiting.is_empty());
        assert!(result.routes.is_empty());
    };
    let limited = |reason: &str, at| AccountReadiness::Limited {
        reason: reason.into(),
        resets_at_secs: Some(at),
    };
    for state in [
        AccountReadiness::SignedOut,
        hold_readiness("manual".into(), None),
        hold_readiness("temporary".into(), Some(u64::MAX)),
        limited(LIMIT_SEEN, 1),
        limited("Checking login", u64::MAX),
    ] {
        account.readiness = state;
        skip(&account);
    }
    account.readiness = limited(METER_LIMIT, u64::MAX);
    account.pinned_host = Some(vapor_proto::HostId("another-test-host".into()));
    skip(&account);
    account.pinned_host = None;
    for state in ["parked", "switching", "invalid"] {
        account.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state": state}),
        );
        skip(&account);
    }
}

#[test]
fn preview_rechecks_the_login_under_a_session_limit_before_reading_the_cache() {
    let env = Installation::new();
    install_claude(&env);
    let account = env.account(ProviderKind::Claude);
    let id = account.id.clone();
    let preview = |account: AccountRecord| {
        preview_using(&env.0, &env.0, WorkClass::Taste, &[account], None, |name| {
            Some(env.0.join(name))
        })
        .unwrap()
    };
    assert_eq!(preview(account.clone()).routes.len(), 2);
    let mut ledger = vapor_core::PoolLedger::new();
    ledger.upsert_account(account);
    let cooled = ledger.note_account_limit(&id, u64::MAX, 1).unwrap();
    assert_eq!(preview(cooled).waiting.len(), 2);
    let signed_out = ledger
        .observe_account_readiness(&id, AccountReadiness::SignedOut)
        .unwrap();
    assert!(matches!(
        signed_out.readiness,
        AccountReadiness::Limited { .. }
    ));
    let result = preview(signed_out);
    assert!(result.routes.is_empty() && result.waiting.is_empty());
}

#[test]
fn gemini_routes_wait_for_gemini_quota_even_when_another_group_resets_first() {
    use vapor_proto::{BasisPoints, QuotaGroup, QuotaWindow, UsageSnapshot};
    let env = Installation::new();
    env.script("agy", OLD_NEON);
    let mut account = env.account(ProviderKind::Antigravity);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let group = |name: &str, used, resets_at_secs| QuotaGroup {
        name: name.into(),
        models: Vec::new(),
        five_hour: None,
        weekly: Some(QuotaWindow {
            used: BasisPoints(used),
            resets_at_secs,
            window_secs: 604800,
        }),
    };
    for (gemini, other, reset) in [
        (10000, 10000, Some(now + 3600)),
        (10000, 0, Some(now + 3600)),
        (10000, 10000, None),
        (0, 10000, Some(now + 3600)),
    ] {
        account.usage = Some(UsageSnapshot {
            observed_at_secs: now,
            groups: vec![
                group("Gemini Models", gemini, reset),
                group("3p", other, Some(now + 60)),
            ],
            ..Default::default()
        });
        let accounts = std::slice::from_ref(&account);
        let find = |name: &str| Some(env.0.join(name));
        let preview =
            preview_using(&env.0, &env.0, WorkClass::Taste, accounts, None, find).unwrap();
        assert_eq!(preview.routes.len(), usize::from(gemini == 0));
        assert_eq!(preview.waiting.len(), usize::from(gemini > 0));
        if gemini > 0 {
            assert_eq!(preview.waiting[0].retry_at_secs, reset);
        }
        let admitted = resolve_using(
            &env.0,
            &env.0,
            WorkClass::Taste,
            accounts,
            Discovery::Admission,
            None,
            find,
        )
        .unwrap();
        assert_eq!(admitted.len(), preview.routes.len());
    }
}

#[test]
fn ready_catalogs_have_first_use_of_the_worker_queue_and_job_budget() {
    let env = Installation::new();
    env.script("agy", OLD_NEON);
    let mut limited = env.account(ProviderKind::Claude);
    limited.readiness = AccountReadiness::Limited {
        reason: vapor_core::ranking::LIMIT_SEEN.into(),
        resets_at_secs: Some(u64::MAX),
    };
    let mut accounts = (0..256)
        .map(|i| {
            let mut row = limited.clone();
            row.id = AccountId(format!("a-{i}"));
            row
        })
        .collect::<Vec<_>>();
    let mut ready = env.account(ProviderKind::Antigravity);
    ready.id = AccountId("z".into());
    accounts.push(ready);
    let order = std::cell::RefCell::new(Vec::new());
    let preview = preview_using(&env.0, &env.0, WorkClass::Taste, &accounts, None, |name| {
        order.borrow_mut().push(name.to_owned());
        // Only the eligible client exists. Other paths fail inspection without spawning.
        Some(env.0.join(name))
    })
    .unwrap();
    assert_eq!(order.borrow()[0], "agy");
    assert_eq!(preview.routes.len(), 1);
    assert_eq!(preview.routes[0].family, ModelFamily::Neon);
}

#[test]
fn native_cli_catalogs_choose_releases_effort_and_launch_arguments() {
    let env = Installation::new();
    install_claude(&env);
    env.script("codex",r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    m=json.loads(line)
    if "id" not in m: continue
    if m["method"]=="initialize": reply={}
    elif m["method"]=="account/read": reply={"account":{"type":"chatgpt","email":"fixture@example.test","accountId":"example"}}
    elif m["method"]=="model/list":
        rows= ["gpt-12.9-astra","gpt-13.1-sol"] if m["params"]["cursor"] is None else ["gpt-12.11-astra", "gpt-13-astra-mini"]
        reply={"data":[{"model":x,"supportedReasoningEfforts":[{"reasoningEffort":"ultra"},{"reasoningEffort":"medium"}]} for x in rows],"nextCursor":"second" if m["params"]["cursor"] is None else None}
    else: sys.exit(1)
    print(json.dumps({"id":m["id"],"result":reply}),flush=True)
"#);
    env.script("agy",r#"#!/bin/sh
printf 'gemini-9-carbon-high\tGemini Carbon\ngemini-9-neon-low\tNeon\ngemini-9-neon-xhigh\tNeon\ngemini-10-hydrogen-max\tHydrogen\n'
"#);
    let accounts = [
        ProviderKind::Antigravity,
        ProviderKind::Codex,
        ProviderKind::Claude,
    ]
    .map(|kind| env.account(kind));
    let routes = |class| {
        resolve_using(
            &env.0,
            &env.0,
            class,
            &accounts,
            Discovery::Preview,
            None,
            |name| Some(env.0.join(name)),
        )
        .unwrap()
    };
    let chosen = routes(WorkClass::Taste);
    use ModelFamily::*;
    assert_eq!(
        chosen.iter().map(|r| r.family).collect::<Vec<_>>(),
        [Fable, Opus, Astra, Carbon, Sol, Neon]
    );
    assert_eq!(chosen[0].model, "claude-fable-13-7");
    assert_eq!(chosen[2].model, "gpt-12.11-astra");
    assert_eq!(chosen[5].model, "gemini-9-neon-xhigh");
    assert_eq!(chosen[3].effort, "high");
    assert_eq!(chosen[2].effort, "ultra");
    assert_eq!(routes(WorkClass::Complex)[0].family, Astra);
    // spec[verify routing.explain.output] A limit leaves the offered model visible
    // to the person and out of the list that a session can select.
    let mut capped = accounts.clone();
    let until = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    capped[1].readiness = AccountReadiness::Limited {
        resets_at_secs: Some(until),
        reason: vapor_core::ranking::LIMIT_SEEN.into(),
    };
    let preview = preview_using(&env.0, &env.0, WorkClass::Complex, &capped, None, |name| {
        Some(env.0.join(name))
    })
    .unwrap();
    assert_eq!(preview.routes.len(), 4);
    assert!(
        preview
            .routes
            .iter()
            .all(|r| r.provider != ProviderKind::Codex)
    );
    assert_eq!(preview.waiting.len(), 2);
    let first = &preview.waiting[0];
    assert_eq!(first.family, Astra);
    assert_eq!(first.account_id, capped[1].id);
    assert_eq!(first.model, "gpt-12.11-astra");
    assert_eq!(first.effort, "ultra");
    assert_eq!(first.retry_at_secs, Some(until));
    assert_eq!(
        routes(WorkClass::Routine)
            .iter()
            .map(|r| r.family)
            .collect::<Vec<_>>(),
        [Opus, Neon, Sol]
    );
    for route in &chosen {
        let acct = accounts.iter().find(|a| a.id == route.account_id).unwrap();
        let args = adapter_for(route.provider)
            .build_spawn_spec(acct, ".", Some(&route.model), &route.extra_args())
            .unwrap()
            .argv;
        assert_eq!(args[0..2], ["--model", &route.model]);
        if route.provider != ProviderKind::Antigravity {
            assert!(metered_options(
                route.provider,
                args.iter().map(String::as_str)
            ));
        }
        assert!(!args.iter().any(|a| a.contains("skip-permissions")
            || a.contains("approval_policy")
            || a.contains("skipAutoPermissionPrompt")));
    }
    let updated = MissionRoutingPreferences {
        taste: vec![Neon, Opus],
        ..Default::default()
    };
    save_preferences(&env.0, &updated).unwrap();
    assert_eq!(routes(WorkClass::Taste)[0].family, Neon);
    fs::write(preference_path(&env.0), b"{ bad preferences").unwrap();
    assert!(
        resolve_using(
            &env.0,
            &env.0,
            WorkClass::Complex,
            &accounts,
            Discovery::Preview,
            None,
            |_| panic!("invalid policy must fail before probing")
        )
        .is_err()
    );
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
            prop_assert!(EFFORTS.contains(&offer.effort));
        }
    }
}

fn neon_routes(env: &Installation) -> Result<Vec<ModelRoute>, String> {
    resolve_using(
        &env.0,
        &env.0,
        WorkClass::Complex,
        &[env.account(ProviderKind::Antigravity)],
        Discovery::Preview,
        None,
        |name| Some(env.0.join(name)),
    )
}

const OLD_NEON: &str = "#!/bin/sh\nprintf 'gemini-9-neon-high\\tNeon\\n'\n";
const NEW_NEON: &str = "#!/bin/sh\nprintf 'gemini-10-neon-max\\tNeon\\n'\n";

#[test]
fn discovery_retries_an_atomic_upgrade_and_discards_the_old_answer() {
    let env = Installation::new();
    env.script("replacement", NEW_NEON);
    env.script(
        "agy",
        &OLD_NEON.replace("printf", "/bin/mv ./replacement \"$0\" || exit 2\nprintf"),
    );
    let routes = neon_routes(&env).unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].model, "gemini-10-neon-max");
}

#[test]
fn repeated_installs_and_profile_replacement_cannot_supply_a_route() {
    let env = Installation::new();
    let swap = |file: &str| {
        OLD_NEON.replace(
            "printf",
            &format!("/bin/mv ./{file} \"$0\" || exit 2\nprintf"),
        )
    };
    env.script("agy", &swap("next"));
    env.script("next", &swap("last"));
    env.script("last", NEW_NEON);
    assert!(neon_routes(&env).is_err());
    assert_eq!(neon_routes(&env).unwrap()[0].model, "gemini-10-neon-max");
    env.script(
        "agy",
        &OLD_NEON.replace(
            "printf",
            "/bin/mv .gemini other && /bin/mkdir -p .gemini/antigravity-cli || exit 2\nprintf",
        ),
    );
    assert!(neon_routes(&env).is_err());
}

#[test]
fn admission_rechecks_the_subscription_without_running_the_updater() {
    let env = Installation::new();
    let account = env.account(ProviderKind::Antigravity);
    let bin = env.script(
        ".local/bin/agy",
        r#"#!/bin/sh
case "$1" in
models)
    if [ -e changed ]; then
        printf 'gemini-14.10-neon-high\tNeon\ngemini-14.9-neon-max\tNeon\n'
    else
        printf 'gemini-9-neon-high\tNeon\n'
    fi ;;
*) echo "$1" >> unexpected; exit 1 ;;
esac
"#,
    );
    let resolve = |phase| {
        resolve_using(
            &env.0,
            &env.0,
            WorkClass::Complex,
            std::slice::from_ref(&account),
            phase,
            None,
            |_| Some(bin.clone()),
        )
        .unwrap()
        .remove(0)
    };
    let first = resolve(Discovery::Preview);
    fs::write(env.0.join("changed"), "").unwrap();
    assert_eq!(resolve(Discovery::Preview).model, first.model);
    let latest = resolve(Discovery::Admission);
    assert_eq!(latest.model, "gemini-14.10-neon-high");
    assert_eq!(resolve(Discovery::Preview).model, latest.model);
    assert!(!env.0.join("unexpected").exists());
    let saved: ModelRoute = serde_json::from_value(serde_json::to_value(latest).unwrap()).unwrap();
    let mut spec = adapter_for(account.provider)
        .build_spawn_spec(&account, ".", None, &[])
        .unwrap();
    assert!(saved.bind_spawn(&mut spec).is_err());
}

#[test]
fn replacing_a_program_invalidates_the_preview_and_the_unstarted_route() {
    let env = Installation::new();
    let bin = env.script("agy", OLD_NEON);
    let route = neon_routes(&env).unwrap().remove(0);
    let mtime = bin.metadata().unwrap().modified().unwrap();
    let replacement = env.script("replacement", &OLD_NEON.replace("9-neon", "8-neon"));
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
    assert_eq!(neon_routes(&env).unwrap()[0].model, "gemini-8-neon-high");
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

/// The family orders the seeded global definition resolves to choose the same model
/// route (harness, model, and effort) as the preferences file, for every work class.
#[test]
fn model_route_from_the_seeded_definition_matches_the_file_for_every_work_class() {
    use vapor_core::settings::{TodayConfig, class_orders, resolve_global, seed_global};
    let env = Installation::new();
    install_claude(&env);
    env.script(
        "agy",
        "#!/bin/sh\nprintf 'gemini-9-carbon-high\\tGemini Carbon\\ngemini-9-neon-low\\tNeon\\ngemini-9-neon-xhigh\\tNeon\\n'\n",
    );
    let accounts = [ProviderKind::Antigravity, ProviderKind::Claude].map(|kind| env.account(kind));
    fs::create_dir_all(preference_path(&env.0).parent().unwrap()).unwrap();
    // The default orders are compared by the core crate's corpus; this one reorders and
    // drops families in every class.
    let text = r#"{"version":1,"taste":["neon","fable"],"complex":["carbon","opus","neon"],"routine":["opus","carbon"]}"#;
    {
        fs::write(preference_path(&env.0), text).unwrap();
        let file = Some(MissionRoutingPreferences::parse(text.as_bytes()).unwrap());
        let seeded = seed_global(&TodayConfig {
            mission_routing: file.as_ref(),
            ..TodayConfig::default()
        })
        .unwrap();
        let stored: Value = serde_json::from_slice(&seeded.bytes).unwrap();
        let scoped = class_orders(&resolve_global(&stored)).unwrap();
        for class in [WorkClass::Taste, WorkClass::Complex, WorkClass::Routine] {
            let route = |prefs: Option<&MissionRoutingPreferences>| {
                resolve_using(
                    &env.0,
                    &env.0,
                    class,
                    &accounts,
                    Discovery::Preview,
                    prefs,
                    |name| Some(env.0.join(name)),
                )
                .unwrap()
                .into_iter()
                .map(|r| (r.provider, r.model, r.effort))
                .collect::<Vec<_>>()
            };
            let from_file = route(None);
            assert!(!from_file.is_empty(), "{class:?}");
            assert_eq!(route(Some(&scoped)), from_file, "{class:?}");
        }
    }
}

#[test]
fn codex_astra_defaults_to_persistent_while_effort_order_keeps_max_and_ultra_above() {
    assert_eq!(
        highest(
            [
                "low",
                "medium",
                "high",
                "xhigh",
                "persistent",
                "max",
                "ultra"
            ]
            .iter()
        ),
        Some("ultra")
    );
    assert_eq!(
        highest(["low", "medium", "high", "xhigh", "persistent", "max"].iter()),
        Some("max")
    );
    let rows = vec![
        serde_json::json!({
            "model": "gpt-6.3-astra",
            "supportedReasoningEfforts": [
                {"reasoningEffort": "low"},
                {"reasoningEffort": "medium"},
                {"reasoningEffort": "high"},
                {"reasoningEffort": "xhigh"},
                {"reasoningEffort": "persistent"},
                {"reasoningEffort": "max"},
                {"reasoningEffort": "ultra"},
            ]
        }),
        serde_json::json!({
            "model": "gpt-6.2-sol",
            "supportedReasoningEfforts": [
                {"reasoningEffort": "low"},
                {"reasoningEffort": "persistent"},
                {"reasoningEffort": "max"},
            ]
        }),
    ];
    let offers = codex_offers(&rows);
    assert_eq!(offers.len(), 2);
    assert_eq!(offers[0].model, "gpt-6.3-astra");
    assert_eq!(offers[0].effort, "persistent");
    assert_eq!(offers[1].model, "gpt-6.2-sol");
    assert_eq!(offers[1].effort, "max");

    let without_persistent = codex_offers(&[serde_json::json!({
        "model":"gpt-6.3-astra",
        "supportedReasoningEfforts":[{"reasoningEffort":"medium"},{"reasoningEffort":"ultra"}]
    })]);
    assert_eq!(without_persistent[0].effort, "ultra");
}

// spec[verify helper.no-tools+3] spec[verify harness.slot.exclusive-switching]
#[test]
fn summary_probes_skip_a_held_or_switching_slot_even_with_a_ready_account() {
    let env = Installation::new();
    let mut account = env.account(ProviderKind::Claude);
    let prefs = MissionRoutingPreferences::fixed_order(vec![ModelFamily::Sonnet]);
    for state in ["parked", "switching", "invalid"] {
        account.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({"state": state}),
        );
        let _ = resolve_using(
            &env.0,
            &env.0,
            WorkClass::Routine,
            std::slice::from_ref(&account),
            Discovery::Summary,
            Some(&prefs),
            |_| panic!("inactive slot reached a helper probe"),
        );
    }
}

// spec[verify helper.no-step-up]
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
    let prefs = MissionRoutingPreferences::fixed_order(vec![ModelFamily::Sonnet]);
    let discover = |mode| {
        resolve_using(
            &env.0,
            &env.0,
            WorkClass::Routine,
            std::slice::from_ref(&account),
            mode,
            Some(&prefs),
            |name| Some(env.0.join(name)),
        )
        .unwrap()
    };
    for _ in 0..2 {
        let models = discover(Discovery::SummaryPreview);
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
    let preview = discover(Discovery::SummaryPreview);
    assert!(!preview[0].matches_meter(&key, Some("max_20x")));
    let confirmed = discover(Discovery::Summary);
    assert_eq!(confirmed.len(), 2);
    let route = &confirmed[0];
    assert!(route.matches_meter(&key, Some("max_20x")));
    assert!(!route.matches_meter(&key, Some("max_5x")));
    assert!(!route.matches_meter("other", Some("max_20x")));
    assert!(!route.matches_meter(&key, None));
    let wire = serde_json::to_string(route).unwrap();
    assert!(!wire.contains(&key) && !wire.contains("max_20x"));
    let restored: ModelRoute = serde_json::from_str(&wire).unwrap();
    assert!(!restored.matches_meter(&key, Some("max_20x")));
    fs::write(profile.join("withdrawn"), []).unwrap();
    assert!(discover(Discovery::Summary).is_empty());
    assert_eq!(fs::read(profile.join("checks")).unwrap(), b"xxx");
}

// spec[verify helper.small-tier+2] spec[verify helper.no-step-up]
#[test]
fn sonnet_options_are_the_advertised_efforts_for_the_selected_release() {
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
    assert_eq!(offers[0].effort, "max");
    assert_eq!(offers[0].efforts, ["low", "max"]);
    assert_eq!(offers[1].efforts, ["medium"]);
}

// spec[verify routing.config.conditional-write+2]
#[test]
fn routing_save_releases_the_lock_while_an_inherited_copy_is_open() {
    let home = Installation::new();
    let path = preference_path(&home.0);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let original = load_preferences(&home.0).unwrap();
    let mut edited = original.clone();
    edited.routine.reverse();

    let writer = PreferenceLock::acquire(dir).unwrap();
    // Model the shared file description between fork and exec without a timing race.
    let inherited = writer.0.try_clone().unwrap();
    let save = || save_reviewed_preferences(&home.0, &original, &edited);
    assert_eq!(
        save().unwrap_err(),
        "Another client is saving routing settings"
    );
    assert!(!path.exists());
    drop(writer);
    assert_eq!(save(), Ok(true));
    assert_eq!(save(), Ok(false));
    assert_eq!(load_preferences(&home.0).unwrap(), edited);
    drop(inherited);
}

// spec[verify routing.config.conditional-write+2]
#[test]
fn two_routing_editors_cannot_replace_each_others_order() {
    let home = Installation::new();
    let path = &home.0;
    let original = load_preferences(path).unwrap();
    let mut first = original.clone();
    first.routine.reverse();
    let mut second = original.clone();
    second.complex.reverse();
    assert!(save_reviewed_preferences(path, &original, &first).unwrap());
    assert!(!save_reviewed_preferences(path, &original, &second).unwrap());
    assert_eq!(load_preferences(path).unwrap(), first);
    assert!(save_reviewed_preferences(path, &first, &second).unwrap());
    assert_eq!(load_preferences(path).unwrap(), second);
    fs::write(preference_path(path), "{").unwrap();
    assert!(save_reviewed_preferences(path, &second, &original).is_err());
    assert_eq!(fs::read(preference_path(path)).unwrap(), b"{");
}
