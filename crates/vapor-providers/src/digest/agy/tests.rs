// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::{Input, ModelRoute, exchange::Helper, forget, reply};
use crate::claude_usage::PrivateTempDir;
use serde_json::{Value, json};
use std::{fs, path::Path};
use vapor_core::mission_routing::ModelFamily;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, ProviderKind, QuotaGroup, QuotaWindow,
    UsageSnapshot,
};

const MODEL: &str = "gemini-4-hydrogen-low";
const ID: &str = "conversation-one";
const INPUT: Input<'static> = Input {
    turn: 1,
    previous_chapter: "",
    current_chapter: "",
    request: "/fixture\nA question",
    response: "A synthetic answer.",
};

fn kickoff(work: &Path, name: &str) -> Value {
    let mut frame: Value = serde_json::from_str(include_str!("init.jsonl")).unwrap();
    frame["init"]["cwd"] = json!(work);
    frame["init"]["agent"] = json!(name);
    frame
}

fn sample() -> String {
    json!({"turn_summary":"Found the missing field.","chapter_title":"A missing field","chapter_summary":"Verified the field name.",
        "starts_chapter":true,"finalized_chapter":null,"asks":[],"outcome":"done"}).to_string()
}

fn frames(answer: &str) -> Vec<Value> {
    let usage = json!({"input_tokens":100,"output_tokens":50,"thinking_tokens":20,"cache_read_tokens":10,"total_tokens":150});
    vec![
        json!({"event":"step_update","step_update":{"conversation_id":ID,"step_index":0,"state":"DONE","step_type":"user_input"}}),
        json!({"event":"step_update","step_update":{"conversation_id":ID,"step_index":3,"state":"DONE","step_type":"agent_response","text_delta":answer,"usage":usage}}),
        json!({"event":"result","result":{"conversation_id":ID,"status":"SUCCESS","num_turns":1,"response":answer,"duration_seconds":0.91,"usage":usage}}),
    ]
}

fn encode(frames: &[Value]) -> String {
    frames.iter().map(|f| format!("{f}\n")).collect()
}

#[test]
fn one_matching_turn_keeps_usage_even_when_its_digest_is_unusable() {
    for (answer, valid) in [(sample(), true), ("{}".into(), false)] {
        let result = reply::parse(encode(&frames(&answer)).as_bytes(), ID, &INPUT).unwrap();
        assert_eq!(result.digest.is_some(), valid);
        let usage = result.usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_input_tokens,
                usage.output_tokens
            ),
            (90, 10, 50)
        );
    }
    let mut split = frames(&sample());
    let mut active = split[1].clone();
    active["step_update"]["state"] = json!("ACTIVE");
    active["step_update"]["text_delta"] = json!("");
    active["step_update"]
        .as_object_mut()
        .unwrap()
        .remove("usage");
    split.insert(1, active);
    assert!(reply::parse(encode(&split).as_bytes(), ID, &INPUT).is_some());
}

#[test]
fn no_guessing_after_ambiguous_usage_or_steps() {
    let data = encode(&frames(&sample()));
    for (before, after) in [
        ("agent_response", "tool"),
        ("agent_response", "planner_response"),
        ("user_input", "checkpoint"),
        ("SUCCESS", "ERROR"),
        ("DONE", "ACTIVE"),
        (
            "\"event\":\"result\"",
            "\"event\":\"error\",\"event\":\"result\"",
        ),
        ("\"num_turns\":1", "\"num_turns\":2"),
        ("\"num_turns\":1", "\"warning\":\"ignored\",\"num_turns\":1"),
        (
            "\"num_turns\":1",
            "\"model\":\"gemini-4-neon\",\"num_turns\":1",
        ),
        ("conversation-one", "conversation-two"),
        ("\"total_tokens\":150", "\"total_tokens\":151"),
        ("\"thinking_tokens\":20", "\"thinking_tokens\":51"),
        ("\"cache_read_tokens\":10", "\"cache_read_tokens\":101"),
        ("\"input_tokens\":100", "\"input_tokens\":100.0"),
        (
            "\"input_tokens\":100",
            "\"input_tokens\":99,\"input_tokens\":100",
        ),
        (
            "\"output_tokens\":50",
            "\"output_tokens\":18446744073709551615",
        ),
        ("\"step_index\":3", "\"step_index\":0"),
        ("missing field", "changed field"),
    ] {
        let broken = data.replacen(before, after, 1);
        assert_ne!(data, broken);
        assert!(
            reply::parse(broken.as_bytes(), ID, &INPUT).is_none(),
            "{before}"
        );
    }
    let mut messages = frames(&sample());
    messages[1]["step_update"]["tool_info"] = json!({"name":"run_command"});
    assert!(reply::parse(encode(&messages).as_bytes(), ID, &INPUT).is_none());
    let repeated = format!("{data}{data}");
    assert!(reply::parse(repeated.as_bytes(), ID, &INPUT).is_none());
}

