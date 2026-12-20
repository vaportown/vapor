// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, encode_path_segment};
use std::io::Read;
use vapor_proto::chapters::{AttachmentQuery, TurnQuery};
use vapor_search::history;

fn input(cap: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read history request")?;
    if bytes.len() as u64 > cap {
        return Err("History request is too large".into());
    }
    Ok(bytes)
}

const IMPORT_HELP: &str = "usage: vapor history import --after SECONDS [--before SECONDS] [--refresh-changed-sources] [--apply]";

fn import_options(args: &[&str]) -> Result<(), String> {
    let mut flags = args.iter().copied();
    let mut after = None;
    let mut before = None;
    let mut apply = false;
    let mut refresh = false;
    while let Some(flag) = flags.next() {
        match flag {
            "--after" | "--before" => {
                let timestamp = flags
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|s| *s <= 253402300799)
                    .ok_or(IMPORT_HELP)?;
                let slot = if flag == "--after" {
                    &mut after
                } else {
                    &mut before
                };
                if slot.replace(timestamp).is_some() {
                    return Err(IMPORT_HELP.into());
                }
            }
            "--apply" if !apply => apply = true,
            "--refresh-changed-sources" if !refresh => refresh = true,
            _ => return Err(IMPORT_HELP.into()),
        }
    }
    if after.is_none() || after.zip(before).is_some_and(|(a, b)| a >= b) {
        return Err(IMPORT_HELP.into());
    }
    Ok(())
}

fn run_import(args: &[&str]) -> Result<i32, String> {
    import_options(args)?;
    let vapor = std::env::current_exe().map_err(|_| "Cannot locate this Vapor executable")?;
    let trail = vapor_providers::trail::executable_path().map_err(|e| e.to_string())?;
    // The launcher supplies the sibling executable and the published pin. User
    // arguments only select a time window, a metadata refresh, and mutation intent.
    let target =
        vapor_os::update::release_target().ok_or("No published Trail reader for this platform")?;
    let asset = format!("trail-{target}");
    let digest = include_str!("../../../scripts/trail-release.sha256")
        .lines()
        .filter_map(|line| line.split_once("  "))
        .find_map(|(hash, name)| (name == asset).then_some(hash))
        .ok_or("No published Trail checksum for this platform")?;
    let exit = std::process::Command::new("python3")
        .args(["-I", "-c", &crate::embedded_text::importer()?, "--trail"])
        .arg(trail)
        .arg("--vapor")
        .arg(vapor)
        .arg("--trail-sha256")
        .arg(digest)
        .args(args)
        .status()
        .map_err(|_| "Python 3 is required for the local history importer")?;
    Ok(exit.code().unwrap_or(1))
}

pub(crate) async fn read(
    client: &VaporClient,
    home: &std::path::Path,
    mode: &str,
    request: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut original = None;
    let mut media = None;
    if mode == "turn" {
        original = Some(
            serde_json::from_value::<TurnQuery>(request.clone())
                .ok()
                .filter(TurnQuery::valid)
                .ok_or("Invalid original reply query")?,
        );
    } else if mode == "attachment" {
        media = Some(
            serde_json::from_value::<AttachmentQuery>(request.clone())
                .ok()
                .filter(AttachmentQuery::valid)
                .ok_or("Invalid attachment query")?,
        );
    } else if mode == "chapters" {
        let query: vapor_proto::chapters::ChapterQuery =
            serde_json::from_value(request.clone()).map_err(|_| "Invalid chapter query")?;
        if !query.valid() {
            return Err("Invalid chapter query".into());
        }
    } else if mode == "prompts" {
        let parsed: history::Query =
            serde_json::from_value(request.clone()).map_err(|_| "Invalid history query")?;
        parsed.validate().map_err(|_| "Invalid history query")?;
    } else {
        return Err("Invalid history query".into());
    }
    let mut pairs = Vec::new();
    for (k, v) in request.as_object().ok_or("Invalid history query")? {
        if v.is_null() {
            continue;
        }
        let value = v
            .as_str()
            .map(str::to_owned)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
            .or_else(|| v.as_bool().map(|b| b.to_string()))
            .ok_or("Invalid history query")?;
        pairs.push(format!("{k}={}", encode_path_segment(&value)));
    }
    let answer = client
        .actor_request(
            "GET",
            &format!("/v1/history/{mode}?{}", pairs.join("&")),
            None,
            None,
            None,
            || crate::trigger_cli::write_token(true, None, None, Some(home)),
        )
        .await?;
    if original.is_none() && media.is_none() {
        return Ok(answer);
    }
    if answer["state"] == "unavailable" {
        // A refusal cannot carry cached bytes or stale text.
        let reason = answer["reason"]
            .as_str()
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .unwrap_or("withheld");
        return Ok(serde_json::json!({"state":"unavailable","reason":reason}));
    }
    let valid = if let Some(q) = original {
        serde::Deserialize::deserialize(&answer).is_ok_and(|row| q.accepts(&row))
    } else {
        media.is_some_and(|q| {
            serde::Deserialize::deserialize(&answer).is_ok_and(|row| q.accepts(&row))
        })
    };
    valid
        .then_some(answer)
        .ok_or_else(|| "The reply does not match this turn.".into())
}

