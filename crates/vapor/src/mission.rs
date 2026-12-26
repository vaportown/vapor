// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor mission`, for people and for the sessions of a mission.
//!
//! The daemon decides who may do what. This file turns words into a request, and its answer
//! into words.

use crate::VaporClient;
use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;
use vapor_core::missions::grouped;
use vapor_core::usage_outlook::{clock, when};
use vapor_home::missions::doing;
use vapor_home::view::age;
use vapor_proto::home::{Effort, Family, MissionAct, MissionFuel, Secs, SessionState};
use vapor_proto::missions::{
    AutoStop, Bound, Edit, Entry, EntryKind, Limit, ROUTE, Reply, Request, Schedule, Shepherd,
    Shown, check_start_key,
};
use vapor_providers::antigravity::parse_rfc3339_to_unix_secs;

const HELP: &str = "\
Keep a piece of work going until it is done.

A mission has a brief, a log, a chat, and workers. Vapor starts the workers and checks on the
mission until its brief is met.

  vapor mission create \"BRIEF\" [--folder PATH] [--key KEY]
                       [--until-done] [--max-checks N] [--until 6h] [--json]
  vapor mission list [--all] [--json]          --all adds archived missions
  vapor mission show [MISSION] [--log N] [--json | --follow]

  vapor mission log \"TEXT\" [--result | --problem] [--to MISSION]
  vapor mission worker start \"BRIEF\" [--model NAME] [--effort LEVEL] [--mission MISSION]
  vapor mission worker tell w2 \"TEXT\" [--mission MISSION]
  vapor mission worker stop w2 [--mission MISSION]

  vapor mission edit [MISSION] [--title TEXT] [--brief-stdin] [--folder PATH]
                     [--every 1d [--next 2026-12-24T09:00:00-04:00] | --every off]
                     [--until-done [--max-checks N|off] [--until 6h|off] | --keep-going]
                     [--workers N] [--models opus,sol | --models all]
                     [--limit 500 | --limit off] [--json]
  vapor mission pause|resume|archive|reopen [MISSION]

You or an agent in a regular Vapor session can start a mission. A mission's own chat and
workers cannot start another one. Work can continue after the session ends.
The mission starts in the current folder unless you set --folder. Repeating the same brief
and folder in the same session returns the same mission. Change --key to start another one.
Use 1 to 128 ASCII letters, digits, dots, hyphens, or underscores for the key.

Add --until-done to stop a mission automatically once its brief is met, with optional
--max-checks N and --until 6h (or an RFC3339 timestamp). At a bound, Vapor pauses and asks
whether to extend or end the mission as failed, defaulting to ending as failed if unanswered.

Use --follow to print new log entries until you press Ctrl+C. The mission keeps running.

MISSION is an ID or a title. Without it, a command acts on the mission of the session that
runs it. You and a mission's own chat can change it. Its workers write to its log.
From a session outside a mission, edit asks you in Needs you before changing a title,
brief, schedule, or worker count. Each approval applies once.
A limit is the most fuel that a mission may use in seven days. One fuel is one US cent at the
price of the API. A mission's chat can lower the limit, and Vapor asks you before it goes up.
Write - in place of TEXT or BRIEF to read it from standard input.";

/// What a command line asks for.
#[derive(Debug, PartialEq)]
enum Plan {
    Help,
    Preview(String),
    Follow {
        mission: Option<String>,
        log: u32,
    },
    Send {
        request: Request,
        json: bool,
    },
    /// The old spelling of `vapor ask --no-wait`.
    Ask(String),
}

/// The words of a command, and its options. An option in `switches` takes no value.
struct Args<'a> {
    words: Vec<&'a str>,
    options: BTreeMap<&'a str, &'a str>,
}

