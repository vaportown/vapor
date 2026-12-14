// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor land`: hand a pushed pull request to this host's daemon.
//!
//! The daemon watches the checks, messages the session that ran this command
//! when one fails, queues the merge when the required checks pass, and says when
//! the pull request merged. The CLI finds the pull request, says which session
//! asks, and sends one request; every decision after that is the daemon's.
use crate::VaporClient;
use serde_json::{Value, json};
use std::time::Duration;
use vapor_core::forge::{FORGE_COVERAGE_MATRIX, parse_change_request_url};
use vapor_core::landing::valid_repo;
use vapor_proto::MergeMethod;

const HELP: &str = "Watch a pushed change from a Vapor session or wait for its outcome.

  vapor land [<number> | <url>] [--repo <owner/name>] [--no-merge | --merge] [--method <squash|merge|rebase>] [--wait]
  vapor land --list
  vapor land --cancel [<number> | <url>] [--repo <owner/name>]
  vapor land --forges [--json]

Use vapor land --no-merge to watch without requesting a merge. Add --wait in a
spawned subagent or outside a session to wait until checks finish or the change
merges. On a new
landing, omitting --no-merge requests a merge. After approval, run
vapor land --merge <url> with the full HTTPS URL of the reviewed change.
Without a target, gh pr view finds the pull request for this branch.
If two forges have the same repository path and change number, manage
those changes on the forges. They can share one local watch.

vapord reports failures and follows new commits on the same branch. A draft
or hold label reported by the forge prevents Vapor from requesting a merge.
The default method is squash. Run vapor land --forges to see which hosts
support merging. SourceHut, Phabricator, Phorge, and Tangled allow watch only.

On GitHub, Vapor can merge the passing head directly when auto-merge is
disabled or the pull request is ready for a direct merge. --list shows this
host's landings. --cancel stops the watch and asks the forge to withdraw
Vapor's queued auto-merge where supported. Check the forge for the outcome and
any separate merge queue entry. See docs/landing.md and docs/forge-coverage.md.";

const USE: &str = "Run `vapor land --help` for the forms.";
const FALLBACK: &str = "Check the change on the forge. On GitHub, run `gh pr checks --watch`.";
const OUTSIDE: &str = "Run `vapor land` inside a Vapor session (`vapor claude`, `vapor codex`, or `vapor agy`) so vapord can send updates. Outside a session, check the forge directly. On GitHub, run `gh pr checks --watch`.";

/// The pull request an argument names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    /// A number, in the repository `--repo` names or the one in this folder.
    Number(u64),
    /// A pull/merge request URL on any supported forge.
    Url { repo: String, pr: u64, url: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    List,
    Forges {
        json: bool,
    },
    Land {
        target: Option<Target>,
        repo: Option<String>,
        merge: bool,
        upgrade_merge: bool,
        merge_method: MergeMethod,
        wait: bool,
    },
    Help,
    Cancel {
        target: Option<Target>,
        repo: Option<String>,
    },
}

/// The repository, number, and canonical URL for a change request on any
/// supported forge.
fn parse_any_url(url: &str) -> Option<(String, u64, String)> {
    let parsed = parse_change_request_url(url, None).ok()?;
    Some((parsed.repo, parsed.number, parsed.url))
}

/// The repository and number in a pull/merge request URL.
#[cfg(test)]
fn parse_url(url: &str) -> Option<(String, u64)> {
    let (repo, pr, _) = parse_any_url(url)?;
    Some((repo, pr))
}

/// A pull request number: digits only, above zero.
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

fn parse(args: &[String]) -> Result<Plan, String> {
    let mut target = None;
    let mut repo = None;
    let (mut no_merge, mut explicit_merge, mut list, mut cancel, mut forges, mut json, mut wait) =
        (false, false, false, false, false, false, false);
    let mut merge_method: Option<MergeMethod> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Plan::Help),
            "--no-merge" => no_merge = true,
            "--merge" => explicit_merge = true,
            "--method" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--method needs squash, merge, or rebase. {USE}"))?;
                let parsed = MergeMethod::parse(value).ok_or_else(|| {
                    format!("--method takes squash, merge, or rebase, not {value:?}. {USE}")
                })?;
                merge_method = Some(parsed);
            }
            "--list" | "ls" | "list" => list = true,
            "--cancel" => cancel = true,
            "--forges" | "forges" => forges = true,
            "--json" => json = true,
            "--wait" => wait = true,
            "--repo" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("--repo needs owner/name. {USE}"))?;
                if !valid_repo(value) {
                    return Err(format!(
                        "--repo takes owner/name, as GitHub writes it. {USE}"
                    ));
                }
                repo = Some(value.to_ascii_lowercase());
            }
            flag if flag.starts_with('-') => {
                return Err(format!("{flag} does not go with `vapor land`. {USE}"));
            }
            _ if target.is_some() => return Err(format!("Name one pull request. {USE}")),
            text => {
                target = Some(match (number(text), parse_any_url(text)) {
                    (Some(pr), _) => Target::Number(pr),
                    (None, Some((repo, pr, url))) => Target::Url { repo, pr, url },
                    (None, None) => {
                        return Err(format!(
                            "{text:?} is not a pull/merge request number or supported forge URL. {USE}"
                        ));
                    }
                });
            }
        }
    }
    let has_merge_flags = no_merge || explicit_merge || merge_method.is_some();
    if forges {
        if list || cancel || has_merge_flags || wait || target.is_some() || repo.is_some() {
            return Err(format!("--forges takes only --json. {USE}"));
        }
        return Ok(Plan::Forges { json });
    }
    if json {
        return Err(format!("--json goes with --forges. {USE}"));
    }
    if no_merge && explicit_merge {
        return Err(format!("Use --merge or --no-merge, not both. {USE}"));
    }
    if no_merge && merge_method.is_some() {
        return Err(format!("--method does not go with --no-merge. {USE}"));
    }
    if let (Some(Target::Url { repo: named, .. }), Some(repo)) = (&target, &repo)
        && !named.eq_ignore_ascii_case(repo)
    {
        return Err(format!(
            "The URL and --repo name different repositories. {USE}"
        ));
    }
    match (list, cancel) {
        (true, true) => Err(format!("Use --list or --cancel, not both. {USE}")),
        (true, false) if target.is_some() || repo.is_some() || has_merge_flags || wait => {
            Err(format!("--list takes nothing else. {USE}"))
        }
        (true, false) => Ok(Plan::List),
        (false, true) if has_merge_flags => {
            Err(format!("Merge flags do not go with --cancel. {USE}"))
        }
        (false, true) if wait => Err(format!("--wait does not go with --cancel. {USE}")),
        (false, true) => Ok(Plan::Cancel { target, repo }),
        (false, false) => Ok(Plan::Land {
            target,
            repo,
            merge: !no_merge,
            upgrade_merge: explicit_merge,
            merge_method: merge_method.unwrap_or_default(),
            wait,
        }),
    }
}

/// Which session asks: the wrapper session and, in a dispatched pane, its record.
/// An empty value counts as unset.
fn identity(
    session: Option<String>,
    record: Option<String>,
) -> Result<(Option<String>, Option<String>), String> {
    let set = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    match (set(session), set(record)) {
        (None, None) => Err(OUTSIDE.into()),
        found => Ok(found),
    }
}

fn identity_from_env() -> Result<(Option<String>, Option<String>), String> {
    identity(
        std::env::var("VAPOR_SESSION_ID").ok(),
        std::env::var("VAPOR_TASK_ID").ok(),
    )
}

