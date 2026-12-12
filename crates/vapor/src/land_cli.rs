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

const HELP: &str = "Hand a pushed pull or merge request to vapord and end the turn.

  vapor land [<number> | <url>] [--repo <owner/name>] [--no-merge | --merge] [--method <squash|merge|rebase>]
  vapor land --list
  vapor land --cancel [<number> | <url>] [--repo <owner/name>]
  vapor land --forges [--json]

Run it inside a Vapor session after pushing a change request, then end
the turn. Supports GitHub (and Enterprise), GitLab (and self-managed),
Bitbucket, Forgejo/Gitea/Codeberg, Azure DevOps, SourceHut (sr.ht), Gerrit,
Phabricator/Phorge, Tangled, and AWS CodeCommit URLs. vapord watches the
checks of the head commit, types one line into this session when a check fails,
queues the merge when the required checks pass, and types one line when
merged. A draft and a request labelled `hold` are watched and not merged.
--no-merge watches without merging. --merge upgrades a running watch-only
landing to merge in place. --method selects the merge strategy (`squash` by
default, or `merge` or `rebase`). On GitHub, when auto-merge is disabled on
the repository or the pull request is in clean status, vapord falls back to a
direct merge pinned to the passing head commit.

Without a number or URL, the pull request is the one `gh pr view` finds for the
branch in this folder. --list prints this host's landings. --cancel stops
watching and recalls the merge vapord queued. --forges prints Vapor's forge
coverage matrix. See docs/landing.md and docs/forge-coverage.md.";