fn fixture(home: &Path, change: impl FnOnce(&mut Value), before: &str, after: &str) -> Helper {
    let path = home.join("agy");
    let helper = Helper::new(home, &path, MODEL).unwrap();
    let mut init = kickoff(&helper.work, &helper.name);
    change(&mut init);
    fs::write(home.join("reply"), encode(&frames(&sample()))).unwrap();
    let script = format!(
        r#"#!/bin/sh
set -eu
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true
if [ "$1" = conversations ]; then
    printf '%s\n' "$*" >> "$HOME/removed"
    exit 0
fi
test "$5" = '{}'
test "$7" = '{}'
test -f ".agents/agents/$5.md"
printf x >> "$HOME/starts"
{before}
printf '%s\n' '{init}'
IFS= read -r packet || exit 0
printf '%s\n' "$packet" >> "$HOME/dispatched"
if IFS= read -r second; then exit 13; fi
cat "$HOME/reply"
{after}
"#,
        helper.name, MODEL
    );
    vapor_test_support::write_ready_script(path, &script, 0o700);
    helper
}

#[test]
fn antigravity_1_6_3_lists_the_programs_tools_even_for_an_agent_without_tools() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let helper = fixture(home, |_| {}, "", "");
    fs::write(home.join("reply"), include_str!("turn.jsonl")).unwrap();
    let attempt = helper.execute(Some(&INPUT), || true).unwrap().unwrap();
    // The recorded probe answered a question about tools, so only its usage counts.
    assert!(attempt.digest.is_none());
    let usage = attempt.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (576, 140));
}

#[test]
fn a_tool_step_stops_the_group_before_the_last_line_and_discards_the_answer() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let mut messages = frames(&sample());
    let result = messages.pop().unwrap();
    messages.push(
        json!({"event":"step_update","step_update":{"conversation_id":ID,
        "step_index":4,"state":"ACTIVE","step_type":"run_command"}}),
    );
    // Fill the pipe before the last line, within the reply limit. A reader
    // that waits for EOF lets the stand-in reach the marker.
    let last = format!(
        r#"touch "$HOME/finished"
printf '%s\n' '{result}'"#
    );
    let helper = fixture(home, |_| {}, "", &last);
    let prefix = encode(&messages);
    let padding = " ".repeat(192 * 1024);
    fs::write(home.join("reply"), format!("{prefix}{padding}")).unwrap();
    assert!(helper.execute(Some(&INPUT), || true).is_none());
    assert!(home.join("dispatched").exists());
    assert!(!home.join("finished").exists());

    let reply = format!("{prefix}{result}\n");
    let mut rest = reply.as_bytes();
    assert!(reply::parse(&mut rest, ID, &INPUT).is_none());
    assert_eq!(rest, &reply.as_bytes()[prefix.len()..]);
}

const OWN: &str = "00000000-0000-4000-8000-000000000001";
const OTHER: &str = "00000000-0000-4000-8000-000000000002";

fn saved_turn(home: &Path, after: &str, reply_id: &str) -> Helper {
    let helper = fixture(
        home,
        |init| init["conversation_id"] = json!(OWN),
        &format!(
            r#"mkdir -p "$HOME/.gemini/antigravity-cli/brain/{OWN}" "$HOME/.gemini/antigravity-cli/brain/{OTHER}""#
        ),
        after,
    );
    fs::write(
        home.join("reply"),
        encode(&frames(&sample())).replace(ID, reply_id),
    )
    .unwrap();
    helper
}

