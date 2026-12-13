// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure multi-forge change-request URL parsing, validation, and canonical
//! Forge Coverage Matrix shared by `vapor land` and `vapor prs`.

use serde::{Deserialize, Serialize};
use vapor_proto::ForgeKind;

/// Parsed change request (pull request, merge request, patchset, change, or revision)
/// from any supported forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedChangeRequest {
    pub forge: ForgeKind,
    /// Lowercase hostname (with optional `:port`), e.g. `github.com`, `gitlab.com`,
    /// `git.corp.example`, `bitbucket.org`, `codeberg.org`, `dev.azure.com`,
    /// `lists.sr.ht`, `android-review.googlesource.com`, `reviews.freebsd.org`,
    /// `tangled.org`, `us-east-1.console.aws.amazon.com`.
    pub host: String,
    /// Canonical lowercase repository path:
    /// - GitHub / Bitbucket / Forgejo: `owner/repo`
    /// - GitLab: `group/(subgroup/)*project`
    /// - Azure DevOps: `org/project/repo`
    /// - SourceHut: `~owner/list`
    /// - Gerrit: `project` (1..=20 segments)
    /// - Phabricator / Phorge: `differential` (or `org/repo`)
    /// - Tangled: `@handle/repo`
    /// - AWS CodeCommit: `region/repo` (or `repo`)
    pub repo: String,
    pub number: u64,
    pub url: String,
}

/// Machine-readable row of Vapor's Forge Coverage Matrix across every PR/MR surface.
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

/// Canonical coverage matrix for all supported git forges across Vapor's PR/MR surfaces.
pub const FORGE_COVERAGE_MATRIX: &[ForgeCoverageRow] = &[
    ForgeCoverageRow {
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
    },
    ForgeCoverageRow {
        forge: ForgeKind::GitLab,
        display_name: "GitLab",
        change_request_term: "Merge request",
        auth_and_cli: "GITLAB_TOKEN or GL_TOKEN. glab can supply GET requests only.",
        prs_track_and_watch: "Merge request, including nested groups",
        prs_discovery: "Group and author",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Head pipeline jobs",
        land_failed_log_tail: "No excerpt. Open the job on GitLab.",
        land_merge_and_recall: "Auto-merge with recall",
        self_hosted: "Self-managed",
    },
    ForgeCoverageRow {
        forge: ForgeKind::Bitbucket,
        display_name: "Bitbucket",
        change_request_term: "Pull request",
        auth_and_cli: "BITBUCKET_TOKEN (bearer) or BITBUCKET_USERNAME and BITBUCKET_APP_PASSWORD (Basic)",
        prs_track_and_watch: "Pull request via Cloud or Data Center REST",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "PR or commit statuses",
        land_failed_log_tail: "No excerpt. Open the status on the forge.",
        land_merge_and_recall: "Direct merge, no recall",
        self_hosted: "Data Center",
    },
    ForgeCoverageRow {
        forge: ForgeKind::Forgejo,
        display_name: "Forgejo / Gitea / Codeberg",
        change_request_term: "Pull request",
        auth_and_cli: "FORGEJO_TOKEN or GITEA_TOKEN. Public reads may work without a token.",
        prs_track_and_watch: "Pull request and head status",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Combined commit status",
        land_failed_log_tail: "No excerpt. Open the status on the forge.",
        land_merge_and_recall: "Direct merge, no recall",
        self_hosted: "Forgejo or Gitea",
    },
    ForgeCoverageRow {
        forge: ForgeKind::AzureDevOps,
        display_name: "Azure DevOps Repos",
        change_request_term: "Pull request",
        auth_and_cli: "AZURE_DEVOPS_EXT_PAT or AZDO_PAT. az can inspect a pull request for prs only.",
        prs_track_and_watch: "Pull request, threads, and statuses via REST",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "PR statuses",
        land_failed_log_tail: "No excerpt. Open the status on the forge.",
        land_merge_and_recall: "Auto-complete with recall",
        self_hosted: "Server REST 7.1",
    },
    ForgeCoverageRow {
        forge: ForgeKind::SourceHut,
        display_name: "SourceHut (sr.ht)",
        change_request_term: "Patchset",
        auth_and_cli: "SRHT_TOKEN or SOURCEHUT_TOKEN",
        prs_track_and_watch: "Emailed patchset via GraphQL",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Patchset, no build rows",
        land_failed_log_tail: "No build log",
        land_merge_and_recall: "Watch only (apply locally)",
        self_hosted: "Compatible list server",
    },
    ForgeCoverageRow {
        forge: ForgeKind::Gerrit,
        display_name: "Gerrit Code Review",
        change_request_term: "Change",
        auth_and_cli: "GERRIT_TOKEN or GERRIT_USER and GERRIT_PASSWORD. Public reads depend on the server.",
        prs_track_and_watch: "Change and current revision",
        prs_discovery: "Project or owner",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Checks and Verified",
        land_failed_log_tail: "No excerpt. Open the check on the forge.",
        land_merge_and_recall: "Submit revision, no recall",
        self_hosted: "Gerrit server",
    },
    ForgeCoverageRow {
        forge: ForgeKind::Phabricator,
        display_name: "Phabricator / Phorge",
        change_request_term: "Revision",
        auth_and_cli: "CONDUIT_TOKEN or PHABRICATOR_TOKEN on an approved host",
        prs_track_and_watch: "Differential revision via Conduit",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Harbormaster builds",
        land_failed_log_tail: "No excerpt. Open the Harbormaster build.",
        land_merge_and_recall: "Watch only (land locally)",
        self_hosted: "Phabricator or Phorge",
    },
    ForgeCoverageRow {
        forge: ForgeKind::Tangled,
        display_name: "Tangled (ATProto)",
        change_request_term: "Pull request",
        auth_and_cli: "TANGLED_TOKEN. Public reads may work without a token.",
        prs_track_and_watch: "Pull request via XRPC",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Spindle checks",
        land_failed_log_tail: "No excerpt. Open the check on the forge.",
        land_merge_and_recall: "Watch only (merge on knot)",
        self_hosted: "Custom appview",
    },
    ForgeCoverageRow {
        forge: ForgeKind::CodeCommit,
        display_name: "AWS CodeCommit",
        change_request_term: "Pull request",
        auth_and_cli: "aws CLI with access to the repository and region",
        prs_track_and_watch: "Pull request via aws codecommit",
        prs_discovery: "Explicit target",
        prs_revivals_and_followups: "Saved alerts and post-merge follow-ups",
        land_watch_and_checks: "Approval rules",
        land_failed_log_tail: "No build log. Check approval rules in CodeCommit.",
        land_merge_and_recall: "Direct merge, no recall",
        self_hosted: "AWS regions only",
    },
];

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