const USE: &str = "Run `vapor land --help` for the forms.";
const FALLBACK: &str = "Watch the checks yourself with `gh pr checks --watch`.";
const OUTSIDE: &str = "Run `vapor land` inside a Vapor session (`vapor claude`, `vapor codex`, or `vapor agy`): vapord messages the session that ran it. Outside one, watch the checks with `gh pr checks --watch`.";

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
    let (mut no_merge, mut explicit_merge, mut list, mut cancel, mut forges, mut json) =
        (false, false, false, false, false, false);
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
        if list || cancel || has_merge_flags || target.is_some() || repo.is_some() {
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
        (true, false) if target.is_some() || repo.is_some() || has_merge_flags => {
            Err(format!("--list takes nothing else. {USE}"))
        }
        (true, false) => Ok(Plan::List),
        (false, true) if has_merge_flags => {
            Err(format!("Merge flags do not go with --cancel. {USE}"))
        }
        (false, true) => Ok(Plan::Cancel { target, repo }),
        (false, false) => Ok(Plan::Land {
            target,
            repo,
            merge: !no_merge,
            upgrade_merge: explicit_merge,
            merge_method: merge_method.unwrap_or_default(),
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

/// Reads what `gh pr view --json number,url` printed, preserving the canonical
/// URL (including custom GitHub Enterprise hosts).
fn parse_view(out: &str) -> Option<(String, u64, String)> {
    let value: Value = serde_json::from_str(out.trim()).ok()?;
    let (repo, pr, url) = parse_any_url(value["url"].as_str()?)?;
    (value["number"].as_u64() == Some(pr)).then_some((repo, pr, url))
}

/// Asks `gh` which pull request the branch in this folder has, or which
/// repository `pr` belongs to. The arguments go to `gh` as a list.
async fn view(pr: Option<u64>) -> Result<(String, u64, String), String> {
    let mut command = tokio::process::Command::new("gh");
    command.args(["pr", "view"]);
    if let Some(pr) = pr {
        command.arg(pr.to_string());
    }
    command
        .args(["--json", "number,url"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), command.output())
        .await
        .map_err(|_| "gh did not answer within 20 seconds.".to_owned())?
        .map_err(|err| format!("Could not run gh: {err}."))?;
    parse_view(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        let reason = terminal_safe(String::from_utf8_lossy(&out.stderr).trim());
        let reason = reason.lines().next().unwrap_or("").to_owned();
        if reason.is_empty() {
            "gh found no pull request for this branch. Name one by number or URL.".to_owned()
        } else {
            format!("gh found no pull request here: {reason}")
        }
    })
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
    if !client.endpoint().is_some_and(|e| e.is_local()) {
        return Err(
            "Landings are kept by the daemon on the host the session runs on. Unset VAPOR_DAEMON_URL, or run this command there.".into(),
        );
    }
    let token = match method {
        "GET" => client.bearer_token().map(str::to_owned),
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

/// What a cancel prints: the landing as it is left, and what became of a merge
/// queued for it. `merging` says the landing showed a queued merge before the
/// cancel. A daemon that recalled nothing leaves that merge on the forge, so the
/// sentence names the command that withdraws it.
fn cancelled(left: &Value, merging: bool) -> String {
    let repo = terminal_safe(left["repo"].as_str().unwrap_or(""));
    let pr = left["pr"].as_u64().unwrap_or(0);
    let by_hand = format!("`gh pr merge --disable-auto {pr} -R {repo}`");
    if running(left) {
        // Only a daemon that says it stored the cancel is said to have: one
        // from before that keeps it in memory and recalls no merge.
        let how = if left["cancelling"] == true {
            "The cancel is stored. vapord ends the landing when its call to the forge ends, or when it next starts, and recalls a merge it queued."
        } else {
            "vapord ends the landing when its call to the forge ends."
        };
        return format!(
            "vapord has not finished cancelling: {}\n{how} `vapor land --list` shows the result. To withdraw a queued merge yourself, run {by_hand}.",
            line(left)
        );
    }
    let stopped = format!("Stopped watching: {}", line(left));
    match left["merge_recall"].as_str() {
        Some("recalled") => format!(
            "{stopped}\nThe merge vapord queued is recalled. The pull request does not merge on its own."
        ),
        Some("merged") => {
            format!("{stopped}\nThe pull request merged before the queued merge could be recalled.")
        }
        Some(_) => format!(
            "{stopped}\nvapord could not recall the merge it queued, so the pull request can merge when its checks pass. To withdraw the merge, run {by_hand}."
        ),
        None if merging => format!(
            "{stopped}\nA queued merge may remain on the pull request. To withdraw it, run {by_hand}."
        ),
        None => stopped,
    }
}

/// What a registration prints. A landing whose session cannot be messaged is
/// registered all the same, and the second line says to watch the checks.
fn registered(reply: &Value) -> String {
    let landing = &reply["landing"];
    let url = terminal_safe(landing["url"].as_str().unwrap_or("the pull request"));
    let first = if landing["merge"] == false {
        if reply["created"] == false {
            format!(
                "vapord is watching {url}. It queues no merge (run `vapor land --merge` to enable merging)."
            )
        } else {
            format!("vapord is watching {url}. It queues no merge.")
        }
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
        let repo = terminal_safe(landing["repo"].as_str().unwrap_or(""));
        let pr = landing["pr"].as_u64().unwrap_or(0);
        return format!(
            "{first}\nThis session cannot be messaged: its wrapper has not asked vapord for a line, and a wrapper started before Vapor 0.7.8 never does. Watch the checks yourself with `gh pr checks {pr} -R {repo} --watch --required --fail-fast`. A session started again receives the lines."
        );
    }
    format!(
        "{first}\nEnd your turn. A line arrives in this session if a check fails and when the pull request merges."
    )
}

/// Whether this session's wrapper said it types the lines the daemon holds for
/// the session. A wrapper from before the marker leaves it unset.
fn types_lines(marker: Option<String>) -> bool {
    marker.is_some_and(|value| !value.trim().is_empty())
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
                    "{:<26} {:<16} {:<24} {:<28} SELF-HOSTED",
                    "FORGE", "DISCOVERY", "LAND CHECKS", "MERGE & RECALL"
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
        } => {
            let (session, record) = identity_from_env()?;
            let failed = |reason: String| format!("{reason} {FALLBACK}");
            let (repo, pr, explicit_url) = resolve(target, repo).await.map_err(failed)?;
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
            let client = VaporClient::from_env().map_err(failed)?;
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
    fn a_cancel_says_what_became_of_the_queued_merge() {
        let left = |recall: Option<&str>, detail: &str| {
            let mut left = json!({"repo": "a/b", "pr": 1, "phase": "abandoned", "detail": detail});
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
                "{stopped}; merge recalled\nThe merge vapord queued is recalled. The pull request does not merge on its own."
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
        let busy = json!({"repo": "a/b", "pr": 1, "phase": "merging", "cancelling": true});
        let said = cancelled(&busy, true);
        assert!(
            said.starts_with(
                "vapord has not finished cancelling: a/b#1  merging  0/0 checks  cancelling\nThe cancel is stored."
            ),
            "{said}"
        );
        assert!(said.ends_with(by_hand), "{said}");
        // A daemon from before the stored cancel is not said to have stored it.
        let older = json!({"repo": "a/b", "pr": 1, "phase": "merging"});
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
            "vapord is watching https://github.com/a/b/pull/1[2J and queues the merge when the required checks pass.\nEnd your turn. A line arrives in this session if a check fails and when the pull request merges."
        );
        let watch = json!({"landing": {"url": "u", "merge": false}});
        assert!(registered(&watch).starts_with("vapord is watching u. It queues no merge.\n"));
        let joined_watch = json!({"created": false, "landing": {"url": "u", "merge": false}});
        assert!(
            registered(&joined_watch)
                .starts_with("vapord is watching u. It queues no merge (run `vapor land --merge` to enable merging).\n")
        );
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
}