#[test]
fn successful_and_failed_summaries_return_while_cleanup_waits_in_one_queue() {
    let drain = forget::hold();
    let turn = |home, after, id| saved_turn(home, after, id).execute(Some(&INPUT), || true);
    let homes = [(); 3].map(|_| PrivateTempDir::create().unwrap());
    let [success, failure, mismatched] = homes.each_ref().map(PrivateTempDir::path);
    let good = turn(success, "", OWN).unwrap().unwrap();
    assert!(good.digest.is_some());
    assert!(turn(failure, "exit 12", OWN).is_none());
    assert!(turn(mismatched, "", OTHER).is_none());

    let replaced = PrivateTempDir::create().unwrap();
    assert!(turn(replaced.path(), "", OWN).is_some());
    let brain = |home: &Path| home.join(".gemini/antigravity-cli/brain");
    let original = brain(replaced.path()).join(OWN);
    fs::rename(&original, replaced.path().join("moved")).unwrap();
    fs::create_dir(&original).unwrap();

    let changed = PrivateTempDir::create().unwrap();
    let path = changed.path();
    assert!(turn(path, "", OWN).is_some());
    fs::rename(path.join("agy"), path.join("old")).unwrap();
    vapor_test_support::copy_executable(path.join("old"), path.join("agy"));
    let homes = [success, failure, mismatched];
    for home in homes {
        assert!(!home.join("removed").exists());
        assert!(brain(home).join(OWN).is_dir());
    }
    drain();
    assert!(brain(path).join(OWN).is_dir());
    assert!(!path.join("removed").exists());
    assert!(original.is_dir());
    assert!(!replaced.path().join("removed").exists());
    for home in homes {
        let brain = brain(home);
        assert!(!brain.join(OWN).exists());
        assert!(brain.join(OTHER).is_dir());
        assert_eq!(
            fs::read_to_string(home.join("removed")).unwrap(),
            format!("conversations clean --yes {OWN}\n")
        );
    }
}

#[test]
fn a_conversation_older_than_the_summary_stays_in_the_list_and_on_disk() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let helper = saved_turn(home, "", OWN);
    let brain = home.join(".gemini/antigravity-cli/brain");
    let old = brain.join(OWN);
    fs::create_dir_all(&old).unwrap();
    // Even a conversation from just one second earlier belongs to somebody else.
    let at = old.metadata().unwrap();
    let made = at.created().or_else(|_| at.modified()).unwrap();
    let began = made + std::time::Duration::from_secs(1);
    let (version, _) = forget::started(&helper.command, &helper.name).unwrap();
    let drain = forget::hold();
    forget::later(
        super::exchange::command(home, &home.join("agy")),
        brain,
        OWN.into(),
        (version, began),
    );
    drain();
    assert!(old.is_dir());
    assert!(!home.join("removed").exists());
}

// The client saves a conversation as soon as it starts, before any request.
#[test]
fn trials_and_withdrawn_summaries_leave_no_conversation() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let brain = home.join(".gemini/antigravity-cli/brain");
    for input in [None, Some(&INPUT)] {
        let result = saved_turn(home, "", OWN).execute(input, || false);
        assert_eq!(result.is_some(), input.is_none());
        assert!(!home.join("dispatched").exists());
        forget::hold()();
        assert!(!brain.join(OWN).exists(), "withdrawn: {}", input.is_some());
        assert!(brain.join(OTHER).is_dir());
    }
    let removed = fs::read_to_string(home.join("removed")).unwrap();
    assert_eq!(
        removed,
        format!("conversations clean --yes {OWN}\n").repeat(2)
    );
}

