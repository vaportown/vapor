use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;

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
        fs::write(&p, src).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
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

#[test]
fn native_cli_catalogs_choose_releases_effort_and_launch_arguments() {
    let env = Installation::new();
    env.script("claude",r#"#!/bin/sh
case "$1" in
auth) printf '{"loggedIn":true,"apiProvider":"firstParty","authMethod":"claude.ai","configDirectory":"%s","orgId":"test-org","email":"fixture@example.test"}\n' "$CLAUDE_CONFIG_DIR";;
*) read -r msg
   case "$msg" in *vapor-models*) printf '%s\n' '{"type":"control_response","response":{"request_id":"vapor-models","response":{"models":[{"value":"fable","resolvedModel":"claude-fable-13-7[1m]","supportedEffortLevels":["low","max"]},{"value":"opus","resolvedModel":"claude-opus-21","supportedEffortLevels":["max","low"]}]}}}';; *) exit 1;; esac;;
esac
"#);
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
        resolve_using(&env.0, &env.0, class, &accounts, false, |name| {
            Some(env.0.join(name))
        })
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
            false,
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
