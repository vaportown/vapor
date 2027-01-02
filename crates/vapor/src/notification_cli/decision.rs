// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [queue.person-answers] Only the asking process reads local files.

use super::{Plan, only, request_id, split, value};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::Read;
use std::path::Path;
use vapor_notify::record::Decision;
use vapor_proto::home::{Comparison, DECISION_IMAGE_BYTES};

pub(super) fn plan(args: &[String]) -> Result<Plan, String> {
    let (words, flags) = split(args, &["--decision"])?;
    only(
        &flags,
        &[
            "--decision",
            "--choice",
            "--key",
            "--recommend",
            "--consequence",
            "--body",
            "--before",
            "--after",
            "--wait",
        ],
        "vapor ask --decision",
    )?;
    for (i, (flag, arg)) in flags.iter().enumerate() {
        if *flag != "--choice" && flags[..i].iter().any(|(f, _)| f == flag) {
            return Err(format!("Give {flag} once."));
        }
        if *flag != "--decision" && (arg.trim().is_empty() || arg.starts_with("--")) {
            return Err(format!("{flag} needs a value."));
        }
    }
    let title = words.join(" ");
    if title.trim().is_empty() || value(&flags, "--decision").is_none() {
        return Err("Write a question after `vapor ask --decision`.".into());
    }
    let required =
        |flag: &str| value(&flags, flag).ok_or_else(|| format!("Give {flag} with --decision."));
    let key = required("--key")?;
    let wait = value(&flags, "--wait")
        .map(|s| {
            s.parse::<u64>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or("--wait takes a positive number of seconds.")
        })
        .transpose()?;
    let mut decision = Decision {
        choices: flags
            .iter()
            .filter(|(f, _)| *f == "--choice")
            .map(|(_, option)| (*option).to_owned())
            .collect(),
        recommend: required("--recommend")?.to_owned(),
        consequence: required("--consequence")?.to_owned(),
        comparison: None,
    };
    decision.request()?;
    decision.comparison = match (value(&flags, "--before"), value(&flags, "--after")) {
        (None, None) => None,
        (Some(before), Some(after)) => Some(Comparison {
            before: png(before)?,
            after: png(after)?,
        }),
        _ => return Err("Give both --before and --after to compare two PNGs.".into()),
    };
    let body = json!({
        "request_id": request_id(), "key": key, "title": title,
        "body": value(&flags,"--body"), "decision":decision,
    });
    Ok(Plan::Ask(body, wait))
}

fn png(path: &str) -> Result<String, String> {
    let mut bytes = Vec::new();
    vapor_os::private_file::open_regular(Path::new(path))
        .and_then(|file| {
            file.take(DECISION_IMAGE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| "Use a readable regular file for each PNG.")?;
    if bytes.len() > DECISION_IMAGE_BYTES || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("Each image must be a PNG of up to 2 MiB.".into());
    }
    Ok(STANDARD.encode(bytes))
}

pub(super) fn requested(value: &Value) -> bool {
    value["info_requested"] == true
        && value["resolution"].is_null()
        && matches!(value["state"].as_str(), Some("open" | "acknowledged"))
        && value["text"].as_str().is_some_and(|s| !s.trim().is_empty())
}
