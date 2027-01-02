// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor mission`, for people and for the sessions of a mission.
//!
//! The daemon decides who may do what. This file turns words into a request, and its answer
//! into words.

mod repairs;
mod watch;

use crate::VaporClient;
use crate::client::{DaemonEndpoint, RequestFailure};
use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;
use vapor_core::missions::{check_in, findings, grouped, report_pause};
use vapor_core::usage_outlook::{clock, when};
use vapor_home::markdown;
use vapor_home::missions::{activity_label, doing, report_heading, status_heading};
use vapor_home::view::age;
use vapor_proto::home::{Effort, Family, MissionAct, MissionFuel, Secs, SessionState};
use vapor_proto::missions::{
    AutoStop, Bound, Checks, Edit, Entry, EntryKind, Launch, Limit, MissionCheckIn, PauseReason,
    Plan as MissionPlan, ROUTE, Reply, Request, Schedule, Shepherd, Shown, check_ids,
    check_start_key,
};
use vapor_providers::antigravity::parse_rfc3339_to_unix_secs;

/// What a command line asks for.
#[derive(Debug, PartialEq)]
enum Plan {
    Help,
    Preview(String),
    Follow {
        mission: Option<String>,
        log: u32,
    },
    Repairs {
        all: bool,
        json: bool,
        summary: bool,
    },
    Summaries {
        all: bool,
        json: bool,
    },
    Send {
        request: Box<Request>,
        json: bool,
    },
    /// The old spelling of `vapor ask --no-wait`.
    Ask(String),
}

/// The words of a command, and its options. An option in `switches` takes no value.
struct Args<'a> {
    words: Vec<&'a str>,
    options: BTreeMap<&'a str, &'a str>,
    named: Vec<(&'a str, &'a str)>,
}

impl<'a> Args<'a> {
    fn read(args: &'a [String], switches: &[&str], values: &[&str]) -> Result<Self, String> {
        let (mut words, mut options) = (Vec::new(), BTreeMap::new());
        let mut named = Vec::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            if arg == "-" || !arg.starts_with('-') {
                words.push(arg);
                continue;
            }
            let value = if switches.contains(&arg) {
                ""
            } else if values.contains(&arg) {
                args.next()
                    .ok_or_else(|| format!("Write a value after {arg}."))?
            } else {
                return Err(format!("Unknown option {arg}. See vapor mission --help."));
            };
            if matches!(arg, "--watch" | "--wait" | "--source") {
                named.push((arg, value));
                continue;
            }
            if options.insert(arg, value).is_some() {
                return Err(format!("Write {arg} once."));
            }
        }
        Ok(Self {
            words,
            options,
            named,
        })
    }

    fn has(&self, option: &str) -> bool {
        self.options.contains_key(option)
    }

    fn get(&self, option: &str) -> Option<&'a str> {
        self.options.get(option).copied()
    }

    /// A title needs no quotes.
    fn mission(&self) -> Option<String> {
        (!self.words.is_empty()).then(|| self.words.join(" "))
    }
}