// The order is part of the person’s choice. Never guess an intended
// destination from a misspelling, an empty value or a reordered list.
fn summary_fallbacks(value: &str) -> Option<Vec<&str>> {
    if value == "none" {
        return Some(Vec::new());
    }
    let mut order = ["codex", "agy", "opencode"].into_iter();
    let providers: Vec<_> = value.split(',').take(4).collect();
    providers
        .iter()
        .all(|name| order.any(|allowed| allowed == *name))
        .then_some(providers)
}

// spec[impl helper.vendor-setting] spec[impl summary.turn.automatic]
fn summary_change(args: &[&str]) -> Option<serde_json::Value> {
    use serde_json::json;
    let (action, flags) = args.split_first()?;
    let mut fields = json!({"action":action});
    let (pairs, leftover) = flags.as_chunks::<2>();
    if !leftover.is_empty() {
        return None;
    }
    for [key, value] in pairs {
        let (field, parsed) = match (*action, *key) {
            ("on" | "off", "--if-host") if !value.is_empty() && value.len() <= 256 => {
                ("host_id", json!(value))
            }
            ("on" | "off", "--if-revision") => ("revision", json!(value.parse::<u64>().ok()?)),
            ("on", "--source") if matches!(*value, "claude" | "all") => ("source", json!(value)),
            ("on", "--daily-fuel") => ("daily_fuel", json!(value.parse::<u64>().ok()?)),
            ("on", "--turn-fuel") => ("turn_fuel", json!(value.parse::<u64>().ok()?)),
            ("on", "--model")
                if *value == "sonnet"
                    || matches!(
                        vapor_core::mission_routing::ModelFamily::release(value),
                        Some((vapor_core::mission_routing::ModelFamily::Sonnet, _))
                    ) =>
            {
                ("model", json!(value))
            }
            ("on", "--fallbacks") => ("fallbacks", json!(summary_fallbacks(value)?)),
            ("on", "--effort") if vapor_proto::chapters::SUMMARY_EFFORTS.contains(value) => {
                ("effort", json!(value))
            }
            _ => return None,
        };
        if fields.get(field).is_some() {
            return None;
        }
        fields[field] = parsed;
    }
    if fields["host_id"].is_null() != fields["revision"].is_null() {
        return None;
    }
    if *action == "on" {
        if let Some(providers) = fields["fallbacks"].as_array()
            && (fields["host_id"].is_null()
                || fields["model"].is_null()
                || fields["effort"].is_null()
                || (!providers.is_empty()
                    && (fields["source"] != "all"
                        || fields["model"] != "sonnet"
                        || fields["effort"] != "low")))
        {
            return None;
        }
        let daily = fields["daily_fuel"].as_u64()?;
        let turn = fields["turn_fuel"].as_u64()?;
        if fields["source"].is_null()
            || !(1..=10000).contains(&daily)
            || !(1..=100.min(daily)).contains(&turn)
        {
            return None;
        }
    } else if *action != "off" {
        return None;
    }
    Some(fields)
}