#[test]
fn a_startup_warning_allows_cleanup_only_for_a_verified_agent() {
    for verified in [false, true] {
        let dir = PrivateTempDir::create().unwrap();
        let home = dir.path();
        let helper = fixture(
            home,
            |init| {
                init["conversation_id"] = json!(OWN);
                if !verified {
                    init["init"]["agent"] = json!("default");
                }
            },
            &format!(
                r#"mkdir -p "$HOME/.gemini/antigravity-cli/brain/{OWN}"
echo warning >&2"#
            ),
            "",
        );
        assert!(helper.execute(Some(&INPUT), || true).is_none());
        forget::hold()();
        assert!(!home.join("dispatched").exists());
        assert_eq!(home.join("removed").exists(), verified);
        assert_eq!(
            home.join(".gemini/antigravity-cli/brain")
                .join(OWN)
                .exists(),
            !verified
        );
    }
}

#[test]
fn withdrawal_during_live_agent_startup_prevents_the_user_event() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let marker = home.join("permission");
    fs::write(&marker, "approved").unwrap();
    let live = fixture(home, |_| {}, r#"printf revoked > "$HOME/permission""#, "");
    let mut asked = false;
    let result = live.execute(Some(&INPUT), || {
        asked = true;
        fs::read_to_string(&marker).unwrap() == "approved"
    });
    assert!(asked && result.is_none());
    assert_eq!(fs::read_to_string(marker).unwrap(), "revoked");
    assert!(!home.join("dispatched").exists());
}

#[test]
fn trial_and_real_process_check_independent_workspaces_before_input() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    let trial = fixture(home, |_| {}, "", "");
    let old = trial.work.clone();
    let args = trial.command.get_args().collect::<Vec<_>>();
    for flag in [
        "--no-server",
        "--sandbox",
        "--disable-slash-commands",
        "--agent",
        "--settings",
    ] {
        assert!(args.iter().any(|s| *s == flag));
    }
    assert!(!args.iter().any(|s| s.to_string_lossy().contains("fixture")));
    let file = fs::read_to_string(
        old.join(".agents/agents")
            .join(format!("{}.md", trial.name)),
    )
    .unwrap();
    for rule in [
        "tools: []",
        "excludeDefaultComponents: true",
        "subagent: false",
        "commandExecutionPolicy: \"off\"",
    ] {
        assert!(file.contains(rule));
    }
    assert!(trial.execute(None, || false).unwrap().is_none());
    assert!(!old.exists() && !home.join("dispatched").exists());
    let real = fixture(home, |_| {}, "", "");
    assert_ne!(old, real.work);
    let result = real.execute(Some(&INPUT), || true).unwrap().unwrap();
    assert!(result.digest.is_some());
    let raw = fs::read_to_string(home.join("dispatched")).unwrap();
    assert_eq!(raw.lines().count(), 1);
    let packet: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(packet["event"], "user");
    assert!(
        packet["message"]["content"]
            .as_str()
            .unwrap()
            .contains(&serde_json::to_string(&INPUT).unwrap())
    );
    assert_eq!(fs::read(home.join("starts")).unwrap(), b"xx");
}