/// `read` returns standard input.
fn parse(
    args: &[String],
    now: Secs,
    read: impl Fn() -> Result<String, String>,
) -> Result<Plan, String> {
    let (verb, rest) = match args.split_first() {
        Some((verb, rest)) => (verb.as_str(), rest),
        None => ("list", args),
    };
    if verb == "help" || args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Plan::Help);
    }
    let text = |words: &[&str], what: &str| -> Result<String, String> {
        let text = match words {
            ["-"] => read()?,
            words => words.join(" "),
        };
        if text.trim().is_empty() {
            return Err(format!("Write {what}."));
        }
        Ok(text)
    };
    let mut json = false;
    let request = match verb {
        "create" => {
            let args = Args::read(
                rest,
                &[
                    "--json",
                    "--until-done",
                    "--judge",
                    "--notify-only",
                    "--maintain",
                    "--preview",
                ],
                &[
                    "--folder",
                    "--key",
                    "--every",
                    "--next",
                    "--limit",
                    "--for",
                    "--target",
                    "--flex",
                    "--judge-model",
                    "--judge-effort",
                    "--github-run",
                    "--watch",
                    "--wait",
                    "--watches",
                    "--source",
                    "--max-checks",
                    "--until",
                    "--require-checks",
                ],
            )?;
            // Reject the former two-argument form so the ID cannot become part of the brief.
            if args.words.len() != 1 {
                return Err(
                    "Pass one brief to vapor mission create \"BRIEF\". Use - for standard input."
                        .into(),
                );
            }
            let key = args.get("--key");
            if let Some(key) = key {
                if key.starts_with("--") {
                    return Err("Write a value after --key.".into());
                }
                check_start_key(key)?;
            }
            let folder = start_folder(args.get("--folder"))?;
            let auto_stop = stop_policy(&args, now, false)?.and_then(|a| a.apply(None));
            let brief = text(&args.words, "the mission brief")?;
            check_brief(&brief)?;
            json = args.has("--json");
            let key = key.map(Into::into);
            let require_checks = requirements(&args)?;
            let launch = Launch {
                relative_start: args.has("--every") && !args.has("--next"),
                plan: mission_plan(&args, now, &read)?,
                schedule: schedule(&args, now)?,
                limit: fuel_limit(&args)?.and_then(Limit::fuel),
            };
            launch.check(now)?;
            if auto_stop.is_some() && launch.plan.watches.as_ref().is_some_and(|w| w.maintain) {
                return Err("Choose --maintain for recurring work or automatic completion for a single outcome.".into());
            }
            if args.has("--preview") {
                let root = std::path::Path::new(&folder);
                if !root.is_dir() || root.read_dir().is_err() {
                    return Err("Choose a mission folder that you can open.".into());
                }
                if let Some(ids) = &require_checks {
                    vapor_field::pin_checks(&folder, ids)?;
                }
                if vapor_core::secrets::redact_secrets(&brief) != brief {
                    return Err("Remove possible secrets before previewing a mission.".into());
                }
                let mut review = Vec::<String>::new();
                if let Some(watches) = &launch.plan.watches {
                    watch::verify_scripts(root, watches)?;
                    if watches.sources.values().any(|s| s.person_only()) {
                        review.push("Start these sources from your own terminal. Review network destinations and the contents and digest of each script.".into());
                    }
                    for source in watches
                        .sources
                        .values()
                        .filter(|s| s.kind == vapor_proto::watches::Kind::GithubRun)
                    {
                        if let Some((repo, id)) = source.target.split_once('#') {
                            let run = id.replace('@', "/attempts/");
                            review.push(format!("Verify access with gh api repos/{repo}/actions/runs/{run} --hostname github.com --jq .status"));
                        }
                    }
                    if !watches.watch.is_empty() || !watches.wait.is_empty() {
                        review.push("Watches can wake the manager while unrelated work continues. The preview does not run observers.".into());
                    }
                }
                if !launch.plan.notify_only {
                    let outcome = if auto_stop.is_some() {
                        "When the manager marks the brief complete, scheduled checks stop. A report can leave unassigned findings. Say which repairs to make and how to verify them."
                    } else {
                        "Confirm the outcome and evidence."
                    };
                    review.extend([
                        outcome.into(),
                        "Check access and allowed actions in the worker folder.".into(),
                        "Decide what to skip, retry, report, or escalate.".into(),
                    ]);
                }
                if let Some((repo, id)) = launch
                    .plan
                    .github_run
                    .as_deref()
                    .and_then(|r| r.split_once('#'))
                {
                    review.push(format!("Verify access with gh api repos/{repo}/actions/runs/{id} --hostname github.com --jq .status"));
                }
                if require_checks.is_some() {
                    review.push(
                        "Required checks need a replay by the person outside a session.".into(),
                    );
                }
                let until = auto_stop.and_then(|p| p.until);
                if launch.plan.report_at.is_some() {
                    review.push("With --for, Vapor pauses the mission automatically at the report time, even if work remains.".into());
                }
                if launch.schedule.is_some() && auto_stop.is_some_and(|p| p.max_checks.is_some()) {
                    review.push(
                        "--max-checks counts manager checks. Scheduled worker runs can differ."
                            .into(),
                    );
                }
                if until.is_some() || auto_stop.is_some_and(|p| p.max_checks.is_some()) {
                    review.push("At the bound, an unfinished mission asks for an extension. Use --for for a report without a question.".into());
                }
                if let Some(Schedule::Every { next, .. }) = launch.schedule
                    && launch
                        .plan
                        .report_at
                        .into_iter()
                        .chain(until)
                        .any(|at| at <= next)
                {
                    review.push(if launch.plan.watches.is_some() {
                        "The deadline falls on or before the first scheduled wake. A watch or wait can wake the manager earlier."
                    } else {
                        "The deadline falls on or before the first scheduled wake. Choose an earlier start to run work."
                    }.into());
                }
                let preview = serde_json::json!({
                    "brief": brief, "folder": folder, "launch": launch, "auto_stop": auto_stop,
                    "require_checks": require_checks, "key": key,
                    "review": review,
                });
                return Ok(Plan::Preview(
                    serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?,
                ));
            }
            if launch != Launch::default() {
                Request::CreatePlanned {
                    brief,
                    folder,
                    key,
                    auto_stop,
                    require_checks: require_checks.unwrap_or_default(),
                    launch,
                }
            } else if let Some(require_checks) = require_checks {
                Request::CreateChecked {
                    brief,
                    folder,
                    key,
                    auto_stop,
                    require_checks,
                }
            } else {
                Request::Create {
                    brief,
                    folder,
                    key,
                    auto_stop,
                }
            }
        }
        "repairs" => {
            let args = Args::read(rest, &["--all", "--json", "--summary"], &[])?;
            if !args.words.is_empty() {
                return Err("Use vapor mission repairs [--all] [--summary] [--json].".into());
            }
            return Ok(Plan::Repairs {
                all: args.has("--all"),
                summary: args.has("--summary"),
                json: args.has("--json"),
            });
        }
        "list" => {
            let args = Args::read(rest, &["--all", "--json", "--summary"], &[])?;
            if !args.words.is_empty() {
                return Err("list takes no title. See vapor mission --help.".into());
            }
            json = args.has("--json");
            let all = args.has("--all");
            if args.has("--summary") {
                return Ok(Plan::Summaries { all, json });
            }
            Request::List {
                all,
                summary: false,
            }
        }
        "show" => {
            let args = Args::read(rest, &["--json", "--follow"], &["--log"])?;
            json = args.has("--json");
            let mission = args.mission();
            let log = number(args.get("--log"), "--log")?.unwrap_or(10);
            if args.has("--follow") {
                if json {
                    return Err("Use --follow for the live log or --json for a snapshot.".into());
                }
                return Ok(Plan::Follow { mission, log });
            }
            Request::Show { mission, log }
        }
        "log" => {
            let args = Args::read(rest, &["--result", "--problem"], &["--to"])?;
            Request::Log {
                to: args.get("--to").map(Into::into),
                kind: match (args.has("--result"), args.has("--problem")) {
                    (true, true) => return Err("Use --result or --problem, not both.".into()),
                    (true, false) => EntryKind::Result,
                    (false, true) => EntryKind::Problem,
                    (false, false) => EntryKind::Note,
                },
                text: text(&args.words, "what to add to the log")?,
                key: crate::shared::request_id(),
            }
        }
        "edit" => {
            let mut args = Args::read(
                rest,
                &[
                    "--brief-stdin",
                    "--until-done",
                    "--keep-going",
                    "--clear-checks",
                    "--replace-plan",
                    "--judge",
                    "--notify-only",
                    "--maintain",
                    "--json",
                ],
                &[
                    "--require-checks",
                    "--title",
                    "--for",
                    "--target",
                    "--flex",
                    "--judge-model",
                    "--judge-effort",
                    "--github-run",
                    "--watch",
                    "--wait",
                    "--watches",
                    "--source",
                    "--folder",
                    "--every",
                    "--next",
                    "--workers",
                    "--models",
                    "--limit",
                    "--max-checks",
                    "--until",
                ],
            )?;
            json = args.options.remove("--json").is_some();
            let brief = args.has("--brief-stdin").then(&read).transpose()?;
            Request::Edit {
                mission: args.mission(),
                edit: edit(&args, brief, now, &read)?,
            }
        }
        "route" => {
            use vapor_proto::missions::repairs::RouteAction;
            let args = Args::read(
                rest,
                &["--all", "--preview", "--accept", "--remove", "--json"],
                &["--from", "--to", "--prefix"],
            )?;
            if !args.words.is_empty() {
                return Err("Use --from and --to with the two mission IDs.".into());
            }
            let id = |option| {
                args.get(option)
                    .filter(|s| s.starts_with("m-") && vapor_proto::watches::valid_name(s))
                    .map(str::to_owned)
                    .ok_or_else(|| format!("Give a mission ID with {option}."))
            };
            let from = id("--from")?;
            let to = id("--to")?;
            if from == to {
                return Err("Choose a different mission for repairs.".into());
            }
            let prefix = match (args.get("--prefix"), args.has("--all")) {
                (Some(p), false) if vapor_proto::watches::valid_name(p) => p,
                (None, true) => "*",
                _ => return Err("Choose one literal --prefix or use --all.".into()),
            };
            let action = match (
                args.has("--preview"),
                args.has("--accept"),
                args.has("--remove"),
            ) {
                (_, false, false) => RouteAction::Preview,
                (false, true, false) => RouteAction::Accept,
                (false, false, true) => RouteAction::Remove,
                _ => return Err("Choose one of --preview, --accept, or --remove.".into()),
            };
            json = args.has("--json");
            Request::Route {
                from,
                to,
                prefix: prefix.into(),
                action,
            }
        }
        "take" => {
            let args = Args::read(
                rest,
                &["--json"],
                &["--from", "--mission", "--replace-owner"],
            )?;
            let mut unique = std::collections::BTreeSet::new();
            if !(1..=findings::MAX_FINDINGS).contains(&args.words.len())
                || args
                    .words
                    .iter()
                    .any(|key| !vapor_proto::watches::valid_name(key) || !unique.insert(*key))
            {
                return Err("Give one or more distinct finding keys.".into());
            }
            json = args.has("--json");
            Request::Take {
                from: args
                    .get("--from")
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Name the reporting mission with --from ID.")?
                    .into(),
                mission: args.get("--mission").map(Into::into),
                replace_owner: args.get("--replace-owner").map(Into::into),
                keys: args.words.into_iter().map(Into::into).collect(),
            }
        }
        "watch" | "wait" | "cancel" | "track" | "finding" | "repair" | "signal"
            if !rest.iter().any(|arg| arg == "--json-stdin") =>
        {
            let (request, wants_json) = watch::arrange(verb, rest)?;
            json = wants_json;
            request
        }
        "worker" => worker(rest, text)?,
        "pause" | "resume" | "archive" | "reopen" => {
            let options = if verb == "resume" {
                &["--after-report"][..]
            } else {
                &[]
            };
            let args = Args::read(rest, &[], options)?;
            let mission = args.mission();
            let act = match args.get("--after-report") {
                Some(value) => {
                    let revision = value
                        .parse()
                        .ok()
                        .filter(|_| mission.is_some())
                        .ok_or("Use the ID and report revision from vapor mission show ID.")?;
                    MissionAct::ResumeAfterReport { revision }
                }
                None => match verb {
                    "pause" => MissionAct::Pause,
                    "resume" => MissionAct::Resume,
                    "archive" => MissionAct::Archive,
                    _ => MissionAct::Reopen,
                },
            };
            Request::Set { mission, act }
        }
        "ask-question" => {
            let args = Args::read(rest, &[], &["--text"])?;
            let words = args.get("--text").map_or(args.words, |text| vec![text]);
            return Ok(Plan::Ask(text(&words, "the question")?));
        }
        old => {
            return Err(match instead(old) {
                Some(instead) => format!("Unknown command vapor mission {old}. {instead}"),
                None => format!("Unknown command {old}. See vapor mission --help."),
            });
        }
    };
    Ok(Plan::Send {
        request: Box::new(request),
        json,
    })
}

