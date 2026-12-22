// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pull request URL parsing and validation for GitHub and GitHub Enterprise,
//! shared by `vapor land` and `vapor prs`.
//!
//! [`ForgeKind`] still names other hosts, so that records stored for them
//! load. Nothing here accepts a new one.

use serde::{Deserialize, Serialize};
use vapor_proto::ForgeKind;

/// A parsed pull request URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChangeRequest {
    pub forge: ForgeKind,
    /// Lowercase hostname, with `:443` if the URL names it.
    pub host: String,
    /// Lowercase `owner/repo`.
    pub repo: String,
    pub number: u64,
    pub url: String,
}

/// What `vapor land --forges` and `vapor prs forges` print.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeCoverageRow {
    pub forge: ForgeKind,
    pub display_name: &'static str,
    pub change_request_term: &'static str,
    pub auth_and_cli: &'static str,
    pub prs_track_and_watch: &'static str,
    pub prs_discovery: &'static str,
    pub prs_revivals_and_followups: &'static str,
    pub land_watch_and_checks: &'static str,
    pub land_failed_log_tail: &'static str,
    pub land_merge_and_recall: &'static str,
    pub self_hosted: &'static str,
}

/// The one host Vapor watches.
pub const FORGE_COVERAGE_MATRIX: &[ForgeCoverageRow] = &[ForgeCoverageRow {
    forge: ForgeKind::GitHub,
    display_name: "GitHub / Enterprise",
    change_request_term: "Pull request",
    auth_and_cli: "gh CLI with a login for the target host",
    prs_track_and_watch: "Pull request and review activity",
    prs_discovery: "Owner and author",
    prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
    land_watch_and_checks: "PR checks",
    land_failed_log_tail: "Actions job log when available",
    land_merge_and_recall: "Auto-merge with recall",
    self_hosted: "Enterprise Server",
}];

