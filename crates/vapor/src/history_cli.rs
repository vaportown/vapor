// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient};
use std::io::Read;
use vapor_proto::chapters::ChapterQuery;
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

fn chapter_path(bytes: &[u8]) -> Result<String, &'static str> {
    const INVALID: &str = "Invalid chapter query";
    let query: ChapterQuery = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if !query.valid() {
        return Err(INVALID);
    }
    let mut pairs = form_urlencoded::Serializer::new(String::new());
    pairs
        .append_pair("host_id", &query.host_id)
        .append_pair("task_id", &query.task_id);
    for (key, value) in [
        ("session_id", query.session_id),
        ("timeline", query.timeline),
        ("earlier", query.earlier),
    ] {
        if let Some(value) = value {
            pairs.append_pair(key, &value);
        }
    }
    if let Some(first) = query.expand {
        pairs.append_pair("expand", &first.to_string());
    }
    if query.completion_only {
        pairs.append_pair("completion_only", "true");
    }
    Ok(format!("/v1/history/chapters?{}", pairs.finish()))
}

// The order is part of the person’s choice. Never guess an intended
// destination from a misspelling, an empty value or a reordered list.
fn summary_fallbacks(value: &str) -> Option<Vec<&str>> {
    if value == "none" {
        return Some(Vec::new());
    }
    if value == "codex,helium,deepseek-flash-zdr" {
        return Some(value.split(',').collect());
    }
    let mut order = ["codex", "agy", "opencode", "deepseek-flash-zdr"].into_iter();
    let providers: Vec<_> = value.split(',').take(5).collect();
    providers
        .iter()
        .all(|name| order.any(|allowed| allowed == *name))
        .then_some(providers)
}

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
            ("on", "--source") if vapor_proto::settings::SummarySources::parse(value).is_some() => {
                ("source", json!(value))
            }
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
                    && (!fields["source"]
                        .as_str()
                        .is_some_and(vapor_proto::settings::SummarySources::multiple)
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
    let person = || crate::shared::write_token(None, None, Some(home));
    let (path, body) = match options {
        ["status"] => (SUMMARIES, None),
        ["models"] => ("/v1/history/auto-summaries/models", None),
        _ => {
            let settings = summary_change(options).ok_or(if options.contains(&"--fallbacks") {
                "Check --if-host and --if-revision against status. Specify the model and effort with --fallbacks none to clear. For backups, use --model sonnet --effort low with --source all (Claude Code, Codex, and Antigravity) or --source including-grok (adds Grok Build). Choose a comma-separated subset of codex,agy,opencode,deepseek-flash-zdr in that order. opencode uses Ollama here. deepseek-flash-zdr sends session text to Cohere through OpenRouter and spends OpenCode credits."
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

async fn session_check() -> Result<String, String> {
    std::env::var(crate::swap::SESSION_ID_ENV)
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or("Run this check inside a Vapor session on its host.")?;
    let bytes = crate::client::session_summary::check().await?;
    check_output(&bytes)
}

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let usage = "usage: vapor history auto-summaries (check|status|models|off|on --source claude|all|including-grok --daily-fuel N --turn-fuel N [--model MODEL] [--effort LEVEL] [--if-host ID --if-revision N [--fallbacks LIST|none]]) | (chapters|session-summaries) --query-stdin | forget SESSION_ID";
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if args.as_slice() == ["--help"] {
        println!("{usage}");
        return Ok(0);
    }
    if args.as_slice() == ["chapters", "--help"] {
        println!(
            "vapor history chapters --query-stdin\n\nRead the selected session on this computer. Send one JSON object with host_id, task_id and session_id.\n\nTo include earlier chapters after a switch, set timeline to the current trail_session_id. The host must offer history-session-timeline-v1.\n\nTo read a chapter's turns, set expand to its first turn number. For an earlier chapter, also set earlier to the trail_session_id that came with that chapter. Each conversation numbers its turns from one."
        );
        return Ok(0);
    }
    if args.as_slice() == ["auto-summaries", "check"] {
        println!("{}", session_check().await?);
        return Ok(0);
    }
    let home = crate::client::local_history_home("Prompt history")?;
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let person = || crate::shared::write_token(None, None, Some(&home));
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
        ["chapters", "--query-stdin"] => {
            let path = chapter_path(&input(8192)?)?;
            client
                .actor_request("GET", &path, None, None, None, person)
                .await?
        }
        ["forget", session] if !session.starts_with('-') && history::valid_session(session) => {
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

    #[test]
    fn only_an_unambiguous_chapter_query_can_choose_the_request_path() {
        let path =
            chapter_path(br#"{"host_id":"h","task_id":"t","session_id":"s","expand":2}"#).unwrap();
        assert_eq!(
            path,
            "/v1/history/chapters?host_id=h&task_id=t&session_id=s&expand=2"
        );
        for bad in [
            r#"{"host_id":"h","task_id":"t","task_id":"other"}"#,
            r#"{"host_id":"h","task_id":"t","turn":1}"#,
            r#"{"host_id":"h","task_id":"t","attachment_id":"photo"}"#,
            r#"{"host_id":"h","task_id":"t","expand":0}"#,
        ] {
            assert!(chapter_path(bad.as_bytes()).is_err());
        }
    }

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
            "deepseek-flash-zdr",
            "codex,helium,deepseek-flash-zdr",
            "codex,agy,opencode,deepseek-flash-zdr",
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
        let with_grok = |writer| {
            let mut selection = args.clone();
            selection[2] = "including-grok";
            selection.extend(["--fallbacks", writer]);
            summary_change(&selection)
        };
        let selected = with_grok("codex").unwrap();
        assert_eq!(selected["source"], "including-grok");
        assert_eq!(selected["fallbacks"], serde_json::json!(["codex"]));
        assert!(with_grok("grok").is_none());
        let clear = ["--fallbacks", "none"];
        for missing in [3, 5] {
            let mut incomplete = args.clone();
            incomplete.drain(missing..missing + 2);
            assert!(summary_change(&[incomplete.as_slice(), &clear].concat()).is_none());
        }
        assert!(summary_change(&["off", "--fallbacks", "none"]).is_none());
    }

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
        let mut extra = on;
        extra[2] = "including-grok";
        assert_eq!(summary_change(&extra).unwrap()["source"], "including-grok");
        extra[2] = "any";
        assert!(summary_change(&extra).is_none());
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
}