fn valid_aws_region(raw: &str) -> bool {
    raw.len() >= 4
        && raw.len() <= 32
        && raw.contains('-')
        && !raw.starts_with('-')
        && !raw.ends_with('-')
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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

/// Validates a repository path for `forge`:
/// - GitHub / Bitbucket / Forgejo: `owner/repo` (2 segments)
/// - GitLab: `group/(subgroup/)*project` (2..=20 segments)
/// - Azure DevOps: `org/project/repo` (3 segments)
/// - SourceHut: `~owner/list` (2 segments; first starts with `~`)
/// - Gerrit: `project` (1..=20 segments)
/// - Phabricator / Phorge: `differential` or `org/repo` (1..=3 segments)
/// - Tangled: `@handle/repo` (2 segments; first starts with `@`)
/// - AWS CodeCommit: `region/repo` or `repo` (1..=2 segments)
#[must_use]
pub fn valid_forge_repo(forge: ForgeKind, repo: &str) -> bool {
    let trimmed = repo.trim();
    if trimmed.is_empty()
        || trimmed.len() > 300
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
    {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    match forge {
        ForgeKind::GitHub | ForgeKind::Bitbucket | ForgeKind::Forgejo => {
            parts.len() == 2 && parts.into_iter().all(valid_segment)
        }
        ForgeKind::GitLab => {
            (2..=20).contains(&parts.len()) && parts.into_iter().all(valid_segment)
        }
        ForgeKind::AzureDevOps => parts.len() == 3 && parts.into_iter().all(valid_segment),
        ForgeKind::SourceHut => {
            parts.len() == 2
                && parts[0].strip_prefix('~').is_some_and(valid_segment)
                && valid_segment(parts[1])
        }
        ForgeKind::Gerrit => {
            (1..=20).contains(&parts.len()) && parts.into_iter().all(valid_segment)
        }
        ForgeKind::Phabricator => {
            (1..=3).contains(&parts.len()) && parts.into_iter().all(valid_segment)
        }
        ForgeKind::Tangled => {
            parts.len() == 2
                && parts[0].strip_prefix('@').is_some_and(valid_segment)
                && valid_segment(parts[1])
        }
        ForgeKind::CodeCommit => {
            (1..=2).contains(&parts.len()) && parts.into_iter().all(valid_segment)
        }
    }
}

/// Returns the effective lowercase host for `(forge, forge_host)`.
#[must_use]
pub fn effective_host(forge: ForgeKind, forge_host: &str) -> String {
    let trimmed = forge_host.trim();
    if trimmed.is_empty() {
        forge.default_host().to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// Builds the canonical HTTPS URL for a change request on `forge`.
#[must_use]
pub fn canonical_change_request_url(
    forge: ForgeKind,
    forge_host: &str,
    repo: &str,
    number: u64,
) -> String {
    let host = effective_host(forge, forge_host);
    let repo_lc = repo.trim().to_ascii_lowercase();
    match forge {
        ForgeKind::GitHub => format!("https://{host}/{repo_lc}/pull/{number}"),
        ForgeKind::GitLab => format!("https://{host}/{repo_lc}/-/merge_requests/{number}"),
        ForgeKind::Bitbucket => {
            if host == "bitbucket.org" {
                format!("https://{host}/{repo_lc}/pull-requests/{number}")
            } else if let Some((project, name)) = repo_lc.split_once('/') {
                format!("https://{host}/projects/{project}/repos/{name}/pull-requests/{number}")
            } else {
                format!("https://{host}/{repo_lc}/pull-requests/{number}")
            }
        }
        ForgeKind::Forgejo => format!("https://{host}/{repo_lc}/pulls/{number}"),
        ForgeKind::AzureDevOps => {
            let mut parts = repo_lc.splitn(3, '/');
            let org = parts.next().unwrap_or("");
            let project = parts.next().unwrap_or("");
            let name = parts.next().unwrap_or("");
            format!("https://{host}/{org}/{project}/_git/{name}/pullrequest/{number}")
        }
        ForgeKind::SourceHut => format!("https://{host}/{repo_lc}/patches/{number}"),
        ForgeKind::Gerrit => format!("https://{host}/c/{repo_lc}/+/{number}"),
        ForgeKind::Phabricator => format!("https://{host}/D{number}"),
        ForgeKind::Tangled => format!("https://{host}/{repo_lc}/pulls/{number}"),
        ForgeKind::CodeCommit => {
            if let Some((region, name)) = repo_lc.split_once('/') {
                let effective = if forge_host.trim().is_empty() || host == "console.aws.amazon.com"
                {
                    format!("{region}.console.aws.amazon.com")
                } else {
                    host
                };
                format!(
                    "https://{effective}/codesuite/codecommit/repositories/{name}/pull-requests/{number}"
                )
            } else {
                format!(
                    "https://{host}/codesuite/codecommit/repositories/{repo_lc}/pull-requests/{number}"
                )
            }
        }
    }
}

fn parse_positive_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || raw.len() > 10 || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|n| *n > 0)
}

/// Infers `ForgeKind` from a well-known SaaS host name, if recognized.
#[must_use]
pub fn infer_forge_from_host(host: &str) -> Option<ForgeKind> {
    let lc = host.trim().to_ascii_lowercase();
    if lc == "github.com" {
        Some(ForgeKind::GitHub)
    } else if lc == "gitlab.com" || lc.starts_with("gitlab.") {
        Some(ForgeKind::GitLab)
    } else if lc == "bitbucket.org" || lc.starts_with("bitbucket.") {
        Some(ForgeKind::Bitbucket)
    } else if lc == "codeberg.org"
        || lc.starts_with("forgejo.")
        || lc.starts_with("gitea.")
        || lc.starts_with("gogs.")
    {
        Some(ForgeKind::Forgejo)
    } else if lc == "dev.azure.com" || lc.ends_with(".visualstudio.com") {
        Some(ForgeKind::AzureDevOps)
    } else if lc == "sr.ht" || lc == "src.ht" || lc.ends_with(".sr.ht") || lc.ends_with(".src.ht") {
        Some(ForgeKind::SourceHut)
    } else if lc.ends_with(".googlesource.com") || lc.starts_with("gerrit.") {
        Some(ForgeKind::Gerrit)
    } else if lc.starts_with("phabricator.")
        || lc.starts_with("phorge.")
        || lc == "reviews.freebsd.org"
        || lc == "reviews.llvm.org"
    {
        Some(ForgeKind::Phabricator)
    } else if lc == "tangled.org" || lc == "tangled.sh" || lc.ends_with(".tangled.org") {
        Some(ForgeKind::Tangled)
    } else if lc == "console.aws.amazon.com"
        || lc.ends_with(".console.aws.amazon.com")
        || (lc.starts_with("git-codecommit.") && lc.ends_with(".amazonaws.com"))
    {
        Some(ForgeKind::CodeCommit)
    } else {
        None
    }
}

/// Parses an HTTPS change-request URL from any supported forge
/// (GitHub/GHE, GitLab/self-hosted with nested subgroups, Bitbucket Cloud/DC,
/// Forgejo/Gitea/Codeberg, Azure DevOps, SourceHut `sr.ht`, Gerrit,
/// Phabricator/Phorge Differential, Tangled, or AWS CodeCommit).
pub fn parse_change_request_url(
    raw: &str,
    forge_hint: Option<ForgeKind>,
) -> Result<ParsedChangeRequest, String> {
    let trimmed = raw.trim();
    let Some(after_scheme) = trimmed.strip_prefix("https://") else {
        return Err(format!(
            "change request URL must start with `https://`, got `{raw}`"
        ));
    };
    let (before_frag, fragment) = match after_scheme.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (after_scheme, None),
    };
    let (without_query, query) = match before_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (before_frag, None),
    };
    let Some((raw_host, raw_path)) = without_query.split_once('/') else {
        return Err(format!("missing path in change request URL `{raw}`"));
    };
    if !valid_forge_host(raw_host) {
        return Err(format!("invalid host `{raw_host}` in URL `{raw}`"));
    }
    let host = raw_host.to_ascii_lowercase();
    let segments: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();

    // 1. AWS CodeCommit:
    //    https://<region>.console.aws.amazon.com/codesuite/codecommit/repositories/<repo>/pull-requests/<n>
    //    https://console.aws.amazon.com/codesuite/codecommit/repositories/<repo>/pull-requests/<n>?region=<region>
    if segments.len() >= 6
        && segments[0] == "codesuite"
        && segments[1] == "codecommit"
        && segments[2] == "repositories"
        && segments[4] == "pull-requests"
        && let Some(number) = parse_positive_u64(segments[5])
    {
        let repo_name = segments[3].to_ascii_lowercase();
        let region_from_host = host.strip_suffix(".console.aws.amazon.com");
        let region_from_query = query.and_then(|q| {
            q.split('&')
                .find_map(|pair| pair.strip_prefix("region="))
                .map(str::to_ascii_lowercase)
        });
        let region = region_from_host.map(str::to_owned).or(region_from_query);
        let (norm_host, repo) = match region {
            Some(r) if valid_aws_region(&r) => (
                format!("{r}.console.aws.amazon.com"),
                format!("{r}/{repo_name}"),
            ),
            Some(_) => return Err(format!("invalid AWS region in CodeCommit URL `{raw}`")),
            None => (host.clone(), repo_name),
        };
        if valid_forge_repo(ForgeKind::CodeCommit, &repo) {
            let url =
                canonical_change_request_url(ForgeKind::CodeCommit, &norm_host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::CodeCommit,
                host: norm_host,
                repo,
                number,
                url,
            });
        }
    }

    // 2. Azure DevOps:
    //    https://dev.azure.com/<org>/<project>/_git/<repo>/pullrequest/<n>
    //    https://<org>.visualstudio.com/<project>/_git/<repo>/pullrequest/<n>
    if let Some(git_idx) = segments.iter().position(|s| *s == "_git")
        && segments.len() >= git_idx + 4
        && segments[git_idx + 2].eq_ignore_ascii_case("pullrequest")
        && let Some(number) = parse_positive_u64(segments[git_idx + 3])
    {
        let repo_name = segments[git_idx + 1];
        let parsed_ado = if let Some(vs_org) = host.strip_suffix(".visualstudio.com")
            && git_idx == 1
        {
            Some(("dev.azure.com".to_owned(), vs_org, segments[0]))
        } else if git_idx == 2 {
            Some((host.clone(), segments[0], segments[1]))
        } else {
            None
        };
        if let Some((norm_host, org, project)) = parsed_ado {
            let repo = format!("{org}/{project}/{repo_name}").to_ascii_lowercase();
            if valid_forge_repo(ForgeKind::AzureDevOps, &repo) {
                let url =
                    canonical_change_request_url(ForgeKind::AzureDevOps, &norm_host, &repo, number);
                return Ok(ParsedChangeRequest {
                    forge: ForgeKind::AzureDevOps,
                    host: norm_host,
                    repo,
                    number,
                    url,
                });
            }
        }
    }

    // 3. GitLab:
    //    https://<host>/<group>[/<subgroup>...]/<project>/-/merge_requests/<n>
    //    or legacy https://<host>/<group>[/<subgroup>...]/<project>/merge_requests/<n>
    if let Some(mr_idx) = segments.iter().rposition(|s| *s == "merge_requests") {
        let repo_end = if mr_idx > 0 && segments[mr_idx - 1] == "-" {
            mr_idx - 1
        } else {
            mr_idx
        };
        if repo_end >= 2
            && segments.len() > mr_idx + 1
            && let Some(number) = parse_positive_u64(segments[mr_idx + 1])
        {
            let repo = segments[..repo_end].join("/").to_ascii_lowercase();
            if valid_forge_repo(ForgeKind::GitLab, &repo) {
                let url = canonical_change_request_url(ForgeKind::GitLab, &host, &repo, number);
                return Ok(ParsedChangeRequest {
                    forge: ForgeKind::GitLab,
                    host,
                    repo,
                    number,
                    url,
                });
            }
        }
    }

    // 4. SourceHut (sr.ht):
    //    https://lists.sr.ht/~<owner>/<list>/patches/<n>
    if segments.len() >= 4
        && segments[0].starts_with('~')
        && segments[2] == "patches"
        && let Some(number) = parse_positive_u64(segments[3])
    {
        let repo = format!("{}/{}", segments[0], segments[1]).to_ascii_lowercase();
        if valid_forge_repo(ForgeKind::SourceHut, &repo) {
            let url = canonical_change_request_url(ForgeKind::SourceHut, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::SourceHut,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 5. Gerrit Code Review:
    //    https://<host>/c/<project>/+/<n>[/<patchset>]
    //    or legacy https://<host>/c/<n>[/<patchset>] / https://<host>/#/c/<n>
    if segments.first().copied() == Some("c") {
        if let Some(plus_idx) = segments.iter().position(|s| *s == "+") {
            if plus_idx >= 2
                && segments.len() > plus_idx + 1
                && let Some(number) = parse_positive_u64(segments[plus_idx + 1])
            {
                let repo = segments[1..plus_idx].join("/").to_ascii_lowercase();
                if valid_forge_repo(ForgeKind::Gerrit, &repo) {
                    let url = canonical_change_request_url(ForgeKind::Gerrit, &host, &repo, number);
                    return Ok(ParsedChangeRequest {
                        forge: ForgeKind::Gerrit,
                        host,
                        repo,
                        number,
                        url,
                    });
                }
            }
        } else if (segments.len() == 2
            || (segments.len() == 3 && parse_positive_u64(segments[2]).is_some()))
            && let Some(number) = parse_positive_u64(segments[1])
        {
            let repo = "change".to_owned();
            let url = canonical_change_request_url(ForgeKind::Gerrit, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::Gerrit,
                host,
                repo,
                number,
                url,
            });
        }
    }
    if segments.is_empty()
        && let Some(frag) = fragment
        && let Some(rest) = frag.strip_prefix("/c/")
    {
        let frag_segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
        if let Some(first) = frag_segs.first()
            && let Some(number) = parse_positive_u64(first)
        {
            let repo = "change".to_owned();
            let url = canonical_change_request_url(ForgeKind::Gerrit, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::Gerrit,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 6. Tangled (ATProto git forge):
    //    https://tangled.org/@<handle>/<repo>/pulls/<n>
    if segments.len() >= 4
        && segments[0].starts_with('@')
        && segments[2] == "pulls"
        && let Some(number) = parse_positive_u64(segments[3])
    {
        let repo = format!("{}/{}", segments[0], segments[1]).to_ascii_lowercase();
        if valid_forge_repo(ForgeKind::Tangled, &repo) {
            let url = canonical_change_request_url(ForgeKind::Tangled, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::Tangled,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 7. Bitbucket:
    //    Cloud: https://bitbucket.org/<workspace>/<repo>/pull-requests/<n>
    //    Data Center: https://<host>/projects/<project>/repos/<repo>/pull-requests/<n>
    if let Some(pr_idx) = segments.iter().rposition(|s| *s == "pull-requests")
        && segments.len() > pr_idx + 1
        && let Some(number) = parse_positive_u64(segments[pr_idx + 1])
    {
        let repo = if pr_idx == 2 {
            Some(format!("{}/{}", segments[0], segments[1]).to_ascii_lowercase())
        } else if pr_idx == 4 && segments[0] == "projects" && segments[2] == "repos" {
            Some(format!("{}/{}", segments[1], segments[3]).to_ascii_lowercase())
        } else {
            None
        };
        if let Some(repo) = repo
            && valid_forge_repo(ForgeKind::Bitbucket, &repo)
        {
            let url = canonical_change_request_url(ForgeKind::Bitbucket, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::Bitbucket,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 8. Forgejo / Gitea / Codeberg:
    //    https://<host>/<owner>/<repo>/pulls/<n>
    if segments.len() >= 4
        && segments[2] == "pulls"
        && let Some(number) = parse_positive_u64(segments[3])
    {
        let repo = format!("{}/{}", segments[0], segments[1]).to_ascii_lowercase();
        if valid_forge_repo(ForgeKind::Forgejo, &repo) {
            let url = canonical_change_request_url(ForgeKind::Forgejo, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::Forgejo,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 9. GitHub / GitHub Enterprise:
    //    https://<host>/<owner>/<repo>/pull/<n>
    if segments.len() >= 4
        && segments[2] == "pull"
        && let Some(number) = parse_positive_u64(segments[3])
    {
        let repo = format!("{}/{}", segments[0], segments[1]).to_ascii_lowercase();
        let forge = match forge_hint {
            Some(ForgeKind::GitHub) | None => ForgeKind::GitHub,
            Some(other) => other,
        };
        if forge == ForgeKind::GitHub && valid_forge_repo(ForgeKind::GitHub, &repo) {
            let url = canonical_change_request_url(ForgeKind::GitHub, &host, &repo, number);
            return Ok(ParsedChangeRequest {
                forge: ForgeKind::GitHub,
                host,
                repo,
                number,
                url,
            });
        }
    }

    // 10. Phabricator / Phorge Differential:
    //     https://<host>/D<n> (only on Phabricator or unrecognized self-hosted hosts,
    //     so unrelated hosts like github.com/D123 are not misclassified).
    let phab_host_ok = forge_hint == Some(ForgeKind::Phabricator)
        || matches!(
            infer_forge_from_host(&host),
            None | Some(ForgeKind::Phabricator)
        );
    if phab_host_ok
        && segments.len() == 1
        && let Some(num_part) = segments[0]
            .strip_prefix('D')
            .or_else(|| segments[0].strip_prefix('d'))
        && let Some(number) = parse_positive_u64(num_part)
    {
        let repo = "differential".to_owned();
        let url = canonical_change_request_url(ForgeKind::Phabricator, &host, &repo, number);
        return Ok(ParsedChangeRequest {
            forge: ForgeKind::Phabricator,
            host,
            repo,
            number,
            url,
        });
    }

    Err(format!(
        "unsupported or invalid change request URL `{raw}` (supported: GitHub, GitLab, Bitbucket, Forgejo/Gitea/Codeberg, Azure DevOps, SourceHut, Gerrit, Phabricator/Phorge, Tangled, AWS CodeCommit)"
    ))
}

/// Parses either a full HTTPS URL from any supported forge OR shorthand
/// (`owner/repo#123`, or `group/sub/project!42` for GitLab) using optional
/// `--forge` and `--host` overrides.
pub fn parse_change_request_target(
    raw: &str,
    forge_hint: Option<ForgeKind>,
    host_hint: Option<&str>,
) -> Result<ParsedChangeRequest, String> {
    if raw.trim().starts_with("https://") || raw.trim().starts_with("http://") {
        let parsed = parse_change_request_url(raw, forge_hint)?;
        if let Some(hint) = forge_hint
            && hint != parsed.forge
        {
            return Err(format!(
                "URL is a {} URL, which conflicts with --forge {}",
                parsed.forge.as_str(),
                hint.as_str()
            ));
        }
        if let Some(host) = host_hint.map(str::trim).filter(|s| !s.is_empty())
            && !host.eq_ignore_ascii_case(&parsed.host)
        {
            return Err(format!(
                "URL host `{}` conflicts with --host `{host}`",
                parsed.host
            ));
        }
        return Ok(parsed);
    }

    let (repo_part, num_part, implied_gitlab) = if let Some((repo, num)) = raw.rsplit_once('!') {
        (repo, num, true)
    } else if let Some((repo, num)) = raw.rsplit_once('#') {
        (repo, num, false)
    } else {
        return Err(format!(
            "expected a GitHub/GitLab/Bitbucket/Forgejo/Azure DevOps URL or `owner/repo#number`, got `{raw}`"
        ));
    };

    let number = parse_positive_u64(num_part)
        .ok_or_else(|| format!("invalid pull/merge request number `{num_part}` in `{raw}`"))?;
    let host_from_hint = host_hint.map(str::trim).filter(|s| !s.is_empty());
    if let Some(h) = host_from_hint
        && !valid_forge_host(h)
    {
        return Err(format!("invalid --host `{h}`"));
    }
    let forge = forge_hint
        .or_else(|| host_from_hint.and_then(infer_forge_from_host))
        .unwrap_or_else(|| {
            if implied_gitlab {
                ForgeKind::GitLab
            } else if repo_part.trim().starts_with('~') {
                ForgeKind::SourceHut
            } else if repo_part.trim().starts_with('@') {
                ForgeKind::Tangled
            } else {
                ForgeKind::GitHub
            }
        });
    let repo = repo_part.trim().to_ascii_lowercase();
    if !valid_forge_repo(forge, &repo) {
        return Err(format!(
            "invalid repository path `{repo_part}` for forge `{}`",
            forge.as_str()
        ));
    }
    let host = effective_host(forge, host_from_hint.unwrap_or(""));
    let url = canonical_change_request_url(forge, &host, &repo, number);
    Ok(ParsedChangeRequest {
        forge,
        host,
        repo,
        number,
        url,
    })
}

/// Parses a git remote URL (`git@host:owner/repo.git` or `https://host/owner/repo.git`)
/// to detect `(ForgeKind, host, repo)` for the current repository.
#[must_use]
pub fn parse_git_remote(remote: &str) -> Option<(ForgeKind, String, String)> {
    let trimmed = remote.trim();
    let (host, path) = if let Some(rest) = trimmed.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        (host, path)
    } else if let Some(rest) = trimmed.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        (host, path)
    } else if let Some((_, after_at)) = trimmed.split_once('@') {
        after_at.split_once(':')?
    } else {
        return None;
    };
    if !valid_forge_host(host) {
        return None;
    }
    let host_lc = host.to_ascii_lowercase();
    let clean_path = path
        .trim_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path.trim_matches('/'));

    // Azure DevOps remote: https://dev.azure.com/org/project/_git/repo or ssh.dev.azure.com:v3/org/project/repo
    if host_lc == "ssh.dev.azure.com" {
        let parts: Vec<&str> = clean_path.split('/').collect();
        if parts.len() == 4 && parts[0] == "v3" {
            let repo = format!("{}/{}/{}", parts[1], parts[2], parts[3]).to_ascii_lowercase();
            if valid_forge_repo(ForgeKind::AzureDevOps, &repo) {
                return Some((ForgeKind::AzureDevOps, "dev.azure.com".into(), repo));
            }
        }
        return None;
    }
    if clean_path.contains("/_git/") {
        let parts: Vec<&str> = clean_path.split('/').collect();
        if parts.len() == 4 && parts[2] == "_git" {
            let repo = format!("{}/{}/{}", parts[0], parts[1], parts[3]).to_ascii_lowercase();
            if valid_forge_repo(ForgeKind::AzureDevOps, &repo) {
                return Some((ForgeKind::AzureDevOps, host_lc, repo));
            }
        }
        return None;
    }

    // AWS CodeCommit remote: https://git-codecommit.<region>.amazonaws.com/v1/repos/<repo>
    if let Some(rest) = host_lc.strip_prefix("git-codecommit.")
        && let Some(region) = rest.strip_suffix(".amazonaws.com")
    {
        let parts: Vec<&str> = clean_path.split('/').collect();
        if parts.len() == 3 && parts[0] == "v1" && parts[1] == "repos" {
            let repo = format!("{region}/{}", parts[2]).to_ascii_lowercase();
            if valid_forge_repo(ForgeKind::CodeCommit, &repo) {
                return Some((
                    ForgeKind::CodeCommit,
                    format!("{region}.console.aws.amazon.com"),
                    repo,
                ));
            }
        }
        return None;
    }

    // SourceHut remote: git@git.sr.ht:~owner/repo or https://git.sr.ht/~owner/repo
    if host_lc == "git.sr.ht" || host_lc.starts_with("git.") && host_lc.ends_with(".sr.ht") {
        let lists_host = host_lc.replacen("git.", "lists.", 1);
        let repo = clean_path.to_ascii_lowercase();
        if valid_forge_repo(ForgeKind::SourceHut, &repo) {
            return Some((ForgeKind::SourceHut, lists_host, repo));
        }
        return None;
    }

    // GoogleSource / Gerrit remote: https://go.googlesource.com/go
    if let Some(prefix) = host_lc.strip_suffix(".googlesource.com") {
        let review_host = if prefix.ends_with("-review") {
            host_lc
        } else {
            format!("{prefix}-review.googlesource.com")
        };
        let repo = clean_path.to_ascii_lowercase();
        if valid_forge_repo(ForgeKind::Gerrit, &repo) {
            return Some((ForgeKind::Gerrit, review_host, repo));
        }
        return None;
    }

    let forge = infer_forge_from_host(&host_lc)?;
    let repo = clean_path.to_ascii_lowercase();
    if valid_forge_repo(forge, &repo) {
        Some((forge, host_lc, repo))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn parses_every_supported_forge_url_and_self_hosted_variants() {
        let gh =
            parse_change_request_url("https://github.com/Vaportown/Vapor/pull/295/files", None)
                .unwrap();
        assert_eq!(gh.forge, ForgeKind::GitHub);
        assert_eq!(gh.host, "github.com");
        assert_eq!(gh.repo, "vaportown/vapor");
        assert_eq!(gh.number, 295);
        assert_eq!(gh.url, "https://github.com/vaportown/vapor/pull/295");

        let ghe =
            parse_change_request_url("https://git.corp.example/team/svc/pull/12", None).unwrap();
        assert_eq!(ghe.forge, ForgeKind::GitHub);
        assert_eq!(ghe.host, "git.corp.example");
        assert_eq!(ghe.repo, "team/svc");
        assert_eq!(ghe.number, 12);

        let gl = parse_change_request_url(
            "https://gitlab.com/acme/platform/core/api/-/merge_requests/88?tab=diffs",
            None,
        )
        .unwrap();
        assert_eq!(gl.forge, ForgeKind::GitLab);
        assert_eq!(gl.host, "gitlab.com");
        assert_eq!(gl.repo, "acme/platform/core/api");
        assert_eq!(gl.number, 88);
        assert_eq!(
            gl.url,
            "https://gitlab.com/acme/platform/core/api/-/merge_requests/88"
        );

        let bb = parse_change_request_url(
            "https://bitbucket.org/myteam/backend/pull-requests/19/diff",
            None,
        )
        .unwrap();
        assert_eq!(bb.forge, ForgeKind::Bitbucket);
        assert_eq!(bb.repo, "myteam/backend");
        assert_eq!(bb.number, 19);

        let bb_dc = parse_change_request_url(
            "https://bb.corp.example/projects/ENG/repos/payments/pull-requests/7",
            None,
        )
        .unwrap();
        assert_eq!(bb_dc.forge, ForgeKind::Bitbucket);
        assert_eq!(bb_dc.host, "bb.corp.example");
        assert_eq!(bb_dc.repo, "eng/payments");
        assert_eq!(bb_dc.number, 7);

        let fj =
            parse_change_request_url("https://codeberg.org/alice/crate/pulls/5", None).unwrap();
        assert_eq!(fj.forge, ForgeKind::Forgejo);
        assert_eq!(fj.host, "codeberg.org");
        assert_eq!(fj.repo, "alice/crate");
        assert_eq!(fj.number, 5);

        let ado = parse_change_request_url(
            "https://dev.azure.com/contoso/WebApp/_git/frontend/pullrequest/301",
            None,
        )
        .unwrap();
        assert_eq!(ado.forge, ForgeKind::AzureDevOps);
        assert_eq!(ado.host, "dev.azure.com");
        assert_eq!(ado.repo, "contoso/webapp/frontend");
        assert_eq!(ado.number, 301);

        let vs = parse_change_request_url(
            "https://contoso.visualstudio.com/WebApp/_git/frontend/pullrequest/302",
            None,
        )
        .unwrap();
        assert_eq!(vs.forge, ForgeKind::AzureDevOps);
        assert_eq!(vs.host, "dev.azure.com");
        assert_eq!(vs.repo, "contoso/webapp/frontend");
        assert_eq!(vs.number, 302);

        let srht = parse_change_request_url(
            "https://lists.sr.ht/~sircmpwn/sr.ht-dev/patches/54321",
            None,
        )
        .unwrap();
        assert_eq!(srht.forge, ForgeKind::SourceHut);
        assert_eq!(srht.host, "lists.sr.ht");
        assert_eq!(srht.repo, "~sircmpwn/sr.ht-dev");
        assert_eq!(srht.number, 54321);
        assert_eq!(
            srht.url,
            "https://lists.sr.ht/~sircmpwn/sr.ht-dev/patches/54321"
        );

        let gerrit =
            parse_change_request_url("https://go-review.googlesource.com/c/go/+/612345/2", None)
                .unwrap();
        assert_eq!(gerrit.forge, ForgeKind::Gerrit);
        assert_eq!(gerrit.host, "go-review.googlesource.com");
        assert_eq!(gerrit.repo, "go");
        assert_eq!(gerrit.number, 612345);
        assert_eq!(
            gerrit.url,
            "https://go-review.googlesource.com/c/go/+/612345"
        );

        let phab = parse_change_request_url("https://reviews.freebsd.org/D48210", None).unwrap();
        assert_eq!(phab.forge, ForgeKind::Phabricator);
        assert_eq!(phab.host, "reviews.freebsd.org");
        assert_eq!(phab.repo, "differential");
        assert_eq!(phab.number, 48210);
        assert_eq!(phab.url, "https://reviews.freebsd.org/D48210");

        let tangled = parse_change_request_url(
            "https://tangled.org/@alice.bsky.social/vapor/pulls/17",
            None,
        )
        .unwrap();
        assert_eq!(tangled.forge, ForgeKind::Tangled);
        assert_eq!(tangled.host, "tangled.org");
        assert_eq!(tangled.repo, "@alice.bsky.social/vapor");
        assert_eq!(tangled.number, 17);

        let aws = parse_change_request_url(
            "https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/billing-api/pull-requests/91",
            None,
        )
        .unwrap();
        assert_eq!(aws.forge, ForgeKind::CodeCommit);
        assert_eq!(aws.host, "us-east-1.console.aws.amazon.com");
        assert_eq!(aws.repo, "us-east-1/billing-api");
        assert_eq!(aws.number, 91);
    }

    #[test]
    fn parses_shorthand_and_git_remotes_and_rejects_malformed_urls() {
        let gl_short = parse_change_request_target("org/sub/repo!42", None, None).unwrap();
        assert_eq!(gl_short.forge, ForgeKind::GitLab);
        assert_eq!(gl_short.repo, "org/sub/repo");
        assert_eq!(gl_short.number, 42);

        let fj_short = parse_change_request_target(
            "alice/tool#9",
            Some(ForgeKind::Forgejo),
            Some("git.selfhosted.example"),
        )
        .unwrap();
        assert_eq!(fj_short.forge, ForgeKind::Forgejo);
        assert_eq!(
            fj_short.url,
            "https://git.selfhosted.example/alice/tool/pulls/9"
        );

        assert_eq!(
            parse_git_remote("git@gitlab.com:acme/sub/app.git"),
            Some((
                ForgeKind::GitLab,
                "gitlab.com".into(),
                "acme/sub/app".into()
            ))
        );
        assert_eq!(
            parse_git_remote("https://codeberg.org/alice/crate.git"),
            Some((
                ForgeKind::Forgejo,
                "codeberg.org".into(),
                "alice/crate".into()
            ))
        );
        assert_eq!(
            parse_git_remote("git@ssh.dev.azure.com:v3/contoso/proj/repo"),
            Some((
                ForgeKind::AzureDevOps,
                "dev.azure.com".into(),
                "contoso/proj/repo".into()
            ))
        );
        assert_eq!(
            parse_git_remote("git@git.sr.ht:~alice/my-list"),
            Some((
                ForgeKind::SourceHut,
                "lists.sr.ht".into(),
                "~alice/my-list".into()
            ))
        );
        assert_eq!(
            parse_git_remote("https://go.googlesource.com/go"),
            Some((
                ForgeKind::Gerrit,
                "go-review.googlesource.com".into(),
                "go".into()
            ))
        );
        assert_eq!(
            parse_git_remote("https://git-codecommit.us-west-2.amazonaws.com/v1/repos/core"),
            Some((
                ForgeKind::CodeCommit,
                "us-west-2.console.aws.amazon.com".into(),
                "us-west-2/core".into()
            ))
        );
        let srht_short = parse_change_request_target("~alice/dev#77", None, None).unwrap();
        assert_eq!(srht_short.forge, ForgeKind::SourceHut);
        assert_eq!(srht_short.url, "https://lists.sr.ht/~alice/dev/patches/77");

        let tangled_short =
            parse_change_request_target("@alice.bsky.social/app#4", None, None).unwrap();
        assert_eq!(tangled_short.forge, ForgeKind::Tangled);
        assert_eq!(
            tangled_short.url,
            "https://tangled.org/@alice.bsky.social/app/pulls/4"
        );

        assert_eq!(
            parse_git_remote("https://tangled.org/@alice.bsky.social/vapor.git"),
            Some((
                ForgeKind::Tangled,
                "tangled.org".into(),
                "@alice.bsky.social/vapor".into()
            ))
        );
        // Ambiguous repo/org names must not be shadowed by Gerrit/GitLab/Phabricator rules.
        let gh_c = parse_change_request_url("https://github.com/c/123/pull/4", None).unwrap();
        assert_eq!(gh_c.forge, ForgeKind::GitHub);
        assert_eq!(gh_c.repo, "c/123");
        assert_eq!(gh_c.number, 4);

        let gh_mr =
            parse_change_request_url("https://github.com/myorg/merge_requests/pull/5", None)
                .unwrap();
        assert_eq!(gh_mr.forge, ForgeKind::GitHub);
        assert_eq!(gh_mr.repo, "myorg/merge_requests");
        assert_eq!(gh_mr.number, 5);

        for bad in [
            "http://github.com/a/b/pull/1",
            "https://github.com/a/b/pull/0",
            "https://github.com/a/../pull/1",
            "https://-bad.example/a/b/pull/1",
            "https://localhost/a/b/pull/1",
            "https://127.0.0.1/a/b/pull/1",
            "https://169.254.169.254/a/b/pull/1",
            "https://github.com:8443/a/b/pull/1",
            "https://github.com/D123",
            "https://github.com/a/b/issues/1",
            "https://gitlab.com/onlyone/-/merge_requests/1",
            "https://console.aws.amazon.com/codesuite/codecommit/repositories/api/pull-requests/1?region=a..b",
        ] {
            assert!(
                parse_change_request_url(bad, None).is_err(),
                "expected err for {bad}"
            );
        }
    }

    #[test]
    fn only_github_advertises_a_failure_log_excerpt() {
        for row in FORGE_COVERAGE_MATRIX {
            if row.forge == ForgeKind::GitHub {
                assert!(row.land_failed_log_tail.contains("Actions job log"));
            } else {
                assert!(
                    row.land_failed_log_tail.starts_with("No "),
                    "{:?} has no Actions log reader",
                    row.forge
                );
                assert!(!row.land_failed_log_tail.contains("link"));
            }
        }
    }

    #[test]
    fn coverage_distinguishes_manual_landings_and_limited_cli_access() {
        let row = |kind| {
            FORGE_COVERAGE_MATRIX
                .iter()
                .find(|r| r.forge == kind)
                .unwrap()
        };
        for forge in [
            ForgeKind::SourceHut,
            ForgeKind::Phabricator,
            ForgeKind::Tangled,
        ] {
            assert!(
                row(forge).land_merge_and_recall.starts_with("Watch only"),
                "{forge:?} rejects merge requests from Vapor"
            );
        }
        let srht = row(ForgeKind::SourceHut);
        assert!(srht.land_watch_and_checks.contains("no build"));
        assert!(!srht.auth_and_cli.contains("hut CLI"));
        assert!(row(ForgeKind::GitLab).auth_and_cli.contains("GET"));
        assert!(row(ForgeKind::AzureDevOps).auth_and_cli.contains("inspect"));
        for forge in [
            ForgeKind::Bitbucket,
            ForgeKind::Forgejo,
            ForgeKind::CodeCommit,
        ] {
            assert!(row(forge).land_merge_and_recall.contains("no recall"));
        }
    }

    #[test]
    fn coverage_matrix_covers_every_forge_kind_without_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for row in FORGE_COVERAGE_MATRIX {
            assert!(seen.insert(row.forge));
            assert!(!row.display_name.is_empty());
            assert!(!row.auth_and_cli.is_empty());
        }
        for forge in [
            ForgeKind::GitHub,
            ForgeKind::GitLab,
            ForgeKind::Bitbucket,
            ForgeKind::Forgejo,
            ForgeKind::AzureDevOps,
            ForgeKind::SourceHut,
            ForgeKind::Gerrit,
            ForgeKind::Phabricator,
            ForgeKind::Tangled,
            ForgeKind::CodeCommit,
        ] {
            assert!(seen.contains(&forge));
        }
    }

    proptest! {
        #[test]
        fn canonical_urls_always_round_trip_through_parser(
            forge_idx in 0u8..10,
            num in 1u64..1_000_000,
        ) {
            let (forge, repo) = match forge_idx {
                0 => (ForgeKind::GitHub, "acme/repo"),
                1 => (ForgeKind::GitLab, "acme/sub/repo"),
                2 => (ForgeKind::Bitbucket, "acme/repo"),
                3 => (ForgeKind::Forgejo, "acme/repo"),
                4 => (ForgeKind::AzureDevOps, "acme/proj/repo"),
                5 => (ForgeKind::SourceHut, "~acme/dev"),
                6 => (ForgeKind::Gerrit, "platform/core"),
                7 => (ForgeKind::Phabricator, "differential"),
                8 => (ForgeKind::Tangled, "@acme.bsky.social/repo"),
                _ => (ForgeKind::CodeCommit, "us-east-1/repo"),
            };
            let url = canonical_change_request_url(forge, "", repo, num);
            let parsed = parse_change_request_url(&url, None).unwrap();
            prop_assert_eq!(parsed.forge, forge);
            prop_assert_eq!(parsed.repo, repo);
            prop_assert_eq!(parsed.number, num);
            prop_assert_eq!(parsed.url, url);
        }
    }
}