fn start_folder(folder: Option<&str>) -> Result<String, String> {
    let path = match folder {
        Some(path) if path.trim().is_empty() || path.starts_with("--") => {
            return Err("Write a path after --folder.".into());
        }
        Some(path) => std::path::absolute(path),
        None => std::env::current_dir(),
    };
    path.map_err(|e| format!("Could not resolve the mission folder. {e}."))?
        .into_os_string()
        .into_string()
        .map_err(|_| "Choose a mission folder with a UTF-8 path.".into())
}

fn worker(
    args: &[String],
    text: impl Fn(&[&str], &str) -> Result<String, String>,
) -> Result<Request, String> {
    let args = Args::read(args, &[], &["--mission", "--model", "--effort"])?;
    let mission = args.get("--mission").map(Into::into);
    let only_for_start = args.has("--model") || args.has("--effort");
    match args.words.as_slice() {
        ["start", brief @ ..] => Ok(Request::StartWorker {
            mission,
            brief: text(brief, "what the worker should do")?,
            model: args.get("--model").map(model).transpose()?,
            effort: args.get("--effort").map(effort).transpose()?,
        }),
        ["tell" | "stop", ..] if only_for_start => {
            Err("--model and --effort are for a new worker.".into())
        }
        ["tell", worker, words @ ..] => Ok(Request::TellWorker {
            mission,
            worker: (*worker).into(),
            text: text(words, "what to tell the worker")?,
        }),
        ["stop", worker] => Ok(Request::StopWorker {
            mission,
            worker: (*worker).into(),
        }),
        _ => Err("Use worker start, worker tell, or worker stop. See vapor mission --help.".into()),
    }
}

fn check_brief(text: &str) -> Result<(), String> {
    // Older versions took a brief as JSON. As text, it would replace the brief with braces.
    if serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text).is_ok() {
        return Err("Write the brief as text, not as JSON.".into());
    }
    Ok(())
}

fn schedule(args: &Args<'_>, now: Secs) -> Result<Option<Schedule>, String> {
    let next = args.get("--next").map(|text| {
        parse_rfc3339_to_unix_secs(text)
            .ok_or("Write --next with a date, a time, and an offset: 2026-12-24T09:00:00-04:00.")
    });
    let schedule = match (args.get("--every"), next.transpose()?) {
        (Some("off"), None) => Some(Schedule::Off),
        (Some(every), next) => {
            let secs = interval(every).ok_or("Write --every as 30m, 12h, 1d, 1w, or off.")?;
            let next = next.unwrap_or_else(|| now.saturating_add(secs));
            Some(Schedule::Every { secs, next })
        }
        (None, Some(_)) => return Err("Use --next together with --every.".into()),
        (None, None) => None,
    };
    Ok(schedule)
}

fn fuel_limit(args: &Args<'_>) -> Result<Option<Limit>, String> {
    let limit = args.get("--limit").map(|fuel| match fuel {
        "off" => Ok(Limit::Off),
        fuel => Limit::read(fuel)
            .map(Limit::Fuel)
            .ok_or("Write --limit as a whole number of fuel, such as 500 or 1,500, or off."),
    });
    Ok(limit.transpose()?)
}

fn mission_plan(
    args: &Args<'_>,
    now: Secs,
    read: &impl Fn() -> Result<String, String>,
) -> Result<MissionPlan, String> {
    let duration = |v: &str| {
        interval(v)
            .filter(|n| *n > 0)
            .ok_or("Choose a duration such as 30m, 1h, or 5d.")
    };
    let report_at = args
        .get("--for")
        .map(duration)
        .transpose()?
        .map(|n| now.saturating_add(n));
    let target = args
        .get("--target")
        .map(|v| Limit::read(v).ok_or("Choose a whole number of fuel for --target."))
        .transpose()?;
    let github_run = args
        .get("--github-run")
        .map(vapor_core::missions::wake::target)
        .transpose()?;
    Ok(MissionPlan {
        watches: watch::settings(args, read)?,
        target,
        report_at,
        github_run,
        flex_secs: args
            .get("--flex")
            .map(duration)
            .transpose()?
            .unwrap_or_default(),
        judge: args.has("--judge"),
        judge_model: args.get("--judge-model").map(model).transpose()?,
        judge_effort: args.get("--judge-effort").map(effort).transpose()?,
        notify_only: args.has("--notify-only"),
    })
}

fn edit(
    args: &Args<'_>,
    brief: Option<String>,
    now: Secs,
    read: &impl Fn() -> Result<String, String>,
) -> Result<Edit, String> {
    if args.options.is_empty() && args.named.is_empty() {
        return Err("Say what to change. See vapor mission --help.".into());
    }
    if let Some(text) = &brief {
        check_brief(text)?;
    }
    let schedule = schedule(args, now)?;
    let plan = mission_plan(args, now, read)?;
    if plan != MissionPlan::default() && !args.has("--replace-plan") {
        return Err(
            "Use --replace-plan and list every wake, report, and pacing option to keep.".into(),
        );
    }
    let models = args.get("--models").map(|names| match names {
        "all" => Ok(Vec::new()),
        names => names.split(',').map(|n| model(n.trim())).collect(),
    });
    Ok(Edit {
        plan: args.has("--replace-plan").then_some(plan),
        title: args.get("--title").map(Into::into),
        brief,
        folder: args.get("--folder").map(Into::into),
        schedule,
        max_workers: number(args.get("--workers"), "--workers")?,
        models: models.transpose()?,
        limit: fuel_limit(args)?,
        auto_stop: stop_policy(args, now, true)?,
        require_checks: requirements(args)?,
    })
}