impl<'a> Args<'a> {
    fn read(args: &'a [String], switches: &[&str], values: &[&str]) -> Result<Self, String> {
        let (mut words, mut options) = (Vec::new(), BTreeMap::new());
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
            if options.insert(arg, value).is_some() {
                return Err(format!("Write {arg} once."));
            }
        }
        Ok(Self { words, options })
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
                &["--json", "--until-done"],
                &["--folder", "--key", "--max-checks", "--until"],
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
            Request::Create {
                brief,
                folder,
                key: key.map(Into::into),
                auto_stop,
            }
        }
        "list" => {
            let args = Args::read(rest, &["--all", "--json"], &[])?;
            if !args.words.is_empty() {
                return Err("list takes no title. See vapor mission --help.".into());
            }
            json = args.has("--json");
            Request::List {
                all: args.has("--all"),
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
                &["--brief-stdin", "--until-done", "--keep-going", "--json"],
                &[
                    "--title",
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
                edit: edit(&args, brief, now)?,
            }
        }
        "worker" => worker(rest, text)?,
        "pause" | "resume" | "archive" | "reopen" => Request::Set {
            mission: Args::read(rest, &[], &[])?.mission(),
            act: match verb {
                "pause" => MissionAct::Pause,
                "resume" => MissionAct::Resume,
                "archive" => MissionAct::Archive,
                _ => MissionAct::Reopen,
            },
        },
        "ask-question" => {
            let args = Args::read(rest, &[], &["--text"])?;
            let words = args.get("--text").map_or(args.words, |text| vec![text]);
            return Ok(Plan::Ask(text(&words, "the question")?));
        }
        old => {
            return Err(match instead(old) {
                Some(instead) => format!("vapor mission {old} is gone. {instead}"),
                None => format!("Unknown command {old}. See vapor mission --help."),
            });
        }
    };
    Ok(Plan::Send { request, json })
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

fn edit(args: &Args<'_>, brief: Option<String>, now: Secs) -> Result<Edit, String> {
    if args.options.is_empty() {
        return Err("Say what to change. See vapor mission --help.".into());
    }
    if let Some(text) = &brief {
        check_brief(text)?;
    }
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
    let models = args.get("--models").map(|names| match names {
        "all" => Ok(Vec::new()),
        names => names.split(',').map(|n| model(n.trim())).collect(),
    });
    let limit = args.get("--limit").map(|fuel| match fuel {
        "off" => Ok(Limit::Off),
        fuel => Limit::read(fuel)
            .map(Limit::Fuel)
            .ok_or("Write --limit as a whole number of fuel, such as 500 or 1,500, or off."),
    });
    Ok(Edit {
        title: args.get("--title").map(Into::into),
        brief,
        folder: args.get("--folder").map(Into::into),
        schedule,
        max_workers: number(args.get("--workers"), "--workers")?,
        models: models.transpose()?,
        limit: limit.transpose()?,
        auto_stop: stop_policy(args, now, true)?,
    })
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
    all.find(|f| f.name().eq_ignore_ascii_case(name))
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
    let mut brief = include_str!("shepherd.txt").to_owned();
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
            request: Request::Shepherd {
                folder,
                brief,
                schedule,
            },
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
    run_plan(shepherd_plan(args, read_stdin)?, now()).await
}

fn now() -> Secs {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    let now = now();
    run_plan(parse(args, now, read_stdin)?, now).await
}