const SUMMARIES: &str = "/v1/history/auto-summaries";

fn summary_update(settings: &serde_json::Value) -> &'static str {
    if ["host_id", "revision", "model", "effort", "fallbacks"]
        .iter()
        .any(|key| settings.get(key).is_some())
    {
        "/v1/history/auto-summaries/selection"
    } else {
        SUMMARIES
    }
}

pub(crate) async fn automatic(
    client: &VaporClient,
    home: &std::path::Path,
    options: &[&str],
) -> Result<serde_json::Value, String> {
    let person = || crate::trigger_cli::write_token(true, None, None, Some(home));
    let (path, body) = match options {
        ["status"] => (SUMMARIES, None),
        ["models"] => ("/v1/history/auto-summaries/models", None),
        _ => {
            let settings = summary_change(options).ok_or(if options.contains(&"--fallbacks") {
                "Check --if-host and --if-revision against status. Specify the model and effort with --fallbacks none to clear. To allow backups, use --source all --model sonnet --effort low with a comma-separated subset of codex,agy,opencode in that order."
            } else {
                "Check the summary model, sources, and fuel limits."
            })?;
            (
                summary_update(&settings),
                Some(serde_json::to_vec(&settings).map_err(|e| e.to_string())?),
            )
        }
    };
    client
        .actor_request(
            if body.is_some() { "POST" } else { "GET" },
            path,
            body.as_deref(),
            None,
            None,
            person,
        )
        .await
}

fn check_output(bytes: &[u8]) -> Result<String, String> {
    const INVALID: &str = "The host returned an invalid summary check.";
    let report = serde_json::from_slice::<vapor_proto::chapters::SessionSummaryCheck>(bytes)
        .map_err(|_| INVALID)?;
    serde_json::to_string(&report).map_err(|_| INVALID.into())
}