/// Validates a forge DNS hostname, rejecting IP literals, `localhost` / `.local`,
/// arbitrary non-443 ports, paths, credentials, control characters, leading
/// hyphens, or traversal sequences.
#[must_use]
pub fn valid_forge_host(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty() || host.len() > 253 || host.contains("..") {
        return false;
    }
    let hostname = match host.rsplit_once(':') {
        Some((h, p)) => {
            if p != "443" {
                return false;
            }
            h
        }
        None => host,
    };
    if hostname.is_empty()
        || hostname.starts_with(['.', '-'])
        || hostname.ends_with(['.', '-'])
        || !hostname.contains('.')
    {
        return false;
    }
    let lower = hostname.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.parse::<std::net::IpAddr>().is_ok()
    {
        return false;
    }
    if lower
        .split('.')
        .all(|label| !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    lower.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 100
        && seg != "."
        && seg != ".."
        && !seg.starts_with('-')
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Whether `repo` is a GitHub `owner/repo`. Always false for another host.
#[must_use]
pub fn valid_forge_repo(forge: ForgeKind, repo: &str) -> bool {
    let trimmed = repo.trim();
    forge.is_github()
        && trimmed.len() <= 300
        && trimmed
            .split_once('/')
            .is_some_and(|(owner, name)| valid_segment(owner) && valid_segment(name))
}

/// The host of a pull request: `forge_host`, or `github.com` when it is empty.
#[must_use]
pub fn effective_host(forge: ForgeKind, forge_host: &str) -> String {
    let trimmed = forge_host.trim();
    if trimmed.is_empty() {
        forge.default_host().to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// The HTTPS URL of a pull request.
#[must_use]
pub fn canonical_change_request_url(
    forge: ForgeKind,
    forge_host: &str,
    repo: &str,
    number: u64,
) -> String {
    let host = effective_host(forge, forge_host);
    let repo = repo.trim().to_ascii_lowercase();
    format!("https://{host}/{repo}/pull/{number}")
}

fn parse_positive_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|n| *n > 0)
}

/// Parses `https://<host>/<owner>/<repo>/pull/<number>`, with anything after
/// the number.
pub fn parse_change_request_url(
    raw: &str,
    forge_hint: Option<ForgeKind>,
) -> Result<ParsedChangeRequest, String> {
    let unsupported = || format!("not a GitHub pull request URL: `{raw}`");
    let path = raw
        .trim()
        .strip_prefix("https://")
        .ok_or_else(unsupported)?;
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let (host, path) = path.split_once('/').ok_or_else(unsupported)?;
    if !valid_forge_host(host) {
        return Err(format!("invalid host `{host}` in URL `{raw}`"));
    }
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let [owner, name, "pull", number, ..] = segments[..] else {
        return Err(unsupported());
    };
    let host = host.to_ascii_lowercase();
    let repo = format!("{owner}/{name}").to_ascii_lowercase();
    let number = parse_positive_u64(number).ok_or_else(unsupported)?;
    if !forge_hint.is_none_or(|hint| hint.is_github())
        || !valid_forge_repo(ForgeKind::GitHub, &repo)
    {
        return Err(unsupported());
    }
    let url = canonical_change_request_url(ForgeKind::GitHub, &host, &repo, number);
    Ok(ParsedChangeRequest {
        forge: ForgeKind::GitHub,
        host,
        repo,
        number,
        url,
    })
}

/// Parses a pull request URL, or `owner/repo#123` with optional `--forge` and
/// `--host` overrides.
pub fn parse_change_request_target(
    raw: &str,
    forge_hint: Option<ForgeKind>,
    host_hint: Option<&str>,
) -> Result<ParsedChangeRequest, String> {
    if forge_hint.is_some_and(|hint| !hint.is_github()) {
        return Err("Vapor watches pull requests on GitHub only".to_owned());
    }
    let host_hint = host_hint.map(str::trim).filter(|s| !s.is_empty());
    if raw.trim().starts_with("https://") || raw.trim().starts_with("http://") {
        let parsed = parse_change_request_url(raw, forge_hint)?;
        if let Some(host) = host_hint
            && !host.eq_ignore_ascii_case(&parsed.host)
        {
            return Err(format!(
                "URL host `{}` conflicts with --host `{host}`",
                parsed.host
            ));
        }
        return Ok(parsed);
    }
    let Some((repo, number)) = raw.rsplit_once('#') else {
        return Err(format!(
            "expected a GitHub pull request URL or `owner/repo#number`, got `{raw}`"
        ));
    };
    let number = parse_positive_u64(number)
        .ok_or_else(|| format!("invalid pull request number `{number}` in `{raw}`"))?;
    if let Some(host) = host_hint
        && !valid_forge_host(host)
    {
        return Err(format!("invalid --host `{host}`"));
    }
    let repo = repo.trim().to_ascii_lowercase();
    if !valid_forge_repo(ForgeKind::GitHub, &repo) {
        return Err(format!("invalid repository `{repo}`"));
    }
    let host = effective_host(ForgeKind::GitHub, host_hint.unwrap_or(""));
    let url = canonical_change_request_url(ForgeKind::GitHub, &host, &repo, number);
    Ok(ParsedChangeRequest {
        forge: ForgeKind::GitHub,
        host,
        repo,
        number,
        url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parses_github_and_enterprise_urls_and_shorthand() {
        let parsed =
            parse_change_request_url("https://GitHub.com/Acme/API/pull/7/files?w=1#top", None)
                .unwrap();
        assert_eq!(parsed.url, "https://github.com/acme/api/pull/7");
        assert_eq!((parsed.repo.as_str(), parsed.number), ("acme/api", 7));
        let enterprise =
            parse_change_request_target("acme/api#7", None, Some("git.corp.example")).unwrap();
        assert_eq!(enterprise.url, "https://git.corp.example/acme/api/pull/7");
    }

    #[test]
    fn refuses_other_hosts_and_malformed_input() {
        for url in [
            "https://gitlab.com/acme/api/-/merge_requests/7",
            "https://codeberg.org/acme/api/pulls/7",
            "https://bitbucket.org/acme/api/pull-requests/7",
            "https://dev.azure.com/a/b/_git/c/pullrequest/7",
            "https://reviews.freebsd.org/D48210",
            "http://github.com/acme/api/pull/7",
            "https://localhost/acme/api/pull/7",
            "https://github.com/acme/api/pull/0",
            "https://github.com/acme/api/issues/7",
        ] {
            assert!(parse_change_request_url(url, None).is_err(), "{url}");
        }
        assert!(parse_change_request_target("acme/sub/api!7", None, None).is_err());
        assert!(parse_change_request_target("acme/api#7", Some(ForgeKind::GitLab), None).is_err());
        assert!(!valid_forge_repo(ForgeKind::GitLab, "acme/api"));
    }

    proptest! {
        #[test]
        fn canonical_urls_round_trip(num in 1u64..1_000_000, repo in "[a-z0-9]{1,20}/[a-z0-9]{1,20}") {
            let url = canonical_change_request_url(ForgeKind::GitHub, "", &repo, num);
            let parsed = parse_change_request_url(&url, None).unwrap();
            prop_assert_eq!(parsed.repo, repo);
            prop_assert_eq!(parsed.number, num);
            prop_assert_eq!(parsed.url, url);
        }

        #[test]
        fn no_input_panics(raw in ".{0,200}") {
            let _ = parse_change_request_url(&raw, None);
            let _ = parse_change_request_target(&raw, None, Some(&raw));
        }
    }
}
