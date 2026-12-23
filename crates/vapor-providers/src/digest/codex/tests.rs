// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::{claude_usage::PrivateTempDir, trail};
use serde_json::json;
use std::{
    fs,
    time::{SystemTime, UNIX_EPOCH},
};
use vapor_proto::{AccountId, BasisPoints, QuotaWindow, UsageSnapshot};

const MODEL: &str = "gpt-6.1-terra";
const INPUT: Input<'static> = Input {
    turn: 1,
    previous_chapter: "",
    current_chapter: "",
    request: "Check our test build.",
    response: "The synthetic build passed.",
};

fn fixture(dir: &Path) -> (AccountRecord, ModelRoute, String) {
    let bin = dir.join("codex");
    fs::write(dir.join("auth.json"), "{}").unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let reset = now + 3600;
    let account = AccountRecord {
        facets: Default::default(),
        id: AccountId("codex:demo".into()),
        provider: ProviderKind::Codex,
        label: "Example".into(),
        host_id: None,
        pinned_host: None,
        config_dir: Some(dir.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: false,
        usage: Some(UsageSnapshot {
            observed_at_secs: now,
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints(500),
                resets_at_secs: Some(reset),
                window_secs: 604800,
            }),
            groups: vec![],
            earned_reset_available: false,
        }),
    };
    let script = include_str!("fixture.sh").replace("@RESET@", &reset.to_string());
    vapor_test_support::write_executable(&bin, &script, 0o700);
    let route = ModelRoute::test_bound_route(&account, ModelFamily::Terra, MODEL, bin);
    (
        account,
        route,
        trail::account_key(ProviderKind::Codex, "expected"),
    )
}

#[test]
fn withdrawal_on_the_final_live_account_reply_prevents_turn_start() {
    let dir = PrivateTempDir::create().unwrap();
    let (account, route, payer) = fixture(dir.path());
    let permission = dir.path().join("permission");
    fs::write(&permission, "approved").unwrap();
    fs::write(dir.path().join("mode"), "withdraw").unwrap();
    let mut asked = false;
    let result = crate::digest::run_authorized(&account, &route, 1, &payer, &INPUT, || {
        asked = true;
        fs::read_to_string(&permission).unwrap() == "approved"
    });
    assert!(asked && result.is_err());
    assert_eq!(fs::read_to_string(permission).unwrap(), "revoked");
    assert!(!dir.path().join("dispatched").exists());
    fs::write(dir.path().join("mode"), "swapped").unwrap();
    assert!(
        crate::digest::run_authorized(&account, &route, 1, &payer, &INPUT, || {
            panic!("a rejected payer must never request a reservation")
        })
        .is_err()
    );
}