async fn run_plan(plan: Plan, now: Secs) -> Result<i32, String> {
    let (request, json) = match plan {
        Plan::Follow { mission, log } => return follow(mission, log).await,
        Plan::Preview(text) => {
            println!("{}", crate::shared::terminal_safe(&text));
            return Ok(0);
        }
        Plan::Help => {
            println!("{HELP}");
            return Ok(0);
        }
        Plan::Ask(question) => {
            return crate::notification_cli::run_ask(&["--no-wait".into(), question]).await;
        }
        Plan::Send { request, json } => (request, json),
    };
    let reply = send(&request).await?;
    let text = if json {
        json_reply(&reply)?
    } else {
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
    let mut after = None;
    loop {
        let Reply::Mission { mission: shown } = send(&Request::Show { mission, log }).await? else {
            return Err("Vapor didn't return the mission. Run vapor mission list.".into());
        };
        let id = &shown.mission.id;
        let now = now();
        let offset = vapor_os::terminal::utc_offset(now).unwrap_or(0);
        let lines = if let Some(last) = after {
            fresh_log(&shown, last, now, offset)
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
        after = Some(shown.mission.last_line);
        log = 50;
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

fn fresh_log(shown: &Shown, last: u64, now: Secs, offset: i32) -> String {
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
    lines.join("\n")
}

fn json_reply(reply: &Reply) -> Result<String, String> {
    match reply {
        Reply::Missions { missions } => serde_json::to_string_pretty(missions),
        Reply::Mission { mission } => serde_json::to_string_pretty(mission),
        reply => serde_json::to_string_pretty(reply),
    }
    .map_err(|e| e.to_string())
}

async fn send(request: &Request) -> Result<Reply, String> {
    let client = VaporClient::from_env()?;
    let body = serde_json::to_vec(request).map_err(|e| e.to_string())?;
    let wait = Duration::from_secs(20);
    let (status, reply) = crate::shared::send(&client, "POST", ROUTE, Some(&body), wait).await?;
    answer(request, status, &reply)
}

fn answer(request: &Request, status: u16, reply: &[u8]) -> Result<Reply, String> {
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

fn words(request: &Request, reply: &Reply, now: Secs, offset: i32) -> String {
    match (request, reply) {
        (_, Reply::Missions { missions }) if missions.is_empty() => {
            "There are no missions. Run vapor mission create \"BRIEF\" to start one.".into()
        }
        (_, Reply::Missions { missions }) => {
            let widest = missions.iter().map(|m| m.mission.title.chars().count());
            let widest = widest.max().unwrap_or(0).min(48);
            let row = |m: &Shown| {
                let title = vapor_home::view::cut(&m.mission.title, widest);
                let state = state(m, now, offset);
                format!("{:<10}  {title:<widest$}  {state}", m.mission.id)
            };
            missions.iter().map(row).collect::<Vec<_>>().join("\n")
        }
        (Request::Create { .. }, Reply::Mission { mission }) => {
            let title = vapor_home::view::cut(&mission.mission.title, 48);
            let state = state(mission, now, offset);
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
        (_, Reply::Mission { mission }) => {
            format!("{}: {}", mission.mission.title, state(mission, now, offset))
        }
        (
            _,
            Reply::Proposed {
                mission,
                notification,
            },
        ) => format!(
            "The edit to {mission} is waiting in Needs you. Check the answer with vapor notification show {notification}."
        ),
        (_, Reply::Logged { seq }) => format!("Entry {seq}."),
        (Request::TellWorker { .. }, Reply::Worker { name }) => format!("Told {name}."),
        (Request::StopWorker { .. }, Reply::Worker { name }) => format!("Stopping {name}."),
        (_, Reply::Worker { name }) => format!("Started {name}."),
        (_, Reply::Refused { say }) => say.clone(),
    }
}

fn state(shown: &Shown, now: Secs, offset: i32) -> String {
    let open = |s: &Option<SessionState>| s.is_some_and(|s| s != SessionState::Closed);
    let workers = shown.workers.iter().filter(|w| open(&w.state)).count();
    let check = shown.mission.check_at;
    let check = check.map(|at| format!("check {}", when(at, now, offset)));
    let parts = [doing(shown.state, workers, now, offset), check];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

fn show(shown: &Shown, now: Secs, offset: i32) -> String {
    let mission = &shown.mission;
    let mut lines = vec![
        mission.title.clone(),
        format!("{}  {}", mission.id, state(shown, now, offset)),
        mission.folder.clone(),
    ];
    if let (Some(every), Some(next)) = (mission.every_secs, mission.run_at) {
        let next = when(next, now, offset);
        lines.push(format!(
            "A worker starts every {}, next {next}",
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
    if let Some(policy) = mission.auto_stop {
        let mut parts = vec!["Stops automatically when done".to_owned()];
        if let Some(max) = policy.max_checks {
            let word = if max == 1 { "check" } else { "checks" };
            parts.push(format!("at most {max} {word}"));
        }
        if let Some(until) = policy.until {
            parts.push(format!("deadline {}", clock(until, now, offset)));
        }
        lines.push(parts.join(", "));
    }
    lines.extend(used(mission.limit, shown.fuel));
    if !mission.status_line.is_empty() {
        lines.push(mission.status_line.clone());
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
            lines.push(format!("  {}  {model}, {doing}: {brief}", worker.name));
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
    let text = entry.text.lines().map(|line| format!("\n     {line}"));
    format!("{head}{}", text.collect::<String>())
}

#[cfg(test)]
#[path = "mission_tests.rs"]
mod tests;