/// The list request for the landings the calling session registered. An id that
/// would not pass through a query as written is refused, never sent.
fn own_landings(who: Result<(Option<String>, Option<String>), String>) -> Result<String, String> {
    let name = "Name the pull request to cancel by number or URL.";
    let (session, record) = who.map_err(|_| {
        format!("Outside a Vapor session, `vapor land --cancel` needs a pull request. {name}")
    })?;
    let plain = |id: &String| {
        id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
    };
    let mut query = Vec::new();
    for (key, id) in [("session_id", session), ("task_id", record)] {
        match id {
            Some(id) if plain(&id) => query.push(format!("{key}={id}")),
            Some(_) => {
                return Err(format!(
                    "This session's id cannot be sent as written. {name}"
                ));
            }
            None => {}
        }
    }
    Ok(format!("/v1/landings?{}", query.join("&")))
}

/// Reads what `gh pr view --json number,url,headRefOid` printed, preserving
/// the canonical URL (including custom GitHub Enterprise hosts) and optional
/// head commit SHA.
fn parse_view_with_head(out: &str) -> Option<(String, u64, String, Option<String>)> {
    let value: Value = serde_json::from_str(out.trim()).ok()?;
    let (repo, pr, url) = parse_any_url(value["url"].as_str()?)?;
    if value["number"].as_u64() != Some(pr) {
        return None;
    }
    let head_sha = value
        .get("headRefOid")
        .and_then(Value::as_str)
        .and_then(parse_git_sha40);
    Some((repo, pr, url, head_sha))
}

#[cfg(test)]
fn parse_view(out: &str) -> Option<(String, u64, String)> {
    let (repo, pr, url, _) = parse_view_with_head(out)?;
    Some((repo, pr, url))
}

/// Asks `gh` which pull request the branch in this folder has, or which
/// repository `pr` belongs to, along with its reported head commit when present.
async fn view_with_head(pr: Option<u64>) -> Result<(String, u64, String, Option<String>), String> {
    let mut command = tokio::process::Command::new("gh");
    command.args(["pr", "view"]);
    if let Some(pr) = pr {
        command.arg(pr.to_string());
    }
    command
        .args(["--json", "number,url,headRefOid"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .map_err(|_| "gh did not answer within 20 seconds.".to_owned())?
        .map_err(|err| format!("Could not run gh: {err}."))?;
    parse_view_with_head(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        let reason = terminal_safe(String::from_utf8_lossy(&out.stderr).trim());
        let reason = reason.lines().next().unwrap_or("").to_owned();
        if reason.is_empty() {
            "gh found no pull request for this branch. Name one by number or URL.".to_owned()
        } else {
            format!("gh found no pull request here: {reason}")
        }
    })
}

/// Asks `gh` which pull request the branch in this folder has, or which
/// repository `pr` belongs to. The arguments go to `gh` as a list.
async fn view(pr: Option<u64>) -> Result<(String, u64, String), String> {
    let (repo, number, url, _) = view_with_head(pr).await?;
    Ok((repo, number, url))
}

/// The repository, number, and optional explicit URL a target names, asking `gh`
/// only for what the arguments leave out.
async fn resolve(
    target: Option<Target>,
    repo: Option<String>,
) -> Result<(String, u64, Option<String>), String> {
    match (target, repo) {
        (Some(Target::Url { repo, pr, url }), _) => Ok((repo, pr, Some(url))),
        (Some(Target::Number(pr)), Some(repo)) => Ok((repo, pr, None)),
        (Some(Target::Number(pr)), None) => {
            let (r, n, url) = view(Some(pr)).await?;
            Ok((r, n, Some(url)))
        }
        (None, Some(repo)) => {
            let (found, pr, url) = view(None).await?;
            if found.eq_ignore_ascii_case(&repo) {
                Ok((found, pr, Some(url)))
            } else {
                Err(format!(
                    "The branch in this folder has its pull request in {found}, not {repo}."
                ))
            }
        }
        (None, None) => {
            let (r, n, url) = view(None).await?;
            Ok((r, n, Some(url)))
        }
    }
}

/// Text the daemon sent, made safe to print: newlines stay and every other
/// control character is dropped.
fn terminal_safe(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || !c.is_control())
        .collect()
}

/// Why the daemon refused: the `error` of a JSON answer, else the answer's text.
fn reason(reply: &str) -> String {
    let error = serde_json::from_str::<Value>(reply)
        .ok()
        .and_then(|value| value["error"].as_str().map(str::to_owned));
    terminal_safe(error.as_deref().unwrap_or(reply).trim())
}