#[test]
fn capability_changes_and_warnings_prevent_dispatch_and_late_failure_never_retries() {
    let dir = PrivateTempDir::create().unwrap();
    let home = dir.path();
    for (key, value) in [
        ("tools", Value::Null),
        ("model", json!("gemini-4-hydrogen-high")),
        ("cwd", json!("/somewhere")),
        ("agent", json!("default")),
        ("permission_mode", json!("always-proceed")),
    ] {
        let bad = fixture(home, |init| init["init"][key] = value, "", "");
        assert!(
            bad.execute(Some(&INPUT), || panic!(
                "invalid {key} reached authorization"
            ))
            .is_none()
        );
    }
    let warning = fixture(home, |_| {}, "echo 'warning' >&2", "");
    assert!(warning.execute(Some(&INPUT), || true).is_none());
    assert!(!home.join("dispatched").exists());
    let failed = fixture(home, |_| {}, "", "exit 12");
    assert!(failed.execute(Some(&INPUT), || true).is_none());
    assert_eq!(
        fs::read_to_string(home.join("dispatched"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[test]
fn diagnostics_after_the_reply_are_still_part_of_the_same_attempt() {
    let dir = PrivateTempDir::create().unwrap();
    let warning = fixture(
        dir.path(),
        |_| {},
        "",
        "exec 1>&-; sleep 0.03; echo 'model changed' >&2",
    );
    assert!(warning.execute(Some(&INPUT), || true).is_none());
}

fn account(profile: &Path) -> AccountRecord {
    let window = QuotaWindow {
        used: BasisPoints(50),
        resets_at_secs: Some(4200),
        window_secs: 18000,
    };
    let group = QuotaGroup {
        name: "Gemini".into(),
        models: vec![],
        five_hour: Some(window.clone()),
        weekly: Some(window.clone()),
    };
    AccountRecord {
        facets: Default::default(),
        id: AccountId("agy:example".into()),
        label: "Example".into(),
        provider: ProviderKind::Antigravity,
        host_id: None,
        pinned_host: None,
        config_dir: Some(profile.to_string_lossy().into_owned()),
        readiness: AccountReadiness::Ready,
        usage: Some(UsageSnapshot {
            observed_at_secs: 2000,
            five_hour: Some(window.clone()),
            weekly: Some(window),
            groups: vec![group],
            earned_reset_available: false,
        }),
        active_sessions: 0,
        active_frontier_sessions: 0,
        supports_images: true,
    }
}

#[test]
fn only_the_bound_low_hydrogen_route_and_live_gemini_headroom_can_qualify() {
    let dir = PrivateTempDir::create().unwrap();
    let a = account(dir.path());
    let mut route =
        ModelRoute::test_route_for(&a, ModelFamily::Hydrogen, MODEL, dir.path().join("agy"));
    route.effort = "low".into();
    let yes =
        |a: &AccountRecord, r: &ModelRoute, cap, now| super::exchange::qualified(a, r, cap, now);
    assert!(yes(&a, &route, 1, 2030));
    assert!(!yes(&a, &route, 0, 2030));
    assert!(!yes(&a, &route, 1, 3000));
    assert!(!yes(&a, &route, 1, 1999));
    let mut full = a.clone();
    full.usage.as_mut().unwrap().groups[0]
        .weekly
        .as_mut()
        .unwrap()
        .used = BasisPoints::FULL;
    assert!(!yes(&full, &route, 1, 2030));
    let mut other = a.clone();
    other.config_dir = None;
    assert!(!yes(&other, &route, 1, 2030));
    route.model = "gemini-4-hydrogen-high".into();
    assert!(!yes(&a, &route, 1, 2030));
    route.model = MODEL.into();
    route.effort = "medium".into();
    assert!(!yes(&a, &route, 1, 2030));
}

fn fake_agy(program: &Path) {
    let script = r#"#!/bin/sh
set -eu
test "$1 $2 $3 $4 $6 $8 $9" = "--no-server --sandbox --disable-slash-commands --agent --model --effort low"
case "$7" in gemini-4-hydrogen-low|gemini-helium-low) ;; *) exit 1 ;; esac
test "${10}" = --settings
printf '%s\n' "${11}" >> "$HOME/settings-sent"
test "$PWD" != "$HOME"
test -z "${GEMINI_API_KEY-}${CLAUDE_CONFIG_DIR-}"
test "$BROWSER" = /usr/bin/false
agent=".agents/agents/$5.md"
grep -Fxq 'excludeDefaultComponents: true' "$agent"
grep -Fxq 'tools: []' "$agent"
grep -Fxq 'commandExecutionPolicy: "off"' "$agent"
printf '%s\n' "$PWD" >> "$HOME/launches"
IFS= read -r kind < "$HOME/mode"
model="$7"
tools='[]'
case "$kind" in
    plugin) touch "$HOME/.gemini/config/plugins/loaded" ;;
    malformed) tools=null ;;
    model) model=gemini-4-hydrogen-high ;;
    hydrogen) model=gemini-4-hydrogen-low ;;
esac
printf '{"event":"init","conversation_id":"conversation-one","init":{"cwd":"%s","agent":"%s","model":"%s","permission_mode":"strict","tools":%s}}\n' "$PWD" "$5" "$model" "$tools"
IFS= read -r request || exit 0
printf '%s\n' "$request" >> "$HOME/sent"
if IFS= read -r more; then exit 1; fi
cat "$HOME/reply"
case "$kind" in
    stderr) echo 'a tool may have been enabled' >&2 ;;
    failed) exit 2 ;;