#[test]
fn a_tool_free_terra_turn_checks_the_native_meter_and_dispatches_exactly_once() {
    // Give just this test two distinct home paths without changing the other tests' environment.
    const CHILD: &str = "VAPOR_TEST_CODEX_SUMMARY";
    let Some(root) = std::env::var_os(CHILD) else {
        let dir = PrivateTempDir::create().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("home")).unwrap();
        fs::create_dir(root.join("fixed")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(CHILD, &root)
            .env("HOME", root.join("home"))
            .env("CFFIXED_USER_HOME", root.join("fixed"))
            .env("TMPDIR", &root)
            .args([
                "--exact",
                "digest::codex::tests::a_tool_free_terra_turn_checks_the_native_meter_and_dispatches_exactly_once",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(root.join("profile/dispatched").is_file());
        return;
    };
    let profile = Path::new(&root).join("profile");
    fs::create_dir(&profile).unwrap();
    let (a, r, payer) = fixture(&profile);
    let calls = profile.join("dispatched");
    assert!(crate::digest::eligible(&a, &r, 2_000_000));
    fs::write(profile.join("mode"), "empty-balance").unwrap();
    assert!(crate::digest::eligible(&a, &r, 2_000_000));
    fs::remove_file(profile.join("auth.json")).unwrap();
    fs::write(profile.join("mode"), "keyring").unwrap();
    assert!(crate::digest::eligible(&a, &r, 2_000_000));
    assert!(!calls.exists());
    let result = crate::digest::run_authorized(&a, &r, 2_000_000, &payer, &INPUT, || true).unwrap();
    assert!(result.digest.is_some());
    let u = result.usage.unwrap();
    assert_eq!(
        (
            u.input_tokens,
            u.output_tokens,
            u.cache_read_input_tokens,
            u.cache_creation_input_tokens
        ),
        (19, 8, 3, 2)
    );
    let raw = fs::read_to_string(&calls).unwrap();
    assert_eq!(raw.lines().count(), 1);
    let event: Value = serde_json::from_str(&raw).unwrap();
    let p = &event["params"];
    assert_eq!(p["model"], MODEL);
    assert_eq!(p["effort"], "low");
    assert_eq!(
        p["input"],
        json!([{"type":"text","text":prompt(&INPUT).unwrap()}])
    );
    assert_eq!(
        p["outputSchema"],
        serde_json::from_str::<Value>(SCHEMA).unwrap()
    );
}

/// macOS looks for the login keychain in the home folder that a program is given. Codex keeps
/// a login there when its settings say so, and asks for it with the same call as `security`.
/// Without a keychain of the user, as on Linux, there is nothing to show.
#[test]
fn second_look_a_summary_can_reach_a_login_in_the_keychain_of_a_mac() {
    let own = std::process::Command::new("/usr/bin/security")
        .args(["default-keychain", "-d", "user"])
        .output();
    if !own.is_ok_and(|asked| asked.status.success()) {
        return;
    }
    let dir = PrivateTempDir::create().unwrap();
    let (account, _, _) = fixture(dir.path());
    let bin = dir.path().join("codex");
    let asks = "/usr/bin/security default-keychain -d user >/dev/null 2>&1 || exit 85\n";
    let script = fs::read_to_string(&bin).unwrap();
    let script = script.replacen(
        "receive initialize\n",
        &format!("{asks}receive initialize\n"),
        1,
    );
    assert!(script.contains(asks));
    vapor_test_support::write_executable(&bin, &script, 0o700);
    // A route remembers the program as it was, so it comes after the last change.
    let route = ModelRoute::test_bound_route(&account, ModelFamily::Terra, MODEL, bin);
    let answers = || crate::digest::eligible(&account, &route, 2_000_000);
    // A login file is enough for Codex. Its helper gets an empty home, where macOS finds nothing.
    assert!(!answers(), "the question can't tell the homes apart");
    fs::remove_file(dir.path().join("auth.json")).unwrap();
    assert!(
        answers(),
        "the helper runs without the person's home folder, so it finds no keychain"
    );
}

#[test]
fn a_changed_profile_identity_or_missing_protection_never_receives_a_prompt() {
    let dir = PrivateTempDir::create().unwrap();
    let (a, mut r, payer) = fixture(dir.path());
    let calls = dir.path().join("dispatched");
    assert!(!eligible(&a, &r, 0));
    assert!(run(&a, &r, 1, "changed", &INPUT, || true).is_err());
    for mode in [
        "warning",
        "no-isolation",
        "wrong-model",
        "tools",
        "managed",
        "signed-out",
        "exhausted",
        "credits",
        "credits-late",
        "redirect",
        "incomplete",
        "swapped",
    ] {
        fs::write(dir.path().join("mode"), mode).unwrap();
        assert!(!eligible(&a, &r, 1), "{mode}");
        assert!(run(&a, &r, 1, &payer, &INPUT, || true).is_err(), "{mode}");
        assert!(!calls.exists(), "{mode}");
    }
    fs::write(dir.path().join("mode"), "").unwrap();
    r.effort = "medium".into();
    assert!(!eligible(&a, &r, 1));
    r.effort = "low".into();
    r.model = "gpt-6.1-astra".into();
    assert!(!eligible(&a, &r, 1));
    r.model = MODEL.into();
    fs::write(&r.program, "#!/bin/sh\nexit 1\n").unwrap();
    assert!(!eligible(&a, &r, 1));
}

#[test]
fn after_dispatch_a_failed_turn_is_terminal_and_an_invalid_answer_keeps_usage() {
    let dir = PrivateTempDir::create().unwrap();
    let (a, r, payer) = fixture(dir.path());
    for (i, mode) in [
        "warning-after",
        "tool-after",
        "different-turn",
        "duplicate-usage",
        "mismatched-usage",
        "failed",
        "malformed",
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(dir.path().join("mode"), mode).unwrap();
        let receipt = run(&a, &r, 1, &payer, &INPUT, || true);
        if mode == "malformed" {
            let receipt = receipt.unwrap();
            assert!(receipt.digest.is_none() && receipt.usage.is_some());
        } else {
            assert!(receipt.is_err(), "{mode}");
        }
        assert_eq!(
            fs::read_to_string(dir.path().join("dispatched"))
                .unwrap()
                .lines()
                .count(),
            i + 1
        );
    }
}

#[test]
fn cached_and_reasoning_counts_must_reconcile() {
    let sample = json!({"inputTokens":24,"cachedInputTokens":3,"cacheWriteInputTokens":2,"outputTokens":8,"totalTokens":32,"reasoningOutputTokens":5});
    for (k, n) in [
        ("inputTokens", 0),
        ("outputTokens", 0),
        ("cachedInputTokens", 23),
        ("cacheWriteInputTokens", 22),
        ("reasoningOutputTokens", 9),
        ("totalTokens", 31),
    ] {
        let mut v = sample.clone();
        v[k] = json!(n);
        assert!(usage(&v).is_none());
        v.as_object_mut().unwrap().remove(k);
        assert!(usage(&v).is_none());
    }
}