fn requirements(args: &Args<'_>) -> Result<Option<Vec<String>>, String> {
    let clear = args.has("--clear-checks");
    let Some(value) = args.get("--require-checks") else {
        return Ok(clear.then(Vec::new));
    };
    if clear {
        return Err("Choose --require-checks or --clear-checks.".into());
    }
    let ids = value
        .split(',')
        .map(|s| s.trim().to_owned())
        .collect::<Vec<_>>();
    check_ids(&ids)?;
    Ok(Some(ids))
}

fn stop_policy(args: &Args<'_>, now: Secs, allow_edit: bool) -> Result<Option<AutoStop>, String> {
    let keep_going = allow_edit && args.has("--keep-going");
    let until_done = args.has("--until-done");
    let max_checks = args.get("--max-checks");
    let until = args.get("--until");
    if keep_going {
        if until_done || max_checks.is_some() || until.is_some() {
            return Err(
                "Use --keep-going alone, not with --until-done, --max-checks, or --until.".into(),
            );
        }
        return Ok(Some(AutoStop::Off));
    }
    if !until_done && max_checks.is_none() && until.is_none() {
        return Ok(None);
    }
    let max_checks = match max_checks {
        None => None,
        Some("off") if allow_edit => Some(Bound::Off),
        Some(text) => {
            let n = number(Some(text), "--max-checks")?.unwrap_or(0);
            if n == 0 {
                return Err("Write a whole number of at least 1 after --max-checks.".into());
            }
            Some(Bound::Set(n))
        }
    };
    let until = match until {
        None => None,
        Some("off") if allow_edit => Some(Bound::Off),
        Some(text) if text.trim().is_empty() || text.starts_with("--") => {
            return Err("Write a value after --until.".into());
        }
        Some(text) => {
            if let Some(secs) = interval(text) {
                if secs == 0 {
                    return Err(
                        "Write a positive span after --until, such as 30m, 6h, or 2d.".into(),
                    );
                }
                Some(Bound::Set(now.saturating_add(secs)))
            } else if let Some(at) = parse_rfc3339_to_unix_secs(text) {
                if at <= now {
                    return Err("Write a future time after --until.".into());
                }
                Some(Bound::Set(at))
            } else {
                return Err(
                    "Write --until as a span such as 30m, 6h, or 2d, or a timestamp such as \
                     2026-12-24T09:00:00-04:00."
                        .into(),
                );
            }
        }
    };
    Ok(Some(AutoStop::WhenDone { max_checks, until }))
}

fn number(text: Option<&str>, option: &str) -> Result<Option<u32>, String> {
    text.map(|n| n.parse())
        .transpose()
        .map_err(|_| format!("Write a whole number after {option}."))
}

fn interval(text: &str) -> Option<u64> {
    let (count, unit) = text.split_at_checked(text.len().checked_sub(1)?)?;
    let unit = match unit {
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        "w" => 7 * 86_400,
        _ => return None,
    };
    count.parse::<u64>().ok()?.checked_mul(unit)
}

fn model(name: &str) -> Result<Family, String> {
    let mut all = Family::ALL.into_iter();
    all.find(|f| *f != Family::DeepSeek && f.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("Vapor knows no model called {name}."))
}

fn effort(name: &str) -> Result<Effort, String> {
    let mut all = Effort::ALL.into_iter();
    all.find(|e| e.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("Vapor knows no effort called {name}."))
}

/// What to run in place of a command from before 0.8. These lines go one release later.
fn instead(old: &str) -> Option<&'static str> {
    Some(match old {
        "setup" | "start" => "Run vapor mission create \"BRIEF\".",
        "chat" | "prompt" => "Every mission has a chat. Run vapor, and open the mission.",
        "end" => "Run vapor mission archive.",
        "passes" => "Run vapor mission show.",
        "checkpoint" => "Run vapor mission log --result \"TEXT\". The next check needs no command.",
        "wake" | "signal" => {
            "Run vapor mission log \"TEXT\" --to MISSION. The mission looks at it at once."
        }
        "grant" | "spare" | "pool" | "share" | "limits" => {
            "A mission uses what your logins have. To limit one, see --limit in vapor mission --help."
        }
        "forum-claim" | "forum-claim-id" | "forum-claim-show" => {
            "To tell another mission what you work on, run vapor mission log \"TEXT\" --to MISSION."
        }
        "keep" | "kept" | "command" | "request" | "migrate" => {
            "See vapor mission --help for what a mission can do."
        }
        _ => return None,
    })
}

fn read_stdin() -> Result<String, String> {
    const LONGEST: u64 = 64 * 1024;
    let mut text = String::new();
    std::io::stdin()
        .lock()
        .take(LONGEST + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("Could not read standard input: {e}."))?;
    if text.len() as u64 > LONGEST {
        return Err("Standard input has more than 64 KiB of text.".into());
    }
    Ok(text)
}

/// Preview and enable construct exactly the same brief and schedule.
fn shepherd_plan(
    args: &[String],
    read: impl FnOnce() -> Result<String, String>,
) -> Result<Plan, String> {
    let args = Args::read(
        args,
        &["--enable", "--json", "--instructions-stdin"],
        &["--folder", "--every", "--model"],
    )?;
    if !args.words.is_empty() {
        return Err("Use --instructions-stdin to add instructions to the Shepherd brief.".into());
    }
    let mut schedule = Shepherd::default();
    if let Some(value) = args.get("--model") {
        schedule.model = model(value)?;
    }
    if let Some(value) = args.get("--every") {
        schedule.every_secs = interval(value).ok_or("Write --every as 30m, 2h, 1d, or 1w.")?;
    }
    schedule.check()?;
    let folder = start_folder(args.get("--folder"))?;
    let mut brief = vapor_proto::missions::SHEPHERD_BRIEF.to_owned();
    if args.has("--instructions-stdin") {
        let instructions = read()?;
        let text = instructions.trim();
        if text.is_empty() {
            return Err("Write the project instructions on standard input.".into());
        }
        check_brief(text)?;
        brief.push_str("\nProject instructions\n\n");
        brief.push_str(text);
        brief.push('\n');
    }
    if brief.len() > 20_000 || brief.contains('\0') {
        return Err(
            "Keep the Shepherd brief within 20,000 bytes and remove any null bytes.".into(),
        );
    }
    if vapor_core::secrets::redact_secrets(&brief) != brief {
        return Err("Remove possible secrets from the Shepherd brief.".into());
    }
    let json = args.has("--json");
    if args.has("--enable") {
        return Ok(Plan::Send {
            request: Box::new(Request::Shepherd {
                folder,
                brief,
                schedule,
            }),
            json,
        });
    }
    let text = if json {
        serde_json::json!({
            "folder": folder,
            "model": schedule.model,
            "effort": Shepherd::EFFORT,
            "every_secs": schedule.every_secs,
            "max_workers": Shepherd::WORKERS,
            "brief": brief,
        })
        .to_string()
    } else {
        format!(
            "Preview for {folder}\nOne worker on {} at {} effort, first on enable and then every {}.\nAdd --enable to start.\n\n{brief}",
            schedule.model.name(),
            Shepherd::EFFORT.name(),
            span(schedule.every_secs)
        )
    };
    Ok(Plan::Preview(text))
}