esac
"#;
    vapor_test_support::write_ready_script(program, script, 0o700);
}

// Exercise the public admission and dispatch calls with a synthetic CLI.
// Only the bounded child sees the disposable home, even under parallel tests.
#[test]
fn shared_dispatch_is_bound_to_one_fresh_tool_free_call() {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    const CHILD: &str = "VAPOR_TEST_AGY_DIGEST_CHILD";
    if std::env::var_os(CHILD).as_deref() == Some(std::ffi::OsStr::new("1")) {
        let home = std::env::current_dir().unwrap();
        assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
        assert_eq!(fs::read(home.join("synthetic")).unwrap(), b"test");
        check_dispatch(&home);
        fs::write(home.join("complete"), b"yes").unwrap();
        return;
    }
    let tmp = PrivateTempDir::create().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    fs::write(home.join("synthetic"), b"test").unwrap();
    // The child deadline covers dispatch, including the replacement check.
    // Prepare both distinct executables before starting its clock.
    fake_agy(&home.join("agy"));
    fake_agy(&home.join("replacement"));
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .current_dir(&home)
        .env_clear()
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("PATH", "/usr/bin:/bin")
        .env(CHILD, "1")
        .env("GEMINI_API_KEY", "synthetic")
        .env("CLAUDE_CONFIG_DIR", "synthetic")
        .args([
            "--exact",
            "digest::agy::tests::shared_dispatch_is_bound_to_one_fresh_tool_free_call",
            "--test-threads=1",
        ]);
    let started = Instant::now();
    let out = vapor_os::command_output::capture(&mut child, 65536, || {
        started.elapsed() > Duration::from_secs(25)
    })
    .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(home.join("complete")).unwrap(), b"yes");
}

fn check_dispatch(home: &Path) {
    use crate::digest::{Skip, run_authorized};
    let eligible = |a: &_, route: &_, fuel| crate::digest::eligible(a, route, fuel).is_ok();
    let profile = home.join(".gemini/antigravity-cli");
    fs::create_dir_all(&profile).unwrap();
    let program = home.join("agy");
    let mut a = account(&profile);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let usage = a.usage.as_mut().unwrap();
    usage.observed_at_secs = now;
    let group = &mut usage.groups[0];
    for w in [
        &mut group.five_hour,
        &mut group.weekly,
        &mut usage.five_hour,
        &mut usage.weekly,
    ] {
        w.as_mut().unwrap().resets_at_secs = Some(now + 3600);
    }
    let route = ModelRoute::test_bound_route(&a, ModelFamily::Hydrogen, MODEL, program.clone());
    let mode = |kind: &str| fs::write(home.join("mode"), format!("{kind}\n")).unwrap();
    let sent = home.join("sent");
    let starts = home.join("launches");
    mode("valid");
    assert!(!eligible(&a, &route, 0));
    let mut stale = a.clone();
    stale.usage.as_mut().unwrap().observed_at_secs = now - 901;
    assert!(!eligible(&stale, &route, 100));
    let plugins = profile.join("plugins");
    fs::create_dir(&plugins).unwrap();
    let wrong = home.join("elsewhere");
    fs::create_dir(&wrong).unwrap();
    let mut elsewhere = a.clone();
    elsewhere.config_dir = Some(wrong.to_str().unwrap().into());
    let other_route =
        ModelRoute::test_bound_route(&elsewhere, ModelFamily::Hydrogen, MODEL, program.clone());
    assert_eq!(
        crate::digest::eligible(&elsewhere, &other_route, 100),
        Err(Skip::AgyProfile)
    );
    fs::write(plugins.join(".hidden"), "").unwrap();
    assert_eq!(
        crate::digest::eligible(&a, &route, 100),
        Err(Skip::AgyExtensions)
    );
    fs::remove_file(plugins.join(".hidden")).unwrap();
    let config = home.join(".gemini/config");
    fs::create_dir_all(config.join("plugins")).unwrap();
    let hooks = config.join("hooks.json");
    fs::write(&hooks, "{}").unwrap();
    assert!(!eligible(&a, &route, 100));
    fs::remove_file(hooks).unwrap();
    assert!(!starts.exists());
    assert!(
        eligible(&a, &route, 100),
        "An empty directory loads no plugin"
    );
    fs::write(config.join("plugins/plugin"), "").unwrap();
    assert!(!eligible(&a, &route, 100));
    fs::remove_file(config.join("plugins/plugin")).unwrap();
    fs::remove_dir(plugins).unwrap();
    mode("plugin");
    assert!(run_authorized(&a, &route, 100, "", &INPUT, || true).is_err());
    assert!(!sent.exists());
    fs::remove_file(config.join("plugins/loaded")).unwrap();
    for kind in ["malformed", "model"] {
        mode(kind);
        assert_eq!(crate::digest::eligible(&a, &route, 100), Err(Skip::Other));
        mode("valid");
        assert!(eligible(&a, &route, 100));
        mode(kind);
        assert!(run_authorized(&a, &route, 100, "", &INPUT, || true).is_err());
        assert!(!sent.exists());
    }
    let helium = ModelRoute::test_bound_route(
        &a,
        ModelFamily::Helium,
        "gemini-helium-low",
        program.clone(),
    );
    mode("hydrogen");
    assert!(run_authorized(&a, &helium, 100, "", &INPUT, || true).is_err());
    assert!(!sent.exists());
    exercise_replies(home, &a, &route);
    mode("valid");
    fs::write(home.join("reply"), encode(&frames(&sample()))).unwrap();
    assert!(eligible(&a, &helium, 100));
    assert!(
        run_authorized(&a, &helium, 100, "", &INPUT, || true)
            .unwrap()
            .digest
            .is_some()
    );
    let launched = fs::read_to_string(&starts).unwrap();
    let settings = fs::read_to_string(home.join("settings-sent")).unwrap();
    assert_eq!(settings.lines().count(), launched.lines().count());
    for line in settings.lines() {
        let policy: Value = serde_json::from_str(line).unwrap();
        assert_eq!(policy["useG1Credits"], json!(false));
    }
    let workspaces = launched.lines().collect::<std::collections::HashSet<_>>();
    assert_eq!(launched.lines().count(), workspaces.len());
    assert!(workspaces.iter().all(|path| !Path::new(path).exists()));
    fs::rename(&program, home.join("previous")).unwrap();
    fs::rename(home.join("replacement"), &program).unwrap();
    assert!(!eligible(&a, &route, 100));
    assert_eq!(fs::read_to_string(starts).unwrap(), launched);
}

