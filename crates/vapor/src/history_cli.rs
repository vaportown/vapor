// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use crate::client::{DEFAULT_DAEMON_URL, VaporClient, encode_path_segment};
use std::io::Read;
use std::path::PathBuf;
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
        .args([
            "-I",
            "-c",
            include_str!("../../../scripts/backfill-prompt-history.py"),
            "--trail",
        ])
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

pub(crate) async fn run(args: &[String]) -> Result<i32, String> {
    let usage = "usage: vapor history (prompts|chapters) --query-stdin | embed --next-batch | (plan|apply) --batch-stdin | import --after SECONDS [--before SECONDS] [--refresh-changed-sources] [--apply] | forget SESSION_ID";
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if args.as_slice() == ["import", "--help"] {
        println!("{IMPORT_HELP}");
        return Ok(0);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("HOME is not set")?;
    // The person's local token must never be sent to an endpoint chosen by input.
    if std::env::var("VAPOR_DAEMON_URL")
        .is_ok_and(|v| v.trim_end_matches('/') != DEFAULT_DAEMON_URL)
    {
        return Err("Prompt history runs on the default local Vapor host".into());
    }
    if ["VAPOR_SESSION_TOKEN", "VAPOR_SESSION_ID", "VAPOR_TASK_ID"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err("Prompt history requires the person's local client".into());
    }
    if let ["import", options @ ..] = args.as_slice() {
        return run_import(options);
    }
    let client = VaporClient::new(DEFAULT_DAEMON_URL, None)?;
    let person = || crate::trigger_cli::write_token(true, None, None, Some(&home));
    let answer = match args.as_slice() {
        [mode @ ("prompts" | "chapters"), "--query-stdin"] => {
            let request: serde_json::Value =
                serde_json::from_slice(&input(8192)?).map_err(|_| "Invalid history query")?;
            if *mode == "chapters" {
                let query: vapor_proto::chapters::ChapterQuery =
                    serde_json::from_value(request.clone()).map_err(|_| "Invalid chapter query")?;
                if !query.valid() {
                    return Err("Invalid chapter query".into());
                }
            } else {
                let parsed: history::Query =
                    serde_json::from_value(request.clone()).map_err(|_| "Invalid history query")?;
                parsed.validate().map_err(|_| "Invalid history query")?;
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
            client
                .actor_request(
                    "GET",
                    &format!("/v1/history/{mode}?{}", pairs.join("&")),
                    None,
                    None,
                    None,
                    person,
                )
                .await?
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