pub(crate) async fn shepherd(args: &[String]) -> Result<i32, String> {
    run_plan(shepherd_plan(args, read_stdin)?).await
}

fn now() -> Secs {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    run_plan(parse(args, now(), read_stdin)?).await
}

async fn run_plan(plan: Plan) -> Result<i32, String> {
    let (request, json, summary) = match plan {
        Plan::Follow { mission, log } => return follow(mission, log).await,
        Plan::Preview(text) => {
            println!("{}", crate::shared::terminal_safe(&text));
            return Ok(0);
        }
        Plan::Help => {
            print!("{}", crate::embedded_text::mission_help()?);
            return Ok(0);
        }
        Plan::Ask(question) => {
            return crate::notification_cli::run_ask(&["--no-wait".into(), question]).await;
        }
        Plan::Repairs { all, json, summary } => return repairs::show(all, json, summary).await,
        Plan::Summaries { all, json } => (Request::List { all, summary: true }, json, true),
        Plan::Send { request, json } => (*request, json, false),
    };
    let mut reply = send(&request, false).await?;
    if summary {
        reply = summary_reply(reply)?;
    }
    let text = if json {
        json_reply(&reply)?
    } else {
        // [missions.stop] A stop limit can pass while the daemon reconnects.
        let now = now();
        let offset = vapor_os::terminal::utc_offset(now).unwrap_or(0);
        words(&request, &reply, now, offset)
    };
    println!("{}", crate::shared::terminal_safe(&text));
    Ok(0)
}