fn exercise_replies(home: &Path, a: &AccountRecord, route: &ModelRoute) {
    let modes = [
        "valid",
        "invalid",
        "missing",
        "duplicate",
        "stderr",
        "failed",
    ];
    for (index, kind) in modes.into_iter().enumerate() {
        fs::write(home.join("mode"), format!("{kind}\n")).unwrap();
        let mut answer = frames(&sample());
        match kind {
            "invalid" => answer = frames("{}"),
            "missing" => {
                answer[2]["result"].as_object_mut().unwrap().remove("usage");
            }
            "duplicate" => answer.push(answer[2].clone()),
            _ => {}
        }
        fs::write(home.join("reply"), encode(&answer)).unwrap();
        assert_eq!(crate::digest::eligible(a, route, 100), Ok(()));
        let attempt = crate::digest::run_authorized(a, route, 100, "", &INPUT, || true);
        if matches!(kind, "valid" | "invalid") {
            let attempt = attempt.unwrap();
            assert_eq!(attempt.digest.is_some(), kind == "valid");
            let usage = attempt.usage.unwrap();
            assert_eq!(
                (
                    usage.input_tokens,
                    usage.cache_read_input_tokens,
                    usage.output_tokens
                ),
                (90, 10, 50)
            );
        } else {
            assert!(attempt.is_err(), "unexpected success for {kind}");
        }
        let sent = fs::read_to_string(home.join("sent")).unwrap();
        assert_eq!(sent.lines().count(), index + 1, "{kind}");
        let last: Value = serde_json::from_str(sent.lines().next_back().unwrap()).unwrap();
        assert_eq!(
            last,
            json!({"event":"user","message":{"content":crate::digest::prompt(&INPUT).unwrap()}})
        );
    }
}
