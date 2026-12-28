// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! GitHub's fixed API routes. A failed lookup cannot establish a negative
//! observation, including a 404 from a repository the login cannot see.
use super::*;
use serde_json::Value;
use tokio::time::{Instant, timeout};
use vapor_core::monitors::GithubRunObservation;

const UNAVAILABLE: &str = "GitHub did not return a reading. Check access and the target.";

pub(super) fn observe(state: &DaemonState, s: &Source) -> Reading {
    let t = s.target.as_str();
    let endpoint = match s.kind {
        Kind::GithubRun => {
            let (repo, id) = t.split_once('#').ok_or(INVALID)?;
            let poller = state.monitor_poller();
            let poll = match id.split_once('@') {
                None => {
                    poller.poll_github_run("github.com", repo, id.parse().map_err(|_| INVALID)?)
                }
                Some((id, attempt)) => poller.poll_github_attempt(
                    "github.com",
                    repo,
                    id.parse().map_err(|_| INVALID)?,
                    attempt.parse().map_err(|_| INVALID)?,
                ),
            };
            let observation = runtime()?
                .block_on(async { timeout(TIMEOUT, poll).await })
                .map_err(|_| UNAVAILABLE)?;
            return run(s, observation);
        }
        Kind::PullRequest => {
            let (repo, id) = t.split_once('#').ok_or(INVALID)?;
            format!("repos/{repo}/pulls/{id}")
        }
        Kind::Release => match t.split_once('@') {
            Some((repo, tag)) => format!("repos/{repo}/releases/tags/{tag}"),
            None => format!("repos/{t}/releases/latest"),
        },
        _ => return Err(INVALID),
    };
    let raw = runtime()?
        .block_on(crate::monitors::github_observation(
            &endpoint,
            Instant::now() + TIMEOUT,
        ))
        .ok_or(UNAVAILABLE)?;
    let value = serde_json::from_str(&raw).map_err(|_| UNAVAILABLE)?;
    interpret(s, &value)
}

pub(super) fn run(s: &Source, observation: GithubRunObservation) -> Reading {
    let GithubRunObservation::Poll { status, conclusion } = observation else {
        return Err(UNAVAILABLE);
    };
    if status == "completed" {
        let conclusion = conclusion.as_deref().ok_or(UNAVAILABLE)?;
        if !matches!(
            conclusion,
            "success"
                | "failure"
                | "cancelled"
                | "timed_out"
                | "neutral"
                | "skipped"
                | "action_required"
                | "stale"
                | "startup_failure"
        ) {
            return Err(UNAVAILABLE);
        }
        let mut result = reading(s, conclusion, true)?;
        result.summary = format!("GitHub run completed ({conclusion}).");
        return Ok(result);
    }
    if !matches!(
        status.as_str(),
        "requested" | "pending" | "queued" | "waiting" | "in_progress"
    ) {
        return Err(UNAVAILABLE);
    }
    let mut result = reading(s, &status, false)?;
    result.summary = format!("GitHub run status ({status}).");
    Ok(result)
}

pub(super) fn interpret(s: &Source, v: &Value) -> Reading {
    match s.kind {
        Kind::PullRequest => {
            let (_, number) = s.target.split_once('#').ok_or(INVALID)?;
            if v["number"].as_u64() != Some(number.parse().map_err(|_| INVALID)?) {
                return Err(UNAVAILABLE);
            }
            let state = match (v["state"].as_str(), v["merged"].as_bool()) {
                (Some("open"), Some(false)) => "open",
                (Some("closed"), Some(false)) => "closed",
                (Some("closed"), Some(true)) => "merged",
                _ => return Err(UNAVAILABLE),
            };
            let head = v["head"]["sha"].as_str().ok_or(UNAVAILABLE)?;
            let mut out = reading(s, state, state != "open")?;
            out.stamp = digest(format!("{state}:{head}").as_bytes());
            out.summary = format!("GitHub pull request is {state}.");
            Ok(out)
        }
        Kind::Release => {
            let tag = v["tag_name"]
                .as_str()
                .filter(|tag| !tag.is_empty())
                .ok_or(UNAVAILABLE)?;
            if s.target
                .split_once('@')
                .is_some_and(|(_, requested)| requested != tag)
            {
                return Err(UNAVAILABLE);
            }
            let published = !v["draft"].as_bool().ok_or(UNAVAILABLE)?;
            let id = v["id"].as_u64().ok_or(UNAVAILABLE)?;
            let mut out = reading(s, if published { tag } else { "draft" }, published)?;
            out.stamp = digest(format!("{id}:{published}:{tag}").as_bytes());
            Ok(out)
        }
        _ => Err(INVALID),
    }
}