/// Resolve a title once. A rename or a second mission with the same title
/// must never switch the stream to someone else's log.
async fn follow(mut mission: Option<String>, mut log: u32) -> Result<i32, String> {
    use std::io::Write;
    let mut after: Option<(u64, Option<Checks>)> = None;
    loop {
        let Reply::Mission { mission: shown } =
            send(&Request::Show { mission, log }, after.is_some()).await?
        else {
            return Err("Vapor didn't return the mission. Run vapor mission list.".into());
        };
        let id = &shown.mission.id;
        let now = now();
        let offset = vapor_os::terminal::utc_offset(now).unwrap_or(0);
        let lines = if let Some((last, checks)) = after {
            fresh_log(&shown, last, checks.as_ref(), now, offset)
        } else {
            show(&shown, now, offset)
        };
        if !lines.is_empty() {
            writeln!(
                std::io::stdout().lock(),
                "{}",
                crate::shared::terminal_safe(&lines)
            )
            .map_err(|e| e.to_string())?;
        }
        mission = Some(id.clone());
        after = Some((shown.mission.last_line, shown.mission.checks));
        log = 50;
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

fn fresh_log(
    shown: &Shown,
    last: u64,
    previous: Option<&Checks>,
    now: Secs,
    offset: i32,
) -> String {
    let mut lines = Vec::new();
    let mut seen = last;
    for item in shown.log.iter().filter(|e| e.seq > last) {
        if item.seq > seen + 1 {
            lines.push(format!(
                "Missed {} entries. Run vapor mission show {} --log {}.",
                item.seq - seen - 1,
                shown.mission.id,
                shown.mission.last_line.saturating_sub(last)
            ));
        }
        lines.push(format!(
            "{}{}",
            clock(item.at, now, offset),
            entry(item, &shown.mission.id, now)
        ));
        seen = item.seq;
    }
    let checks = shown.mission.checks.as_ref();
    if previous != checks {
        lines.push(checks.map_or_else(|| "Required checks removed.".to_owned(), Checks::summary));
    }
    lines.join("\n")
}

fn json_reply(reply: &Reply) -> Result<String, String> {
    match reply {
        Reply::Missions { missions } => serde_json::to_string_pretty(missions),
        Reply::Summaries { missions } => serde_json::to_string_pretty(missions),
        Reply::Mission { mission } => serde_json::to_string_pretty(mission),
        reply => serde_json::to_string_pretty(reply),
    }
    .map_err(|e| e.to_string())
}

/// [missions.list] The same projection on either end of the socket. An
/// earlier daemon ignores the request hint and sends full records once.
fn summary_reply(reply: Reply) -> Result<Reply, String> {
    let mut missions = match reply {
        Reply::Summaries { missions } => missions,
        Reply::Missions { missions } => missions.iter().map(check_in).collect(),
        _ => return Err("Vapor did not return the mission list.".into()),
    };
    for m in &mut missions {
        let text = markdown::plain(&m.headline);
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        m.headline = vapor_home::view::cut(&line, vapor_core::missions::HEADLINE);
    }
    Ok(Reply::Summaries { missions })
}

async fn send(request: &Request, following: bool) -> Result<Reply, String> {
    let client = VaporClient::from_env()?;
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let (status, reply) = exchange(
        request,
        client.endpoint(),
        crate::client::has_session_credential_env(),
        following,
        |wait| crate::shared::try_authenticated(&client, "POST", ROUTE, Some(&body), wait),
    )
    .await?;
    answer(request, status, &reply)
}

// [missions.list] A session or a stream that already printed a snapshot
// can outlive the service. Let its supervisor start the next copy.
async fn exchange<F>(
    request: &Request,
    endpoint: Option<&DaemonEndpoint>,
    session: bool,
    following: bool,
    mut attempt: impl FnMut(Duration) -> F,
) -> Result<(u16, Vec<u8>), String>
where
    F: Future<Output = Result<(u16, Vec<u8>), RequestFailure>>,
{
    use tokio::time::{Instant, sleep, timeout_at};
    const WAIT: Duration = Duration::from_secs(20);
    let began = Instant::now();
    let mut reply = attempt(WAIT).await;
    // A restart can change the session credential. Authenticate each
    // attempt afresh, and leave time for the service to answer.
    while let Err(RequestFailure::Connect(e)) = &reply
        && e.kind() == std::io::ErrorKind::ConnectionRefused
        && (session || following)
        && matches!(request, Request::Show { .. } | Request::List { .. })
        && endpoint.is_some_and(|at| {
            DaemonEndpoint::parse(crate::client::DEFAULT_DAEMON_URL).is_ok_and(|local| local == *at)
        })
    {
        sleep(Duration::from_secs(1)).await;
        if began.elapsed() >= Duration::from_secs(15) {
            return Err("Vapor couldn't reconnect. Run `vapor daemon status`.".into());
        }
        let left = WAIT.saturating_sub(began.elapsed());
        reply = timeout_at(began + WAIT, attempt(left))
            .await
            .map_err(|_| "HTTP request timed out")?;
    }
    reply.map_err(RequestFailure::service_message)
}

fn answer(request: &Request, status: u16, reply: &[u8]) -> Result<Reply, String> {
    if matches!(status, 400 | 404 | 422 | 426)
        && matches!(
            request,
            Request::CreateChecked { .. }
                | Request::Edit {
                    edit: Edit {
                        require_checks: Some(_),
                        ..
                    },
                    ..
                }
        )
    {
        return Err("The daemon refused the project checks. Use a matching CLI and daemon, then run vapor mission list.".into());
    }
    if matches!(status, 400 | 404 | 422 | 426) && matches!(request, Request::CreatePlanned { .. }) {
        return Err("The daemon refused the mission plan. Check vapor mission list and use a matching CLI and daemon.".into());
    }
    if matches!(status, 400 | 404 | 422 | 426) && matches!(request, Request::Shepherd { .. }) {
        return Err("The daemon refused the Shepherd mission. Check vapor mission list and use a matching CLI and daemon.".into());
    }
    if matches!(status, 404 | 422) && matches!(request, Request::Create { .. }) {
        return Err("The daemon did not accept mission creation. Check vapor mission list before retrying. The CLI and daemon must both support vapor mission create.".into());
    }
    if status == 404 {
        return Err("The running daemon is from another version. Run vapor daemon restart.".into());
    }
    let reply = crate::shared::answer(status, reply)?;
    match serde_json::from_str(&reply) {
        Ok(Reply::Refused { say }) => Err(say),
        Ok(reply) => Ok(reply),
        Err(e) => Err(format!("Vapor could not read the daemon's answer: {e}.")),
    }
}

// ---- Words ----

fn list_rows(missions: &[MissionCheckIn], summary: bool, now: Secs, offset: i32) -> String {
    if missions.is_empty() {
        return "There are no missions. Run vapor mission create \"BRIEF\" to start one.".into();
    }
    let widest = missions.iter().map(|m| m.title.chars().count());
    let widest = widest.max().unwrap_or(0).min(48);
    let row = |m: &MissionCheckIn| {
        let title = vapor_home::view::cut(&m.title, widest);
        let state = list_state(m, now, offset);
        let mut line = format!("{:<10}  {title:<widest$}  {state}", m.id);
        if !summary && m.summary.scalable.is_some_and(|s| s.current(now)) {
            line.push_str("  scalable");
        }
        if !summary && m.summary.incomplete {
            return format!("{line}  History incomplete. Check the log.");
        }
        if m.summary.status_first {
            if !summary {
                return format!("{line}  {}", vapor_home::view::cut(&m.headline, 80));
            }
            line.push_str(&format!("\n  Status  {}", m.headline));
        }
        for report in m.summary.reports() {
            let text = markdown::plain(&report.text);
            let text = if summary {
                text
            } else {
                vapor_home::view::cut(&text, 80)
            };
            if summary {
                line.push('\n');
            }
            line.push_str(&format!("  {}  {text}", report_heading(report, now)));
            if !summary {
                if let Some(earlier) = &m.summary.earlier {
                    let kind = if earlier.kind == EntryKind::Problem {
                        "problem"
                    } else {
                        "result"
                    };
                    line.push_str(&format!("  + earlier {kind} #{}", earlier.seq));
                }
                break;
            }
        }
        if summary && !m.summary.status_first && !m.headline.is_empty() {
            let label = if m.summary.latest.is_some() {
                status_heading(&m.summary)
            } else {
                "Status"
            };
            line.push_str(&format!("\n  {label}  {}", m.headline));
        }
        if summary {
            for note in vapor_home::missions::progress_lines(&m.summary, now) {
                line.push_str(&format!("\n  {note}"));
            }
        }
        line
    };
    missions.iter().map(row).collect::<Vec<_>>().join("\n")
}

fn words(request: &Request, reply: &Reply, now: Secs, offset: i32) -> String {
    match (request, reply) {
        (_, Reply::Missions { missions }) => list_rows(
            &missions.iter().map(check_in).collect::<Vec<_>>(),
            false,
            now,
            offset,
        ),
        (_, Reply::Summaries { missions }) => list_rows(missions, true, now, offset),
        (
            Request::Create { .. } | Request::CreateChecked { .. } | Request::CreatePlanned { .. },
            Reply::Mission { mission },
        ) => {
            let title = vapor_home::view::cut(&mission.mission.title, 48);
            let state = list_state(&check_in(mission), now, offset);
            format!("{}  {title}  {state}", mission.mission.id)
        }
        (Request::Shepherd { .. }, Reply::Mission { mission }) => {
            let id = &mission.mission.id;
            format!(
                "{}\nFollow the log with vapor mission show {id} --follow.",
                show(mission, now, offset)
            )
        }
        (Request::Show { .. }, Reply::Mission { mission }) => show(mission, now, offset),
        (_, Reply::Mission { mission }) => id_and_state(mission, now, offset),
        (
            _,
            Reply::Proposed {
                mission,
                notification,
            },
        ) => format!(
            "The edit to {mission} is waiting in Needs you. Check the answer with vapor notification show {notification}."
        ),
        (
            _,
            Reply::Route {
                from,
                to,
                prefix,
                action,
                eligible,
                held,
            },
        ) => {
            use vapor_proto::missions::repairs::RouteAction;
            let mut lines = vec![match action {
                RouteAction::Preview => format!("Preview · {from} to {to} · P0 and P1 · {prefix}"),
                RouteAction::Accept => format!(
                    "{to} can accept current and future P0 and P1 findings matching {prefix} from {from}."
                ),
                RouteAction::Remove => format!(
                    "Removed route {prefix} from {from} to {to}. Existing owners keep their work."
                ),
            }];
            if *action != RouteAction::Remove {
                lines.push(format!(
                    "Eligible now · {}",
                    if eligible.is_empty() {
                        "none".into()
                    } else {
                        eligible.join(", ")
                    }
                ));
                lines.extend(
                    held.iter()
                        .map(|(key, why)| format!("{key} · {}", why.reason())),
                );
                lines.push("Vapor copies the finding across folders and asks the receiving manager to follow up under its existing brief.".into());
            }
            if *action == RouteAction::Preview {
                lines
                    .push("No changes. From your terminal, add --accept to include current and future matches.".into());
            }
            lines.join("\n")
        }
        (_, Reply::Logged { seq }) => format!("Entry {seq}."),
        (Request::TellWorker { .. }, Reply::Worker { name }) => format!("Told {name}."),
        (Request::StopWorker { .. }, Reply::Worker { name }) => format!("Stopping {name}."),
        (_, Reply::Worker { name }) => format!("Started {name}."),
        (_, Reply::Refused { say }) => say.clone(),
    }
}

// [missions.chat] A title can be a shortened excerpt from a previous brief.
fn id_and_state(shown: &Shown, now: Secs, offset: i32) -> String {
    format!(
        "{}  {}",
        shown.mission.id,
        state(&check_in(shown), now, offset)
    )
}

// [missions.stop] Show the planned pause on creation and in the list.
// The detail view already gives the schedule and both limits separately.
fn list_state(shown: &MissionCheckIn, now: Secs, offset: i32) -> String {
    let mut state = state(shown, now, offset);
    let active = shown.status == vapor_proto::missions::Status::Active;
    if active
        && !shown.summary.status_first
        && let Some(limit) = shown.rejected_action_limit
    {
        state.push_str(&format!(
            ", last answer exceeded {limit} actions (none ran)"
        ));
    }
    if active
        && let Some(at) = shown.report_at
        && at > now
        && shown.until.is_none_or(|end| at < end)
    {
        state.push_str(&format!(
            ", pauses for a report at {}",
            clock(at, now, offset)
        ));
    }
    state
}

fn state(shown: &MissionCheckIn, now: Secs, offset: i32) -> String {
    use vapor_proto::home::MissionState;
    let active = shown.status == vapor_proto::missions::Status::Active;
    let needs_you = shown.state == MissionState::NeedsYou || shown.open_request == Some(true);
    let (mut action, label) = match shown.paused_for_report_at {
        Some(at) => (
            format!(
                "paused automatically at the {} report",
                clock(at, now, offset)
            ),
            "check",
        ),
        None if shown.pause == Some(PauseReason::Failed) => {
            ("failed at a stop limit".into(), "check")
        }
        None if shown.pause == Some(PauseReason::StopLimit) => {
            ("paused at a stop limit".into(), "check")
        }
        None if shown.pause == Some(PauseReason::Complete)
            || (shown.state == MissionState::Done && shown.check_at.is_none()) =>
        {
            ("brief complete, scheduled checks stopped".into(), "check")
        }
        None if needs_you => (
            vapor_home::missions::request_status(active).into(),
            "next check",
        ),
        None if shown.state == MissionState::Done => {
            ("brief complete, still checking".into(), "next check")
        }
        None if shown.state == MissionState::Resting => (
            shown
                .summary
                .activity
                .map_or("active", activity_label)
                .into(),
            "next check",
        ),
        None => match doing(shown.state, shown.working, now, offset) {
            Some(action) => (action, "check"),
            None => ("active".into(), "next check"),
        },
    };
    if needs_you && shown.pause.is_some() {
        action.push_str(", needs you");
    }
    let check = shown
        .check_at
        .map(|at| format!("{label} {}", when(at, now, offset)));
    let earlier = shown.expected_findings.map(findings::earlier_count);
    let parts = [
        Some(action),
        check,
        shown.checks_summary.clone(),
        earlier,
        shown.findings_summary.clone(),
        shown.repairs.and_then(|totals| {
            let n = totals.needs_review.p0 + totals.needs_review.p1;
            match n {
                0 => None,
                1 => Some("1 needs review".into()),
                _ => Some(format!("{n} need review")),
            }
        }),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

// [missions.recover] The log can end at a failed attempt while the retry works.
fn earlier_failures(shown: &Shown, name: &str, now: Secs) -> Option<u64> {
    if shown.mission.status != vapor_proto::missions::Status::Active {
        return None;
    }
    let retries = shown.progress.as_ref()?["worker_retries"].as_array()?;
    let row = retries.iter().find(|r| r["worker"] == name)?;
    if row["retry_at"].as_u64()? > now {
        return None;
    }
    row["failures"].as_u64().filter(|&n| n > 0)
}

fn show(shown: &Shown, now: Secs, offset: i32) -> String {
    let mission = &shown.mission;
    let mut lines = vec![
        mission.title.clone(),
        id_and_state(shown, now, offset),
        mission.folder.clone(),
    ];
    if mission.check_at.is_some()
        && let (Some(every), Some(next)) = (mission.every_secs, mission.run_at)
    {
        let next = when(next, now, offset);
        lines.push(format!(
            "{} every {}, next {next}",
            if shown.plan.as_ref().is_some_and(|p| p.judge) {
                "The manager checks"
            } else {
                "A worker starts"
            },
            span(every)
        ));
    }
    if let Some(effort) = mission.effort {
        let models = mission
            .models
            .iter()
            .map(|model| model.name())
            .collect::<Vec<_>>();
        let allowed = if models.is_empty() {
            "any allowed model".into()
        } else {
            models.join(", ")
        };
        lines.push(format!(
            "Workers use {allowed} at {} effort.",
            effort.name()
        ));
    }
    let complete =
        shown.state == vapor_proto::home::MissionState::Done && mission.check_at.is_none();
    if !complete && let Some(policy) = mission.auto_stop {
        let mut parts = vec!["Checks stop when the brief is complete".to_owned()];
        if let Some(max) = policy.max_checks {
            let word = if max == 1 { "check" } else { "checks" };
            parts.push(format!("at most {max} manager {word}"));
        }
        if let Some(until) = policy.until {
            parts.push(format!("deadline {}", clock(until, now, offset)));
        }
        lines.push(parts.join(", "));
    }
    if let Some(plan) = &shown.plan {
        let paused = report_pause(shown).is_some();
        if paused
            && mission
                .auto_stop
                .zip(shown.progress.as_ref())
                .is_some_and(|(policy, progress)| policy.blocks_report_resume(progress, now))
        {
            lines.push("This mission also reached a stop limit. Review --until and --max-checks before resuming.".into());
        } else if paused {
            lines.push("Resume past report removes only this deadline. You can also run this command in your terminal.".into());
            lines.push(format!(
                "  vapor mission resume {} --after-report {}",
                mission.id, mission.revision
            ));
        } else if !complete && let Some(at) = plan.report_at.filter(|at| *at > now) {
            lines.push(format!("Pause and report at {}", clock(at, now, offset)));
        } else if !complete && let Some(at) = plan.report_at {
            lines.push(format!(
                "Report deadline passed at {}",
                clock(at, now, offset)
            ));
        }
        if let Some(run) = &plan.github_run {
            lines.push(format!("GitHub Actions run {run}"));
        }
        if let Some(target) = plan.target {
            lines.push(format!("Weekly target {} fuel", grouped(target)));
        }
    }
    if let Some(progress) = &shown.progress {
        if let Some(rules) = progress["watches"]["rules"].as_object() {
            for (name, record) in rules {
                let message = record["message"].as_str().unwrap_or_default();
                let next = record["next"]
                    .as_u64()
                    .filter(|t| *t > 0)
                    .map_or(String::new(), |t| format!(" · {}", when(t, now, offset)));
                lines.push(format!("  {name}{next}  {message}"));
            }
        }
        if let Some(objectives) = progress["watches"]["objectives"].as_object() {
            let step = shown
                .summary
                .objectives
                .as_ref()
                .and_then(|s| s.step.as_ref());
            for (key, item) in objectives {
                let state = item["state"].as_str().unwrap_or_default();
                let next = item["next"].as_str().unwrap_or_default();
                let mut line = format!("  {key}  {state}");
                if !next.is_empty() && !step.is_some_and(|s| &s.key == key && s.next == next) {
                    line.push_str("  ");
                    line.push_str(next);
                }
                lines.push(line);
            }
        }
        for line in [&progress["wake"]["reason"], &progress["pace"]["reason"]] {
            if let Some(why) = line.as_str().filter(|s| !s.is_empty()) {
                lines.push(why.into());
            }
        }
    }
    lines.extend(used(mission.limit, shown.fuel));
    if shown.summary.status_first {
        lines.push(markdown::report(&mission.status_line));
    }
    for report in shown.summary.reports() {
        lines.push(report_heading(report, now));
        lines.push(markdown::report(&report.text));
    }
    if shown.summary.latest.is_some()
        && !shown.summary.status_first
        && !mission.status_line.is_empty()
    {
        lines.push(status_heading(&shown.summary).into());
    }
    if !shown.summary.status_first && !mission.status_line.is_empty() {
        lines.push(markdown::report(&mission.status_line));
    }
    lines.extend(vapor_home::missions::progress_lines(
        &check_in(shown).summary,
        now,
    ));
    if !shown.follow_up.routes.is_empty() {
        lines.extend([String::new(), "Repair routes · P0 and P1".into()]);
        for (prefix, route) in &shown.follow_up.routes {
            lines.push(format!(
                "  {prefix} to {} · briefs {} and {}",
                route.to, route.report_brief, route.repair_brief
            ));
        }
    }
    if !shown.findings.is_empty() {
        lines.extend([String::new(), "Findings".into()]);
        let mut items: Vec<_> = shown.findings.iter().collect();
        items.sort_by_key(|(_, item)| item.priority);
        for (key, item) in items {
            let mut who = match item.state {
                vapor_proto::missions::Disposition::Reported => String::new(),
                vapor_proto::missions::Disposition::Transferred => {
                    format!(" · sent to {}", item.to.as_deref().unwrap_or("unknown"))
                }
                _ => format!(" · owner {}", item.to.as_ref().unwrap_or(&mission.id)),
            };
            if let Some(id) = &item.to {
                who.push_str(&format!(" ({})", findings::link_state(shown.links.get(id))));
            }
            if let Some(id) = &item.from {
                who.push_str(&format!(
                    " · from {id} ({})",
                    findings::link_state(shown.links.get(id))
                ));
            }
            lines.push(format!(
                "  {:?} {key} · {} · {}{who}",
                item.priority,
                item.title,
                findings::label(item.state)
            ));
            if let Some(progress) = shown.follow_up.progress.get(key) {
                let mut details = Vec::new();
                if let Some(stage) = progress.stage {
                    details.push(stage.name().to_owned());
                }
                if let Some(pr) = &progress.pr {
                    details.push(pr.clone());
                }
                if let Some(at) = progress.since {
                    details.push(format!("since {}", when(at, now, offset)));
                }
                if progress.stalled {
                    details.push("Check progress".into());
                }
                if let Some(alert) = progress.alert {
                    details.push(alert.reason().into());
                }
                if let Some(at) = progress.review_at {
                    details.push(format!("review {}", when(at, now, offset)));
                }
                if !details.is_empty() {
                    lines.push(format!("    {}", details.join(" · ")));
                }
            }
            lines.push(format!("    {}", markdown::report(&item.detail)));
        }
    }
    if !shown.workers.is_empty() {
        lines.extend([String::new(), "Workers".into()]);
        for worker in &shown.workers {
            let doing = match (&worker.waits, worker.state) {
                (Some(waits), _) => waits,
                (_, Some(SessionState::Working)) => "working",
                (_, Some(SessionState::NeedsYou)) => "needs you",
                (_, Some(SessionState::WaitingForUsage { .. })) => "no usage",
                (_, Some(SessionState::Done)) => "done",
                (_, Some(SessionState::Closed) | None) => "closed",
            };
            let model = [Some(worker.model.name()), worker.effort.map(|e| e.name())];
            let model = model.into_iter().flatten().collect::<Vec<_>>().join(" ");
            let brief = worker.brief.lines().find(|l| !l.trim().is_empty());
            let brief = vapor_home::view::cut(brief.unwrap_or_default().trim(), 80);
            let history = if worker.waits.is_none()
                && worker.state == Some(SessionState::Working)
                && let Some(n) = earlier_failures(shown, &worker.name, now)
            {
                let noun = if n == 1 { "failure" } else { "failures" };
                format!(" ({n} earlier {noun})")
            } else {
                String::new()
            };
            lines.push(format!(
                "  {}  {model}, {doing}{history}: {brief}",
                worker.name
            ));
        }
    }
    lines.extend([String::new(), "Brief".into()]);
    lines.extend(mission.brief.trim_end().lines().map(|l| format!("  {l}")));
    if !shown.log.is_empty() {
        lines.extend([String::new(), "Log".into()]);
        lines.extend(shown.log.iter().map(|e| entry(e, &mission.id, now)));
    }
    lines.join("\n")
}

/// `Used 380 of 500 fuel in 7 days, 940 in all`, as far as Vapor knows.
fn used(limit: Option<u32>, fuel: Option<MissionFuel>) -> Option<String> {
    let limit = limit.map(grouped);
    // At least 0 says nothing.
    let Some(fuel) = fuel.filter(|f| f.week > 0 || !f.week_at_least()) else {
        return limit.map(|limit| format!("At most {limit} fuel in 7 days"));
    };
    let least = |fuel, more| format!("{}{}", if more { "at least " } else { "" }, grouped(fuel));
    let of = limit.map_or(String::new(), |limit| format!(" of {limit}"));
    Some(format!(
        "Used {}{of} fuel in 7 days, {} in all",
        least(fuel.week, fuel.week_at_least()),
        least(fuel.all, fuel.all_at_least())
    ))
}

fn span(secs: u64) -> String {
    for (unit, name) in [(86_400, "d"), (3_600, "h"), (60, "m")] {
        if secs.is_multiple_of(unit) {
            return format!("{}{name}", secs / unit);
        }
    }
    format!("{secs}s")
}

fn entry(entry: &Entry, mission: &str, now: Secs) -> String {
    let by = entry.by(mission);
    let kind = match entry.kind {
        EntryKind::Note | EntryKind::Message => "",
        EntryKind::Brief => " wrote the brief",
        EntryKind::Result => " result",
        EntryKind::Decision => " decision",
        EntryKind::Question => " question",
        EntryKind::Answer => " answer",
        EntryKind::Problem => " problem",
    };
    let head = format!("  {}  {}  {by}{kind}", entry.seq, age(now, entry.at));
    // `show` prints the brief as it is now, so the log needs no copy.
    if entry.kind == EntryKind::Brief {
        return head;
    }
    let prose;
    let message = if matches!(
        entry.author,
        vapor_proto::missions::Author::Person | vapor_proto::missions::Author::Vapor
    ) || entry.kind == EntryKind::Answer
    {
        &entry.text
    } else {
        prose = markdown::report(&entry.text);
        &prose
    };
    let text = message.lines().map(|line| format!("\n     {line}"));
    format!("{head}{}", text.collect::<String>())
}

#[cfg(test)]
#[path = "mission_tests.rs"]
mod tests;