// spec[impl summary.turn.automatic] spec[impl helper.vendor-setting]
async fn session_check() -> Result<String, String> {
    std::env::var(crate::swap::SESSION_ID_ENV)
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or("Run this check inside a Vapor session on its host.")?;
    let bytes = crate::client::session_summary::check().await?;
    check_output(&bytes)
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let usage = "usage: vapor history auto-summaries (check|status|models|off|on --source claude|all --daily-fuel N --turn-fuel N [--model MODEL] [--effort LEVEL] [--if-host ID --if-revision N [--fallbacks LIST|none]]) | (prompts|chapters|session-summaries|turn|attachment) --query-stdin | embed --next-batch | (plan|apply) --batch-stdin | import --after SECONDS [--before SECONDS] [--refresh-changed-sources] [--apply] | forget SESSION_ID";
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if args.as_slice() == ["chapters", "--help"] {
        println!(
            "vapor history chapters --query-stdin\n\nRead the selected session on this computer. Send one JSON object with host_id, task_id and session_id.\n\nTo include earlier chapters after a switch, set timeline to the current trail_session_id. The host must offer history-session-timeline-v1.\n\nTo read a chapter's turns, set expand to its first turn number. For an earlier chapter, also set earlier to the trail_session_id that came with that chapter. Each conversation numbers its turns from one."
        );
        return Ok(0);
    }
    if args.as_slice() == ["import", "--help"] {
        println!("{IMPORT_HELP}");
        return Ok(0);
    }
    if args.as_slice() == ["auto-summaries", "check"] {
        println!("{}", session_check().await?);
        return Ok(0);
    }
    let home = crate::client::local_history_home("Prompt history")?;
    if let ["import", options @ ..] = args.as_slice() {
        return run_import(options);
    }
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let person = || crate::trigger_cli::write_token(true, None, None, Some(&home));
    let answer = match args.as_slice() {
        ["auto-summaries", options @ ..] => automatic(&client, &home, options).await?,
        ["session-summaries", "--query-stdin"] => {
            let query: vapor_proto::chapters::SessionSummaryQuery =
                serde_json::from_slice(&input(32768)?)
                    .map_err(|_| "Invalid session summary query")?;
            if !query.valid() {
                return Err("Invalid session summary query".into());
            }
            serde_json::to_value(client.session_summaries(&query, &home).await?)
                .map_err(|_| "Invalid session summaries")?
        }
        [
            mode @ ("prompts" | "chapters" | "turn" | "attachment"),
            "--query-stdin",
        ] => {
            let request: serde_json::Value =
                serde_json::from_slice(&input(8192)?).map_err(|_| "Invalid history query")?;
            read(&client, &home, mode, request).await?
        }
        ["embed", "--next-batch"] => {
            client
                .actor_request("POST", "/v1/history/embed", None, None, None, person)
                .await?
        }
        [mode @ ("apply" | "plan"), "--batch-stdin"] => {
            let body = input(5 * 1024 * 1024)?;
            client
                .actor_request(
                    "POST",
                    &format!("/v1/history/{mode}"),
                    Some(&body),
                    None,
                    None,
                    person,
                )
                .await?
        }
        ["forget", session] if history::valid_session(session) => {
            let body = serde_json::to_vec(&serde_json::json!({"session_id":session}))
                .map_err(|_| "Invalid history session")?;
            client
                .actor_request(
                    "POST",
                    "/v1/history/forget",
                    Some(&body),
                    None,
                    None,
                    person,
                )
                .await?
        }
        _ => return Err(usage.into()),
    };
    println!(
        "{}",
        serde_json::to_string(&answer).map_err(|_| "Cannot format history response")?
    );
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec[verify summary.turn.automatic]
    #[test]
    fn a_session_check_can_only_print_the_two_known_labels() {
        let expected = r#"{"gate":"waiting_for_fuel","last_check":"earlier_conversation"}"#;
        assert_eq!(check_output(expected.as_bytes()).unwrap(), expected);
        for bad in [
            r#"{"gate":"off","last_check":"unknown","message":"private"}"#,
            r#"{"gate":"private","last_check":"unknown"}"#,
            r#"{"gate":"enabled","last_check":"private"}"#,
            r#"{"gate":"enabled","last_check":"unknown","last_check":"summarized"}"#,
            r#"{"gate":"off"}"#,
            "private",
        ] {
            assert!(
                !check_output(bad.as_bytes())
                    .unwrap_err()
                    .contains("private")
            );
        }
    }

    // spec[verify summary.turn.automatic]
    #[test]
    fn a_guarded_decline_never_reaches_the_legacy_unit_variant() {
        #[derive(serde::Deserialize)]
        #[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
        enum Legacy {
            Off,
        }

        let off = summary_change(&["off"]).unwrap();
        let guarded = summary_change(&["off", "--if-host", "other", "--if-revision", "4"]).unwrap();
        // Serde accepts the extra fields on this unit variant. Only the
        // endpoint separates the guarded edit from an unconditional one.
        assert!(serde_json::from_value::<Legacy>(guarded.clone()).is_ok());
        assert_eq!(summary_update(&off), SUMMARIES);
        assert_ne!(summary_update(&guarded), SUMMARIES);
    }

    // spec[verify summary.turn.automatic]
    #[test]
    fn summary_fallbacks_require_a_bound_explicit_selection() {
        let on = [
            "on",
            "--source",
            "all",
            "--model",
            "sonnet",
            "--effort",
            "low",
            "--daily-fuel",
            "20",
            "--turn-fuel",
            "2",
        ];
        let host = ["--if-host", "desk", "--if-revision", "7"];
        let args = [on.as_slice(), &host].concat();
        let choose =
            |value: &str| summary_change(&[args.as_slice(), &["--fallbacks", value]].concat());
        for value in [
            "codex",
            "agy",
            "opencode",
            "codex,agy",
            "codex,opencode",
            "agy,opencode",
            "codex,agy,opencode",
        ] {
            let selected = choose(value).unwrap();
            assert_eq!(
                selected["fallbacks"],
                serde_json::json!(value.split(',').collect::<Vec<_>>())
            );
            assert_eq!(
                summary_update(&selected),
                "/v1/history/auto-summaries/selection"
            );
            assert_eq!(selected["host_id"], "desk");
            assert_eq!(selected["revision"], 7);
        }
        for value in [
            "",
            "all",
            "none,agy",
            "OpenCode",
            "opencode,",
            "codex, agy",
            "codex,codex",
            "opencode,agy",
            "codex,agy,opencode,other",
            "openrouter",
        ] {
            assert!(choose(value).is_none());
        }
        assert!(summary_change(&args).unwrap().get("fallbacks").is_none());
        assert_eq!(choose("none").unwrap()["fallbacks"], serde_json::json!([]));
        assert!(summary_change(&[on.as_slice(), &["--fallbacks", "codex"]].concat()).is_none());
        assert!(summary_change(&[on.as_slice(), &["--fallbacks", "none"]].concat()).is_none());
        assert!(
            summary_change(
                &[
                    args.as_slice(),
                    &["--fallbacks", "codex", "--fallbacks", "agy"]
                ]
                .concat()
            )
            .is_none()
        );
        for (i, value) in [(2, "claude"), (4, "claude-sonnet-4-6"), (6, "medium")] {
            let mut invalid = args.clone();
            invalid[i] = value;
            invalid.extend(["--fallbacks", "codex"]);
            assert!(summary_change(&invalid).is_none());
        }
        let clear = ["--fallbacks", "none"];
        for missing in [3, 5] {
            let mut incomplete = args.clone();
            incomplete.drain(missing..missing + 2);
            assert!(summary_change(&[incomplete.as_slice(), &clear].concat()).is_none());
        }
        assert!(summary_change(&["off", "--fallbacks", "none"]).is_none());
    }

    // spec[verify summary.turn.automatic]
    #[test]
    fn summary_choices_preserve_limits_and_the_host_revision_pair() {
        let on = [
            "on",
            "--source",
            "all",
            "--daily-fuel",
            "20",
            "--turn-fuel",
            "2",
        ];
        assert_eq!(
            summary_change(&on).unwrap(),
            serde_json::json!({
                "action":"on","source":"all","daily_fuel":20,"turn_fuel":2
            })
        );
        let add = |args: &[&str]| summary_change(&[on.as_slice(), args].concat());
        let chosen = add(&[
            "--effort",
            "medium",
            "--model",
            "claude-sonnet-4-6",
            "--if-host",
            "test",
            "--if-revision",
            "0",
        ])
        .unwrap();
        assert_eq!(chosen["model"], "claude-sonnet-4-6");
        assert_eq!(chosen["effort"], "medium");
        assert_eq!(chosen["revision"], 0);
        assert_eq!(
            summary_update(&chosen),
            "/v1/history/auto-summaries/selection"
        );
        assert_eq!(summary_update(&summary_change(&on).unwrap()), SUMMARIES);
        for invalid in [
            ["--if-host", "test"],
            ["--if-revision", "2"],
            ["--effort", "auto"],
            ["--source", "claude"],
            ["--model", "claude-opus-4-6"],
            ["--model", "sonnet-beta"],
        ] {
            assert!(add(&invalid).is_none());
        }
        assert!(add(&["--model"]).is_none());
        assert!(summary_change(&["off", "--source", "all"]).is_none());
        assert!(summary_change(&["off", "--if-host", "test", "--if-revision", "2"]).is_some());
        assert!(
            summary_change(&[
                "on",
                "--source",
                "claude",
                "--daily-fuel",
                "2",
                "--turn-fuel",
                "3"
            ])
            .is_none()
        );
    }

    #[test]
    fn packaged_import_only_accepts_its_documented_bounded_source_options() {
        assert!(
            import_options(&[
                "--after",
                "9",
                "--before",
                "21",
                "--apply",
                "--refresh-changed-sources"
            ])
            .is_ok()
        );
        for invalid in [
            &[][..],
            &["--after", "20", "--before", "19"],
            &["--after", "x"],
            &["--after", "9", "--after", "8"],
            &["--after", "9", "--trail", "unverified"],
            &["--after", "9", "--source-counts-only"],
        ] {
            assert!(import_options(invalid).is_err());
        }
    }
}