/// Sends one request to the daemon on this host and returns its status and JSON
/// answer. A request that changes something carries the token `vapor trigger`
/// writes carry: the session's own when there is one, else `VAPOR_AUTH_TOKEN`,
/// else the local token the daemon wrote at its start.
async fn exchange(
    client: &VaporClient,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<(u16, Value), String> {
    exchange_with_token(client, method, path, body, None).await
}

async fn exchange_with_token(
    client: &VaporClient,
    method: &str,
    path: &str,
    body: Option<&Value>,
    override_token: Option<&str>,
) -> Result<(u16, Value), String> {
    if !client.endpoint().is_some_and(|e| e.is_local()) {
        return Err(
            "Landings are kept by the daemon on the host the session runs on. Unset VAPOR_DAEMON_URL, or run this command there.".into(),
        );
    }
    let token = match (method, override_token) {
        ("GET", _) => client.bearer_token().map(str::to_owned),
        (_, Some(tok)) => Some(tok.to_owned()),
        _ => Some(crate::trigger_cli::token(client)?),
    };
    let body = body.map(Value::to_string);
    // A registration waits for the daemon's own read of the pull request.
    let wait = Duration::from_secs(30);
    let (status, reply) = client
        .v2_send(
            method,
            path,
            body.as_deref().map(str::as_bytes),
            token.as_deref(),
            wait,
        )
        .await?;
    let reply = String::from_utf8_lossy(&reply);
    if (200..300).contains(&status) {
        return serde_json::from_str(&reply)
            .map(|value| (status, value))
            .map_err(|_| "The daemon's answer was not JSON.".to_owned());
    }
    let reason = reason(&reply);
    Err(match (status, reason.is_empty()) {
        (404 | 405, true) => {
            "The running daemon predates `vapor land`. Install this version of Vapor and run `vapor daemon restart`.".into()
        }
        (_, true) => format!("The daemon answered {status}."),
        (_, false) => format!("The daemon refused the request: {reason}."),
    })
}

/// One landing as `--list` prints it.
fn line(landing: &Value) -> String {
    let text = |key: &str| terminal_safe(landing[key].as_str().unwrap_or(""));
    let mut out = format!(
        "{}#{}  {}  {}/{} checks",
        text("repo"),
        landing["pr"].as_u64().unwrap_or(0),
        text("phase"),
        landing["checks_passed"].as_u64().unwrap_or(0),
        landing["checks_total"].as_u64().unwrap_or(0),
    );
    if landing["merge"] == false {
        out.push_str("  watch only");
    } else if let Some(method) = landing["merge_method"].as_str()
        && method != "squash"
    {
        out.push_str("  ");
        out.push_str(&terminal_safe(method));
    }
    let detail = text("detail").replace('\n', " ");
    if !detail.is_empty() {
        out.push_str("  ");
        out.push_str(&detail);
    }
    if landing["cancelling"] == true {
        out.push_str("  cancelling");
    }
    if landing["cannot_message"] == true {
        out.push_str("  cannot message its session");
    }
    out
}

fn running(landing: &Value) -> bool {
    !matches!(landing["phase"].as_str(), Some("merged" | "abandoned"))
}

/// The id of the one running landing a `--cancel` names.
fn pick(list: &[Value], target: Option<&(String, u64)>) -> Result<String, String> {
    let found: Vec<&Value> = list
        .iter()
        .filter(|l| running(l))
        .filter(|l| {
            target.is_none_or(|(repo, pr)| {
                l["pr"].as_u64() == Some(*pr)
                    && l["repo"]
                        .as_str()
                        .is_some_and(|r| r.eq_ignore_ascii_case(repo))
            })
        })
        .collect();
    match found.as_slice() {
        [one] => one["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "The daemon listed a landing without an id.".to_owned()),
        [] => Err(match target {
            Some(_) => {
                "No landing is running for that pull request. `vapor land --list` shows them."
            }
            None => "This session has no running landing. Name the pull request by number or URL.",
        }
        .into()),
        many => Err(format!(
            "{} landings are running. Name one by number or URL:\n{}",
            many.len(),
            many.iter().map(|l| line(l)).collect::<Vec<_>>().join("\n")
        )),
    }
}

/// How long a cancel waits for a landing the daemon could not end at once. The
/// daemon ends it after the step in flight and the recall of its merge, which a
/// forge that answers takes a few seconds. A forge that does not answer can
/// hold it for seven `gh` calls of 20 seconds each: four reads, the call that
/// queues the merge, and the two calls of the recall. The wait does not cover
/// that: the daemon stores the cancel and carries it out without the command,
/// which then prints what is left to happen.
const CANCEL_WAIT: Duration = Duration::from_secs(45);
const CANCEL_POLL: Duration = Duration::from_millis(500);

/// The landing `id` once it is over, or as it stands when [`CANCEL_WAIT`] passed
/// or the daemon stopped answering.
async fn ended(client: &VaporClient, id: &str, mut left: Value) -> Value {
    let until = tokio::time::Instant::now() + CANCEL_WAIT;
    while running(&left) && tokio::time::Instant::now() < until {
        tokio::time::sleep(CANCEL_POLL).await;
        let Ok((_, list)) = exchange(client, "GET", "/v1/landings", None).await else {
            break;
        };
        let found = list
            .as_array()
            .and_then(|list| list.iter().find(|l| l["id"] == id));
        match found {
            Some(found) => left = found.clone(),
            None => break,
        }
    }
    left
}

/// Only suggest a command for the default GitHub host when the URL identifies it.
/// A repository path can also name a project on a different forge.
fn github_dot_com(row: &Value) -> bool {
    row["url"]
        .as_str()
        .and_then(|url| parse_change_request_url(url, None).ok())
        .is_some_and(|target| {
            target.forge == vapor_proto::ForgeKind::GitHub && target.host == "github.com"
        })
}

/// Report the follow-up read. A separate merge queue can outlive auto-merge.
fn cancelled(left: &Value, merging: bool) -> String {
    let by_hand = if github_dot_com(left) {
        let repo = terminal_safe(left["repo"].as_str().unwrap_or(""));
        let pr = left["pr"].as_u64().unwrap_or(0);
        format!("run `gh pr merge --disable-auto {pr} -R {repo}`")
    } else {
        "open the change on the forge and check its merge settings".to_owned()
    };
    if running(left) {
        // Only a daemon that says it stored the cancel is said to have: one
        // from before that keeps it in memory and recalls no merge.
        let how = if left["cancelling"] == true {
            "The cancel is stored. vapord ends the landing when its call to the forge ends or when it next starts. Check the forge for a pending merge."
        } else {
            "vapord ends the landing when its call to the forge ends."
        };
        return format!(
            "vapord has not finished cancelling: {}\n{how} `vapor land --list` shows the result. To withdraw a queued merge yourself, {by_hand}.",
            line(left)
        );
    }
    let stopped = format!("Stopped watching: {}", line(left));
    match left["merge_recall"].as_str() {
        Some("recalled") => format!(
            "{stopped}\nVapor found no pending auto-merge. Check the forge for a separate merge queue entry."
        ),
        Some("merged") => {
            format!("{stopped}\nThe pull request merged before the queued merge could be recalled.")
        }
        Some(_) => format!(
            "{stopped}\nvapord could not recall the merge it queued, so the pull request can merge when its checks pass. To withdraw it, {by_hand}."
        ),
        None if merging => format!(
            "{stopped}\nA queued merge may remain on the pull request. To withdraw it, {by_hand}."
        ),
        None => stopped,
    }
}

/// What a registration prints. A landing whose session cannot be messaged is
/// registered all the same, and the second line says to watch the checks.
fn registered(reply: &Value) -> String {
    let landing = &reply["landing"];
    let url = terminal_safe(landing["url"].as_str().unwrap_or("the pull request"));
    let forge = parse_change_request_url(&url, None)
        .ok()
        .map(|target| target.forge);
    use vapor_proto::ForgeKind;
    let first = if matches!(
        forge,
        Some(ForgeKind::SourceHut | ForgeKind::Phabricator | ForgeKind::Tangled)
    ) {
        format!(
            "vapord is following {url} (watch only). A maintainer must land the change outside Vapor."
        )
    } else if landing["merge"] == false {
        if reply["created"] == false && forge.is_some() {
            format!(
                "vapord is watching {url}. It queues no merge. After approval, use `vapor land --merge <url>` with the full URL of the reviewed change."
            )
        } else {
            format!("vapord is watching {url}. It queues no merge.")
        }
    } else if matches!(
        forge,
        Some(ForgeKind::Bitbucket | ForgeKind::Forgejo | ForgeKind::CodeCommit | ForgeKind::Gerrit)
    ) {
        format!(
            "vapord is watching {url}. When checks pass, Vapor can submit the change directly. Cancellation cannot undo it."
        )
    } else if matches!(forge, Some(ForgeKind::GitLab | ForgeKind::AzureDevOps)) {
        format!(
            "vapord is watching {url}. When checks pass, Vapor can request automatic merging on the forge."
        )
    } else {
        match landing["merge_method"].as_str() {
            Some("merge") => format!(
                "vapord is watching {url} and queues a merge commit when the required checks pass."
            ),
            Some("rebase") => format!(
                "vapord is watching {url} and queues a rebase merge when the required checks pass."
            ),
            _ => format!(
                "vapord is watching {url} and queues the merge when the required checks pass."
            ),
        }
    };
    if landing["cannot_message"] == true {
        if !github_dot_com(landing) {
            return format!(
                "{first}\nThis session cannot receive updates. Check the change on the forge."
            );
        }
        let repo = terminal_safe(landing["repo"].as_str().unwrap_or(""));
        let pr = landing["pr"].as_u64().unwrap_or(0);
        return format!(
            "{first}\nThis session cannot be messaged: its wrapper has not asked vapord for a line, and a wrapper started before Vapor 0.7.8 never does. Watch the checks yourself with `gh pr checks {pr} -R {repo} --watch --required --fail-fast`. A session started again receives the lines."
        );
    }
    if forge == Some(ForgeKind::SourceHut) {
        return format!(
            "{first}\nA patchset has no build checks here. Use `vapor prs track <url>` to follow its status."
        );
    }
    format!("{first}\nEnd your turn. Vapor reports a failed check or a merge in this session.")
}

/// Whether this session's wrapper said it types the lines the daemon holds for
/// the session. A wrapper from before the marker leaves it unset.
fn types_lines(marker: Option<String>) -> bool {
    marker.is_some_and(|value| !value.trim().is_empty())
}

fn parse_git_sha40(out: &str) -> Option<String> {
    let sha = out.trim();
    (sha.len() == 40 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| sha.to_owned())
}

async fn resolve_for_land(
    target: Option<Target>,
    repo: Option<String>,
) -> Result<(String, u64, Option<String>, Option<String>), String> {
    match target {
        None => {
            let (found, pr, url, head_sha) = view_with_head(None).await?;
            if let Some(repo) = repo
                && !found.eq_ignore_ascii_case(&repo)
            {
                return Err(format!(
                    "The branch in this folder has its pull request in {found}, not {repo}."
                ));
            }
            Ok((found, pr, Some(url), head_sha))
        }
        Some(_) => {
            let (found, pr, explicit_url) = resolve(target, repo).await?;
            Ok((found, pr, explicit_url, None))
        }
    }
}

async fn git_output_in(
    cwd: Option<&std::path::Path>,
    args: &[&str],
) -> Option<std::process::Output> {
    let mut command = tokio::process::Command::new("git");
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    tokio::time::timeout(Duration::from_secs(2), command.output())
        .await
        .ok()?
        .ok()
}

async fn git_stdout_in(cwd: Option<&std::path::Path>, args: &[&str]) -> Option<String> {
    let out = git_output_in(cwd, args).await?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Returns the local `HEAD` commit when the active branch is pushed to its
/// same-named remote-tracking ref and supersedes a lagging `forge_head_sha`.
async fn pushed_branch_head_sha_in(
    cwd: Option<&std::path::Path>,
    forge_head_sha: Option<&str>,
) -> Option<String> {
    let forge_sha = forge_head_sha.and_then(parse_git_sha40)?;
    let branch = git_stdout_in(cwd, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await?;
    let head_sha = git_stdout_in(cwd, &["rev-parse", "--verify", "HEAD"])
        .await
        .and_then(|out| parse_git_sha40(&out))?;
    if head_sha == forge_sha {
        return None;
    }

    let push_matches = if let Some(push_ref) =
        git_stdout_in(cwd, &["rev-parse", "--symbolic-full-name", "@{push}"]).await
        && let Some(rest) = push_ref.strip_prefix("refs/remotes/")
        && let Some((remote_part, branch_part)) = rest.split_once('/')
        && !remote_part.is_empty()
        && branch_part == branch
    {
        git_stdout_in(cwd, &["rev-parse", "--verify", "@{push}"])
            .await
            .and_then(|out| parse_git_sha40(&out))
            .as_deref()
            == Some(head_sha.as_str())
    } else {
        false
    };

    if !push_matches {
        let mut remote = None;
        for key in [
            format!("branch.{branch}.pushRemote"),
            "remote.pushDefault".to_owned(),
            format!("branch.{branch}.remote"),
        ] {
            if let Some(val) = git_stdout_in(cwd, &["config", "--get", &key]).await {
                remote = Some(val);
                break;
            }
        }
        let remote = remote.unwrap_or_else(|| "origin".to_owned());
        let tracking_ref = format!("refs/remotes/{remote}/{branch}");
        let tracked_sha = git_stdout_in(cwd, &["rev-parse", "--verify", &tracking_ref])
            .await
            .and_then(|out| parse_git_sha40(&out))?;
        if tracked_sha != head_sha {
            return None;
        }
    }

    let commit_spec = format!("{forge_sha}^{{commit}}");
    let has_forge_commit = git_output_in(cwd, &["cat-file", "-e", &commit_spec])
        .await
        .is_some_and(|out| out.status.success());
    if !has_forge_commit {
        return None;
    }

    let ancestor =
        git_output_in(cwd, &["merge-base", "--is-ancestor", &head_sha, &forge_sha]).await?;
    (ancestor.status.code() == Some(1)).then_some(head_sha)
}

/// Registers or joins a landing with `--wait` and blocks until `vapord` reports
/// a terminal or actionable outcome, returning `(exit_code, summary)`.
async fn wait_until_done(client: &VaporClient, body: &Value) -> Result<(i32, String), String> {
    wait_until_done_with(client, body, None).await
}

async fn wait_until_done_with(
    client: &VaporClient,
    body: &Value,
    override_token: Option<&str>,
) -> Result<(i32, String), String> {
    let (_, started) = exchange_with_token(
        client,
        "POST",
        "/v1/landings/wait",
        Some(body),
        override_token,
    )
    .await?;
    let landing_id = started["landing"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "The daemon returned a landing without an id.".to_owned())?;
    let waiter_id = started["waiter_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "The daemon returned no waiter id.".to_owned())?;
    let poll_path = format!("/v1/landings/{landing_id}/wait");
    let mut poll_body = json!({
        "waiter_id": waiter_id,
    });
    if let Some(stale) = started["stale_sha"].as_str().filter(|s| !s.is_empty()) {
        poll_body["stale_sha"] = stale.into();
    }
    loop {
        let (_, reply) =
            exchange_with_token(client, "POST", &poll_path, Some(&poll_body), override_token)
                .await?;
        if reply["done"] == true {
            let ack_body = json!({
                "waiter_id": waiter_id,
                "ack_seq": reply["ack_seq"].as_u64().unwrap_or(0),
            });
            let _ =
                exchange_with_token(client, "POST", &poll_path, Some(&ack_body), override_token)
                    .await;
            let summary = terminal_safe(reply["summary"].as_str().unwrap_or(""));
            let code = reply["exit_code"]
                .as_i64()
                .and_then(|c| i32::try_from(c).ok())
                .unwrap_or(1);
            return Ok((code, summary));
        }
    }
}

/// Runs `vapor land ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    match parse(args)? {
        Plan::Help => println!("{HELP}"),
        Plan::Forges { json } => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(FORGE_COVERAGE_MATRIX)
                        .map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "{:<26} {:<16} {:<24} {:<28} Self-hosted",
                    "Forge", "Discovery", "Landing checks", "Merge and recall"
                );
                for row in FORGE_COVERAGE_MATRIX {
                    println!(
                        "{:<26} {:<16} {:<24} {:<28} {}",
                        row.display_name,
                        row.prs_discovery,
                        row.land_watch_and_checks,
                        row.land_merge_and_recall,
                        row.self_hosted
                    );
                }
            }
        }
        Plan::List => {
            let client = VaporClient::from_env()?;
            let (_, list) = exchange(&client, "GET", "/v1/landings", None).await?;
            match list.as_array().map(Vec::as_slice) {
                Some([]) | None => println!("No landings."),
                Some(list) => list.iter().for_each(|l| println!("{}", line(l))),
            }
        }
        Plan::Cancel { target, repo } => {
            // With no pull request named, only a landing this session registered.
            let (target, list) = match (&target, &repo) {
                (None, None) => (None, own_landings(identity_from_env())?),
                _ => {
                    let (r, pr, _) = resolve(target, repo).await?;
                    (Some((r, pr)), "/v1/landings".to_owned())
                }
            };
            let client = VaporClient::from_env()?;
            let (_, list) = exchange(&client, "GET", &list, None).await?;
            let list = list.as_array().map_or(&[][..], Vec::as_slice);
            let id = pick(list, target.as_ref())?;
            let merging = list
                .iter()
                .any(|l| l["id"] == id.as_str() && l["phase"] == "merging");
            let path = format!("/v1/landings/{id}");
            let (_, left) = exchange(&client, "DELETE", &path, None).await?;
            let left = ended(&client, &id, left).await;
            println!("{}", cancelled(&left, merging));
        }
        Plan::Land {
            target,
            repo,
            merge,
            upgrade_merge,
            merge_method,
            wait,
        } => {
            let (session, record) = if wait {
                identity_from_env().unwrap_or((None, None))
            } else {
                identity_from_env()?
            };
            let failed = |reason: String| format!("{reason} {FALLBACK}");
            let target_was_implicit_branch = target.is_none();
            let (repo, pr, explicit_url, forge_head_sha) =
                resolve_for_land(target, repo).await.map_err(failed)?;
            let url =
                explicit_url.unwrap_or_else(|| format!("https://github.com/{repo}/pull/{pr}"));
            let mut body = json!({
                "repo": repo,
                "pr": pr,
                "url": url,
                "merge": merge,
            });
            if upgrade_merge {
                body["upgrade_merge"] = true.into();
            }
            if !merge_method.is_squash() {
                body["merge_method"] = merge_method.as_str().into();
            }
            if let Some(session) = session {
                body["session_id"] = session.into();
            }
            if let Some(record) = record {
                body["task_id"] = record.into();
            }
            if types_lines(std::env::var(crate::swap::SESSION_LINES_ENV).ok()) {
                body["types_lines"] = true.into();
            }
            if wait
                && target_was_implicit_branch
                && let Some(sha) = pushed_branch_head_sha_in(None, forge_head_sha.as_deref()).await
            {
                body["expected_head_sha"] = sha.into();
            }
            let client = VaporClient::from_env().map_err(failed)?;
            if wait {
                let (code, summary) = wait_until_done(&client, &body).await.map_err(failed)?;
                if !summary.is_empty() {
                    println!("{summary}");
                }
                return Ok(code);
            }
            let (_, reply) = exchange(&client, "POST", "/v1/landings", Some(&body))
                .await
                .map_err(failed)?;
            println!("{}", registered(&reply));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> Result<Plan, String> {
        let args: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
        parse(&args)
    }

    fn land(target: Option<Target>, repo: Option<&str>, merge: bool) -> Plan {
        Plan::Land {
            target,
            repo: repo.map(str::to_owned),
            merge,
            upgrade_merge: false,
            merge_method: MergeMethod::Squash,
            wait: false,
        }
    }

    #[test]
    fn arguments_name_one_pull_request_and_one_action() {
        assert_eq!(plan("").unwrap(), land(None, None, true));
        assert_eq!(
            plan("84").unwrap(),
            land(Some(Target::Number(84)), None, true)
        );
        assert_eq!(
            plan("--no-merge 84 --repo vaportown/vapor").unwrap(),
            land(Some(Target::Number(84)), Some("vaportown/vapor"), false)
        );
        let url = Target::Url {
            repo: "vaportown/.github".into(),
            pr: 7,
            url: "https://github.com/vaportown/.github/pull/7".into(),
        };
        assert_eq!(
            plan("https://github.com/vaportown/.github/pull/7").unwrap(),
            land(Some(url.clone()), None, true)
        );
        assert_eq!(
            plan("https://gitlab.com/acme/sub/app/-/merge_requests/42").unwrap(),
            land(
                Some(Target::Url {
                    repo: "acme/sub/app".into(),
                    pr: 42,
                    url: "https://gitlab.com/acme/sub/app/-/merge_requests/42".into(),
                }),
                None,
                true
            )
        );
        assert_eq!(plan("--forges").unwrap(), Plan::Forges { json: false });
        assert_eq!(
            plan("--forges --json").unwrap(),
            Plan::Forges { json: true }
        );
        assert_eq!(
            plan("--cancel https://github.com/vaportown/.github/pull/7").unwrap(),
            Plan::Cancel {
                target: Some(url),
                repo: None
            }
        );
        assert_eq!(
            plan("--cancel").unwrap(),
            Plan::Cancel {
                target: None,
                repo: None
            }
        );
        assert_eq!(plan("--list").unwrap(), Plan::List);
        for help in ["--help", "-h", "84 --help"] {
            assert_eq!(plan(help).unwrap(), Plan::Help);
        }

        assert_eq!(
            plan("--merge").unwrap(),
            Plan::Land {
                target: None,
                repo: None,
                merge: true,
                upgrade_merge: true,
                merge_method: MergeMethod::Squash,
                wait: false,
            }
        );
        assert_eq!(
            plan("--merge --method rebase 84").unwrap(),
            Plan::Land {
                target: Some(Target::Number(84)),
                repo: None,
                merge: true,
                upgrade_merge: true,
                merge_method: MergeMethod::Rebase,
                wait: false,
            }
        );
        assert_eq!(
            plan("--method merge 84").unwrap(),
            Plan::Land {
                target: Some(Target::Number(84)),
                repo: None,
                merge: true,
                upgrade_merge: false,
                merge_method: MergeMethod::Merge,
                wait: false,
            }
        );
        assert_eq!(
            plan("--no-merge --wait 84").unwrap(),
            Plan::Land {
                target: Some(Target::Number(84)),
                repo: None,
                merge: false,
                upgrade_merge: false,
                merge_method: MergeMethod::Squash,
                wait: true,
            }
        );

        for bad in [
            "84 85",
            "0",
            "-1",
            "84x",
            "99999999999",
            "--bogus",
            "--merge --no-merge",
            "--no-merge --method rebase",
            "--method",
            "--method fast-forward",
            "--repo",
            "--repo vapor",
            "--repo -x/y",
            "--repo o/n;id",
            "feature-branch",
            "--list 84",
            "--list --no-merge",
            "--list --merge",
            "--list --method merge",
            "--list --cancel",
            "--cancel --no-merge",
            "--cancel --merge",
            "--cancel --method rebase",
            "--forges --merge",
            "--forges --method squash",
            "--forges --wait",
            "--list --wait",
            "--cancel --wait",
            "https://github.com/a/b/pull/1 --repo c/d",
        ] {
            let err = plan(bad).unwrap_err();
            assert!(err.ends_with(USE), "{bad}: {err}");
        }
    }

    #[test]
    fn a_url_gives_the_repository_and_number_without_asking_gh() {
        let ok = |url: &str| parse_url(url).unwrap();
        assert_eq!(
            ok("https://github.com/vaportown/vapor/pull/84"),
            ("vaportown/vapor".into(), 84)
        );
        for tail in [
            "/",
            "/files",
            "/checks?check_run_id=1",
            "#issuecomment-2",
            "?w=1",
        ] {
            let url = format!("https://github.com/vaportown/vapor/pull/84{tail}");
            assert_eq!(ok(&url), ("vaportown/vapor".into(), 84), "{url}");
        }
        for (url, expected_repo, expected_num) in [
            ("https://ghe.example.com/a/b/pull/1", "a/b", 1),
            (
                "https://gitlab.com/acme/sub/api/-/merge_requests/14",
                "acme/sub/api",
                14,
            ),
            (
                "https://lists.sr.ht/~alice/dev/patches/77",
                "~alice/dev",
                77,
            ),
            (
                "https://go-review.googlesource.com/c/go/+/612345",
                "go",
                612345,
            ),
            ("https://reviews.freebsd.org/D48210", "differential", 48210),
            (
                "https://tangled.org/@alice.bsky.social/vapor/pulls/17",
                "@alice.bsky.social/vapor",
                17,
            ),
            (
                "https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/api/pull-requests/9",
                "us-east-1/api",
                9,
            ),
        ] {
            assert_eq!(ok(url), (expected_repo.into(), expected_num), "{url}");
        }
        for bad in [
            "http://github.com/a/b/pull/1",
            "https://-bad.example/a/b/pull/1",
            "https://user:pass@github.com/a/b/pull/1",
            "https://github..com/a/b/pull/1",
            "https://github.com/a/b/issues/1",
            "https://github.com/a/b/pull/",
            "https://github.com/a/b/pull/0",
            "https://github.com/a/b/pull/1x",
            "https://github.com/a/pull/1",
            "https://github.com/-a/b/pull/1",
            "https://github.com/a/../pull/1",
            "https://github.com/a/b%20c/pull/1",
            "github.com/a/b/pull/1",
        ] {
            assert_eq!(parse_url(bad), None, "{bad}");
        }
        // What `gh pr view --json number,url` prints.
        let view = r#"{"number":84,"url":"https://github.com/vaportown/vapor/pull/84"}"#;
        assert_eq!(
            parse_view(view),
            Some((
                "vaportown/vapor".into(),
                84,
                "https://github.com/vaportown/vapor/pull/84".into()
            ))
        );
        let other = r#"{"number":85,"url":"https://github.com/vaportown/vapor/pull/84"}"#;
        assert_eq!(parse_view(other), None);
        let host = r#"{"number":84,"url":"https://ghe.example.com/a/b/pull/84"}"#;
        assert_eq!(
            parse_view(host),
            Some((
                "a/b".into(),
                84,
                "https://ghe.example.com/a/b/pull/84".into()
            ))
        );
        assert_eq!(parse_view(""), None);
    }

    #[test]
    fn a_repository_is_sent_in_lowercase_however_it_was_typed() {
        assert_eq!(
            plan("84 --repo VaporTown/Vapor").unwrap(),
            land(Some(Target::Number(84)), Some("vaportown/vapor"), true)
        );
        assert_eq!(
            parse_url("https://github.com/VaporTown/Vapor/pull/84"),
            Some(("vaportown/vapor".into(), 84))
        );
        // The same repository in two spellings is one repository.
        assert!(plan("https://github.com/A/B/pull/1 --repo a/b").is_ok());
        let view = r#"{"number":84,"url":"https://github.com/VaporTown/Vapor/pull/84"}"#;
        assert_eq!(
            parse_view(view),
            Some((
                "vaportown/vapor".into(),
                84,
                "https://github.com/vaportown/vapor/pull/84".into()
            ))
        );
    }

    #[test]
    fn cancel_without_a_pull_request_asks_only_for_this_sessions_landings() {
        let who = |session: Option<&str>, record: Option<&str>| {
            own_landings(identity(
                session.map(str::to_owned),
                record.map(str::to_owned),
            ))
        };
        assert_eq!(
            who(Some("w-1"), None).unwrap(),
            "/v1/landings?session_id=w-1"
        );
        assert_eq!(
            who(Some("w-1"), Some("rec:2")).unwrap(),
            "/v1/landings?session_id=w-1&task_id=rec:2"
        );
        let outside = who(None, None).unwrap_err();
        assert!(outside.contains("needs a pull request"), "{outside}");
        for odd in ["a&task_id=other", "a b", "a%26", "a#x", "é"] {
            assert!(who(Some(odd), None).is_err(), "{odd}");
        }

        let left = json!({"repo": "a/b", "pr": 1, "phase": "abandoned", "detail": "cancelled"});
        assert_eq!(
            cancelled(&left, false),
            "Stopped watching: a/b#1  abandoned  0/0 checks  cancelled"
        );
        // The guard's refusals are JSON; older answers are text.
        assert_eq!(
            reason(r#"{"error":"send the local\u001b token"}"#),
            "send the local token"
        );
        assert_eq!(reason(" plain text\n"), "plain text");
    }

    #[test]
    fn joining_a_watch_keeps_the_change_target_in_the_merge_hint() {
        for url in [
            "https://gitlab.com/acme/platform/api/-/merge_requests/12",
            "https://dev.azure.com/acme/platform/_git/api/pullrequest/12",
            "https://github.com/acme/api/pull/12",
        ] {
            let text = registered(&json!({
                "created": false, "landing": {"url": url, "merge": false}
            }));
            assert!(text.contains(url), "{text}");
            assert!(text.contains("`vapor land --merge <url>`"), "{text}");
            assert!(!text.contains("`vapor land --merge`"), "{text}");
        }
    }

    #[test]
    fn messages_distinguish_watching_a_change_from_withdrawing_auto_merge() {
        for url in [
            "https://lists.sr.ht/~alice/dev/patches/77",
            "https://reviews.example/D48210",
            "https://tangled.org/@alice.bsky.social/vapor/pulls/17",
        ] {
            for merge in [false, true] {
                let text = registered(&json!({
                    "created": false, "landing": {"url": url, "merge": merge}
                }));
                assert!(text.contains("watch only"), "{text}");
                assert!(
                    !text.contains("--merge") && !text.contains("queues"),
                    "{text}"
                );
            }
        }
        for url in [
            "https://gitlab.com/acme/platform/api/-/merge_requests/12",
            "https://git.example/team/api/pull/12",
            "https://dev.azure.com/acme/ops/_git/api/pullrequest/12",
            "https://codeberg.org/team/api/pulls/12",
        ] {
            let mut row = json!({
                "url": url, "repo": "team/api", "pr": 12, "cannot_message": true,
                "merge_recall": "failed", "phase": "abandoned"
            });
            let warning = registered(&json!({"landing": row}));
            assert!(!warning.contains("gh pr checks"), "{warning}");
            for phase in ["abandoned", "merging"] {
                row["phase"] = phase.into();
                let text = cancelled(&row, true);
                assert!(!text.contains("gh pr merge"), "{text}");
                assert!(text.contains("forge"), "{text}");
            }
        }
        let github = json!({
            "url": "https://github.com/team/api/pull/12", "pr": 12, "repo": "team/api",
            "merge_recall": "recalled", "phase": "abandoned"
        });
        let text = cancelled(&github, true);
        assert!(text.contains("merge queue"), "{text}");
        assert!(!text.contains("does not merge on its own"));
    }

    #[test]
    fn a_cancel_says_what_became_of_the_queued_merge() {
        let left = |recall: Option<&str>, detail: &str| {
            let mut left = json!({"repo": "a/b", "pr": 1, "url": "https://github.com/a/b/pull/1", "phase": "abandoned", "detail": detail});
            if let Some(recall) = recall {
                left["merge_recall"] = recall.into();
            }
            left
        };
        let stopped = "Stopped watching: a/b#1  abandoned  0/0 checks  cancelled";
        let by_hand = "run `gh pr merge --disable-auto 1 -R a/b`.";
        assert_eq!(
            cancelled(&left(Some("recalled"), "cancelled; merge recalled"), true),
            format!(
                "{stopped}; merge recalled\nVapor found no pending auto-merge. Check the forge for a separate merge queue entry."
            )
        );
        assert_eq!(
            cancelled(
                &left(Some("merged"), "cancelled; the pull request merged first"),
                true
            ),
            format!(
                "{stopped}; the pull request merged first\nThe pull request merged before the queued merge could be recalled."
            )
        );
        // A recall that failed, and an outcome a later daemon adds, name the command.
        for recall in ["failed", "unknown"] {
            let said = cancelled(&left(Some(recall), "cancelled"), false);
            assert!(
                said.contains("could not recall") && said.ends_with(by_hand),
                "{said}"
            );
        }
        // A merge the landing did not queue, or a daemon from before the recall.
        let theirs = cancelled(&left(None, "cancelled"), true);
        assert_eq!(
            theirs,
            format!(
                "{stopped}\nA queued merge may remain on the pull request. To withdraw it, {by_hand}"
            )
        );
        // The daemon did not end the landing within the wait.
        let busy = json!({"repo": "a/b", "pr": 1, "url": "https://github.com/a/b/pull/1", "phase": "merging", "cancelling": true});
        let said = cancelled(&busy, true);
        assert!(
            said.starts_with(
                "vapord has not finished cancelling: a/b#1  merging  0/0 checks  cancelling\nThe cancel is stored."
            ),
            "{said}"
        );
        assert!(said.ends_with(by_hand), "{said}");
        // A daemon from before the stored cancel is not said to have stored it.
        let older = json!({"repo": "a/b", "pr": 1, "url": "https://github.com/a/b/pull/1", "phase": "merging"});
        let said = cancelled(&older, true);
        assert!(
            said.starts_with(
                "vapord has not finished cancelling: a/b#1  merging  0/0 checks\nvapord ends the landing when its call to the forge ends. `vapor land --list`"
            ),
            "{said}"
        );
        assert!(
            !said.contains("stored") && said.ends_with(by_hand),
            "{said}"
        );
    }

    #[test]
    fn a_session_that_cannot_be_messaged_is_told_to_watch_the_checks() {
        let reply = json!({"created": true, "landing": {
            "url": "https://github.com/a/b/pull/7", "repo": "a/b", "pr": 7, "merge": true,
            "cannot_message": true,
        }});
        assert_eq!(
            registered(&reply),
            "vapord is watching https://github.com/a/b/pull/7 and queues the merge when the required checks pass.\nThis session cannot be messaged: its wrapper has not asked vapord for a line, and a wrapper started before Vapor 0.7.8 never does. Watch the checks yourself with `gh pr checks 7 -R a/b --watch --required --fail-fast`. A session started again receives the lines."
        );
        let listed = json!({"repo": "a/b", "pr": 7, "phase": "checking", "cannot_message": true});
        assert_eq!(
            line(&listed),
            "a/b#7  checking  0/0 checks  cannot message its session"
        );
        // The wrapper's marker: set and not empty.
        assert!(types_lines(Some("1".into())));
        assert!(!types_lines(None) && !types_lines(Some(String::new())));
        assert!(!types_lines(Some(" ".into())));
    }

    #[test]
    fn outside_a_session_the_command_fails_with_one_sentence() {
        let err = identity(None, None).unwrap_err();
        assert_eq!(err, OUTSIDE);
        assert!(err.contains("inside a Vapor session") && err.contains("gh pr checks --watch"));
        assert_eq!(identity(Some(" ".into()), Some(String::new())), Err(err));
        assert_eq!(
            identity(Some("w1".into()), None),
            Ok((Some("w1".into()), None))
        );
        assert_eq!(
            identity(Some("w1".into()), Some("record-1".into())),
            Ok((Some("w1".into()), Some("record-1".into())))
        );
    }

    #[test]
    fn answers_print_without_control_characters() {
        let reply = json!({"created": true, "landing": {
            "url": "https://github.com/a/b/pull/1\u{1b}[2J", "merge": true,
        }});
        let text = registered(&reply);
        assert_eq!(
            text,
            "vapord is watching https://github.com/a/b/pull/1[2J and queues the merge when the required checks pass.\nEnd your turn. Vapor reports a failed check or a merge in this session."
        );
        let watch = json!({"landing": {"url": "u", "merge": false}});
        assert!(registered(&watch).starts_with("vapord is watching u. It queues no merge.\n"));
        let joined_watch = json!({"created": false, "landing": {"url": "u", "merge": false}});
        assert_eq!(registered(&joined_watch), registered(&watch));
        let rebase = json!({"created": true, "landing": {
            "url": "u", "merge": true, "merge_method": "rebase",
        }});
        assert!(registered(&rebase).starts_with(
            "vapord is watching u and queues a rebase merge when the required checks pass.\n"
        ));

        let landing = json!({
            "id": "l-1", "repo": "a/b", "pr": 1, "phase": "failed", "checks_passed": 2,
            "checks_total": 3, "detail": "build\u{7} failed\nx", "merge": false,
        });
        assert_eq!(
            line(&landing),
            "a/b#1  failed  2/3 checks  watch only  build failed x"
        );
        let rebase_line = json!({
            "id": "l-2", "repo": "a/b", "pr": 2, "phase": "checking", "checks_passed": 1,
            "checks_total": 3, "merge": true, "merge_method": "rebase",
        });
        assert_eq!(line(&rebase_line), "a/b#2  checking  1/3 checks  rebase");
    }

    #[test]
    fn cancel_picks_the_one_running_landing_it_names() {
        let landing = |id: &str, repo: &str, pr: u64, phase: &str| json!({"id": id, "repo": repo, "pr": pr, "phase": phase, "merge": true});
        let list = [
            landing("l-1", "a/b", 1, "merged"),
            landing("l-2", "a/b", 2, "checking"),
            landing("l-3", "c/d", 2, "failed"),
        ];
        assert_eq!(pick(&list[..2], None).unwrap(), "l-2");
        assert!(pick(&list, None).unwrap_err().starts_with("2 landings"));
        assert_eq!(pick(&list, Some(&("C/D".into(), 2))).unwrap(), "l-3");
        assert!(pick(&list, Some(&("a/b".into(), 1))).is_err());
        assert!(pick(&[], None).is_err());
    }

    #[tokio::test]
    async fn wait_until_done_polls_loopback_daemon_and_returns_exit_codes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        async fn serve_script(
            replies: Vec<(&'static str, Value)>,
        ) -> (String, tokio::task::JoinHandle<Vec<(String, String)>>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = tokio::spawn(async move {
                let mut seen = Vec::new();
                for (expected_path, reply) in replies {
                    let (mut stream, _) =
                        tokio::time::timeout(Duration::from_secs(5), listener.accept())
                            .await
                            .expect("accept timed out")
                            .unwrap();
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let header_end = loop {
                        let n =
                            tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                                .await
                                .expect("read timed out")
                                .unwrap();
                        assert!(n > 0);
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let req_line = head.lines().next().unwrap().to_owned();
                    assert!(
                        req_line.starts_with(&format!("POST {expected_path} ")),
                        "{req_line}"
                    );
                    assert!(
                        head.to_ascii_lowercase()
                            .contains("authorization: bearer test-wait-token"),
                        "{head}"
                    );
                    let content_len = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    while buf.len() < header_end + content_len {
                        let n = stream.read(&mut chunk).await.unwrap();
                        assert!(n > 0);
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let req_body =
                        String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                            .into_owned();
                    seen.push((req_line, req_body));
                    let payload = reply.to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
                seen
            });
            (format!("http://{addr}"), handle)
        }

        // 1. Merge success after one pending poll -> exit 0, with stale_sha forwarded.
        let (url, server) = serve_script(vec![
            (
                "/v1/landings/wait",
                json!({
                    "created": false,
                    "waiter_id": "w-1234",
                    "watched_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "stale_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "landing": { "id": "l-84", "repo": "vaportown/vapor", "pr": 84, "merge": true }
                }),
            ),
            (
                "/v1/landings/l-84/wait",
                json!({ "done": false, "exit_code": 0, "landing": { "id": "l-84" } }),
            ),
            (
                "/v1/landings/l-84/wait",
                json!({
                    "done": true,
                    "exit_code": 0,
                    "ack_seq": 7,
                    "summary": "Pull request vaportown/vapor#84 merged (bbbbbbb).\u{1b}[2J",
                    "landing": { "id": "l-84" }
                }),
            ),
            (
                "/v1/landings/l-84/wait",
                json!({
                    "done": true,
                    "exit_code": 0,
                    "ack_seq": 7,
                    "landing": { "id": "l-84" }
                }),
            ),
        ])
        .await;
        let client = VaporClient::new(&url, None).unwrap();
        let req_body = json!({
            "repo": "vaportown/vapor",
            "pr": 84,
            "url": "https://github.com/vaportown/vapor/pull/84",
            "merge": true,
        });
        let (code, summary) = wait_until_done_with(&client, &req_body, Some("test-wait-token"))
            .await
            .unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            summary,
            "Pull request vaportown/vapor#84 merged (bbbbbbb).[2J"
        );
        let calls = server.await.unwrap();
        assert_eq!(calls.len(), 4);
        let poll_json: Value = serde_json::from_str(&calls[1].1).unwrap();
        assert_eq!(poll_json["waiter_id"], "w-1234");
        assert_eq!(
            poll_json["stale_sha"],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        let ack_json: Value = serde_json::from_str(&calls[3].1).unwrap();
        assert_eq!(ack_json, json!({ "waiter_id": "w-1234", "ack_seq": 7 }));

        // 2. Check failure -> exit 1 with check details preserved across newlines.
        let (url_fail, server_fail) = serve_script(vec![
            (
                "/v1/landings/wait",
                json!({
                    "created": true,
                    "waiter_id": "w-5678",
                    "watched_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "landing": { "id": "l-85", "repo": "vaportown/vapor", "pr": 85, "merge": false }
                }),
            ),
            (
                "/v1/landings/l-85/wait",
                json!({
                    "done": true,
                    "exit_code": 1,
                    "summary": "The check Required failed on pull request vaportown/vapor#85 at commit aaaaaaa.\nCheck URL: https://github.com/vaportown/vapor/actions/runs/1/job/2",
                    "landing": { "id": "l-85" }
                }),
            ),
        ])
        .await;
        let client_fail = VaporClient::new(&url_fail, None).unwrap();
        let (code_fail, summary_fail) =
            wait_until_done_with(&client_fail, &req_body, Some("test-wait-token"))
                .await
                .unwrap();
        assert_eq!(code_fail, 1);
        assert!(
            summary_fail
                .contains("Check URL: https://github.com/vaportown/vapor/actions/runs/1/job/2")
        );
        server_fail.await.unwrap();
    }

    #[tokio::test]
    async fn pushed_branch_head_sha_handles_upstream_mismatch_force_push_and_remote_ahead() {
        assert_eq!(parse_git_sha40(""), None);
        assert_eq!(
            parse_git_sha40("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"),
            None
        );
        assert_eq!(
            parse_git_sha40("  0123456789abcdef0123456789abcdef01234567\n"),
            Some("0123456789abcdef0123456789abcdef01234567".into())
        );
        assert_eq!(
            parse_view_with_head(
                r#"{"number":84,"url":"https://github.com/vaportown/vapor/pull/84","headRefOid":"0123456789abcdef0123456789abcdef01234567"}"#
            ),
            Some((
                "vaportown/vapor".into(),
                84,
                "https://github.com/vaportown/vapor/pull/84".into(),
                Some("0123456789abcdef0123456789abcdef01234567".into()),
            ))
        );
        assert_eq!(
            parse_view_with_head(
                r#"{"number":84,"url":"https://github.com/vaportown/vapor/pull/84"}"#
            ),
            Some((
                "vaportown/vapor".into(),
                84,
                "https://github.com/vaportown/vapor/pull/84".into(),
                None,
            ))
        );

        let dir = tempfile::tempdir().unwrap();
        let remote = dir.path().join("remote.git");
        let local = dir.path().join("local");
        let other = dir.path().join("other");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {:?}", out);
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        git(dir.path(), &["init", "--bare", remote.to_str().unwrap()]);
        git(
            dir.path(),
            &["clone", remote.to_str().unwrap(), local.to_str().unwrap()],
        );
        std::fs::write(local.join("a.txt"), "main\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["commit", "-m", "main"]);
        let sha_main = git(&local, &["rev-parse", "HEAD"]);
        git(&local, &["push", "-u", "origin", "HEAD:main"]);
        git(&local, &["fetch", "origin"]);

        // 1. `git checkout -b feat/topic origin/main` sets `@{u}` to `origin/main` (`sha_main`).
        // Before `feat/topic` is pushed, `pushed_branch_head_sha_in` must NOT return `sha_main` or unpushed `sha_b1`.
        git(&local, &["checkout", "-b", "feat/topic", "origin/main"]);
        std::fs::write(local.join("a.txt"), "b1\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["commit", "-m", "b1"]);
        let sha_b1 = git(&local, &["rev-parse", "HEAD"]);
        assert_eq!(git(&local, &["rev-parse", "@{u}"]), sha_main);
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_main)).await,
            None
        );

        // 2. `git push origin HEAD` without `-u` leaves `@{u}` at `origin/main`, while updating
        // `refs/remotes/origin/feat/topic` to `sha_b1`.
        git(&local, &["push", "origin", "HEAD"]);
        assert_eq!(git(&local, &["rev-parse", "@{u}"]), sha_main);
        // No lag (`forge_head_sha == sha_b1`) -> None.
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_b1)).await,
            None
        );

        // Fast-forward push `sha_b2` via `git push origin HEAD` (still without `-u`) while forge lags on `sha_b1`.
        std::fs::write(local.join("a.txt"), "b2\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["commit", "-m", "b2"]);
        let sha_b2 = git(&local, &["rev-parse", "HEAD"]);
        git(&local, &["push", "origin", "HEAD"]);
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_b1))
                .await
                .as_deref(),
            Some(sha_b2.as_str())
        );

        // 3. Unpushed local commit `sha_unpushed` -> None.
        std::fs::write(local.join("a.txt"), "unpushed\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["commit", "-m", "unpushed"]);
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_b2)).await,
            None
        );

        // 4. Amend / force-push (`sha_b2 -> sha_b2_amended`) while forge still lags on `sha_b2` -> Some(sha_b2_amended).
        git(&local, &["reset", "--hard", &sha_b2]);
        std::fs::write(local.join("a.txt"), "b2-amended\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["commit", "--amend", "-m", "b2-amended"]);
        let sha_b2_amended = git(&local, &["rev-parse", "HEAD"]);
        assert_ne!(sha_b2, sha_b2_amended);
        git(&local, &["push", "--force", "origin", "HEAD"]);
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_b2))
                .await
                .as_deref(),
            Some(sha_b2_amended.as_str())
        );

        // 5. Remote commit `sha_remote_c` pushed ahead of `local` from another clone/web UI:
        // must return None both when `sha_remote_c` is unfetched and when its commit object exists locally.
        git(
            dir.path(),
            &["clone", remote.to_str().unwrap(), other.to_str().unwrap()],
        );
        git(
            &other,
            &["checkout", "-b", "feat/topic", "origin/feat/topic"],
        );
        std::fs::write(other.join("a.txt"), "remote-c\n").unwrap();
        git(&other, &["add", "a.txt"]);
        git(&other, &["commit", "-m", "remote-c"]);
        let sha_remote_c = git(&other, &["rev-parse", "HEAD"]);
        git(&other, &["push", "origin", "HEAD"]);

        // Before fetch: `sha_remote_c` is absent from `local` object store -> None.
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_remote_c)).await,
            None
        );

        // Even if `sha_remote_c` object is present in `local` without updating `refs/remotes/origin/feat/topic`
        // (`sha_b2_amended` is an ancestor of `sha_remote_c`), `is-ancestor` rejects it -> None.
        git(&local, &["fetch", "origin", &sha_remote_c]);
        assert_eq!(
            pushed_branch_head_sha_in(Some(&local), Some(&sha_remote_c)).await,
            None
        );
    }
}
