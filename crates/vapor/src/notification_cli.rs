// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor notification` and `vapor ask`: read and act on this host's notification
//! records, and ask the person a question from a session.
//!
//! The daemon checks every request and answers in JSON; the CLI builds one request,
//! prints the answer, and leaves the checking to the daemon.
mod decision;
mod permission;

use crate::VaporClient;
use crate::shared::{answer, request_id, terminal_safe};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use vapor_events::Timestamp;

const HELP: &str = "Read and act on what needs you on this host.

  vapor notification ls [--all] [--session <session>] [--limit <n>]
  vapor notification show <id>
  vapor notification status
  vapor notification ack <id>
  vapor notification snooze <id> --for <seconds | 10m | 2h | 1d>
  vapor notification answer <id> (--choose <option>... | --reply <text> | --action <id>) [--seen <updated>]
  vapor notification resolve <id> [--reason withdrawn | expired | superseded | cleared]

ls lists open records, newest first; --all adds resolved ones. In a session, it lists
only that session's own. status prints how many need you. ack marks a record seen; it
stays open and still counts. snooze puts it after everything else until the time given.
The first answer wins. If another client answers first, look for
already_resolved_elsewhere and the recorded answer in resolution. --seen refuses an
answer if the open record changed after the version you read.
For a decision, include --seen with the updated value from show.
A session's own token cannot answer. Answers print as JSON.";

const ASK_HELP: &str = "Ask the person a question and wait for the answer.

  vapor ask <question...> [--choice <option>]... [--many] [--body <text>]
            [--wait <seconds> | --no-wait] [--key <key>] [--expires-at <UTC timestamp>]
  vapor ask --decision --key <id> <question> --choice <option> --choice <option>
            --recommend <option> --consequence <text> [--body <text>] [--wait <seconds>]
            [--before <old.png> --after <new.png>]
  vapor ask --permission \"Write fixture.txt?\" [--wait <seconds>]

The question waits in Vapor's list of what needs the person. With no --choice they
answer with text. Two or more --choice options make it a choice, and --many lets the
person pick several. They can always answer in their own words instead:
resolution.action is then reply, and resolution.text has the answer, after the options
that they chose with --many. The command waits until the question resolves or --wait
seconds pass, prints the record's state and resolution as JSON, and exits 0 when the
person answered, 3 when the question expired, 4 when it was withdrawn or replaced, 5
when the person dismissed it, and 2 when the wait ran out first. --no-wait prints the
record at once. --expires-at takes a UTC time like 2030-03-15T12:00:00.000Z and
persists after the asking session exits.
An ordinary question shares its answer with repeats of the same open --key.
Changing the question replaces it. The earlier caller exits 4 with resolution.reason
set to superseded. After an answer, the same key asks a new ordinary question.
Keys belong to the asking session.

Use --decision for a product choice. Give 2 to 8 choices and set --recommend
to one of them. In --consequence, say what choosing it changes in one line of
up to 500 characters. Waiting never selects it. Use --wait for a positive
number of seconds or leave it out to wait for the person.
For a comparison, pass two local PNGs. Each can have up to 2,097,152 pixels
and 4,096 pixels on either side. Each must fit 2 MiB before and after conversion
to RGBA. Vapor stores up to 64 MiB of comparisons on this host and removes
each pair when its decision closes.
If the person asks for evidence, the command exits 6 with info_requested and
text. The decision stays open. Revise the question, body, choices, or evidence
and ask again with the same key. Repeating the same decision recovers its result.
If the wait ends first, Vapor reminds the asking session at an empty prompt.
Read the request with `vapor notification show <id>`.
Use a new key for a new decision. A decision grants no permission.

Use --permission inside a session outside a mission. Quote one action and its
target. The person can allow or reject it once. The request expires after 300
seconds or the --wait interval of 1 to 300 seconds. Only Allow once exits 0.
Reject exits 6. Stop on any other result. Vapor never performs the action or
changes an approval setting.";

const USE: &str = "Run `vapor notification --help` for the commands.";

/// One request to the daemon: the path and, for a write, its body.
#[cfg_attr(test, derive(Debug, PartialEq))]
enum Plan {
    Help(&'static str),
    Read(String),
    Write(String, Value),
    /// Open the record, then wait for its answer up to the seconds given, or not
    /// at all for zero, or until it resolves for `None`.
    Ask(Value, Option<u64>),
}

/// Words and `--flag value` pairs, in the order given.
type Split<'a> = (Vec<&'a str>, Vec<(&'a str, &'a str)>);

/// Splits arguments into words and `--flag value` pairs; the flags in `bare` take
/// no value.
fn split<'a>(rest: &'a [String], bare: &[&str]) -> Result<Split<'a>, String> {
    let mut words = Vec::new();
    let mut flags = Vec::new();
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            flag if bare.contains(&flag) => flags.push((flag, "")),
            flag if flag.starts_with("--") => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value."))?;
                flags.push((flag, value.as_str()));
            }
            word => words.push(word),
        }
    }
    Ok((words, flags))
}

fn help_asked(args: &[String]) -> bool {
    args.first()
        .is_some_and(|a| matches!(a.as_str(), "help" | "-h" | "--help"))
        || args.iter().any(|a| a == "-h" || a == "--help")
}

fn only(flags: &[(&str, &str)], allowed: &[&str], what: &str) -> Result<(), String> {
    match flags.iter().find(|(f, _)| !allowed.contains(f)) {
        Some((flag, _)) => Err(format!("{flag} does not go with `{what}`.")),
        None => Ok(()),
    }
}

fn value<'a>(flags: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    flags.iter().find(|(f, _)| *f == name).map(|(_, v)| *v)
}

/// A record id as the daemon writes them.
fn record_id(words: &[&str]) -> Result<String, String> {
    match words {
        [id] if id.len() <= 64
            && !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
        {
            Ok((*id).to_owned())
        }
        _ => Err(format!("Name one notification by its id. {USE}")),
    }
}

/// `90`, `10m`, `2h`, or `1d`, in seconds.
fn duration(text: &str) -> Result<u64, String> {
    let (digits, unit) = match text.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&text[..i], c),
        _ => (text, 's'),
    };
    let scale = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => 0,
    };
    match digits.parse::<u64>() {
        Ok(n) if n > 0 && scale > 0 => Ok(n * scale),
        _ => Err("--for takes seconds, or a number with m, h, or d.".into()),
    }
}

/// `own` is the session that this command runs in.
fn notification(args: &[String], own: Option<&str>) -> Result<Plan, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(Plan::Help(HELP));
    };
    if help_asked(args) {
        return Ok(Plan::Help(HELP));
    }
    let (words, flags) = split(rest, &["--all"])?;
    let what = format!("vapor notification {verb}");
    let path = |id: &str, suffix: &str| format!("/v2/notifications/{id}{suffix}");
    let write = |id: &str, verb: &str, mut body: Value| {
        body["request_id"] = json!(request_id());
        Ok(Plan::Write(path(id, &format!("/{verb}")), body))
    };
    match verb.as_str() {
        "ls" | "list" => {
            only(&flags, &["--all", "--session", "--limit"], &what)?;
            if !words.is_empty() {
                return Err(format!("ls takes no names. {USE}"));
            }
            let mut query = Vec::new();
            if value(&flags, "--all").is_some() {
                query.push("all=true".to_owned());
            }
            let own = own.filter(|own| !own.trim().is_empty());
            if let Some(session) = value(&flags, "--session").or(own) {
                if !session
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                {
                    return Err("--session takes a session id.".into());
                }
                query.push(format!("session={session}"));
            }
            if let Some(limit) = value(&flags, "--limit") {
                match limit.parse::<u64>() {
                    Ok(n) if (1..=500).contains(&n) => query.push(format!("limit={n}")),
                    _ => return Err("--limit takes a whole number from 1 to 500.".into()),
                }
            }
            let query = if query.is_empty() {
                String::new()
            } else {
                format!("?{}", query.join("&"))
            };
            Ok(Plan::Read(format!("/v2/notifications{query}")))
        }
        "status" | "count" => {
            only(&flags, &[], &what)?;
            if !words.is_empty() {
                return Err(format!("{verb} takes no names. {USE}"));
            }
            Ok(Plan::Read("/v2/notifications?count_only=1".into()))
        }
        "show" => {
            only(&flags, &[], &what)?;
            Ok(Plan::Read(path(&record_id(&words)?, "")))
        }
        "ack" | "acknowledge" => {
            only(&flags, &[], &what)?;
            write(&record_id(&words)?, "acknowledge", json!({}))
        }
        "snooze" => {
            only(&flags, &["--for"], &what)?;
            let secs = duration(value(&flags, "--for").ok_or("snooze needs --for.")?)?;
            write(&record_id(&words)?, "snooze", json!({"seconds": secs}))
        }
        "resolve" => {
            only(&flags, &["--reason"], &what)?;
            let reason = value(&flags, "--reason").unwrap_or("withdrawn");
            write(&record_id(&words)?, "resolve", json!({"reason": reason}))
        }
        "answer" => {
            only(
                &flags,
                &["--choose", "--reply", "--action", "--seen"],
                &what,
            )?;
            let id = record_id(&words)?;
            let chosen: Vec<&str> = flags
                .iter()
                .filter(|(f, _)| *f == "--choose")
                .map(|(_, v)| *v)
                .collect();
            let mut body = match (
                chosen.as_slice(),
                value(&flags, "--reply"),
                value(&flags, "--action"),
            ) {
                ([one], None, None) => json!({"action": "choose", "value": one}),
                ([one], None, Some("choose_many")) => {
                    json!({"action": "choose_many", "value": [one]})
                }
                ([_, _, ..], None, None | Some("choose_many")) => {
                    json!({"action": "choose_many", "value": chosen})
                }
                ([], Some(text), None | Some("reply")) => json!({"action": "reply", "text": text}),
                ([], None, Some(action)) => json!({"action": action}),
                _ => {
                    return Err(format!(
                        "answer takes --choose, --reply, or --action, one kind at a time. {USE}"
                    ));
                }
            };
            if let Some(seen) = value(&flags, "--seen") {
                body["seen_updated"] = json!(seen);
            }
            write(&id, "answer", body)
        }
        _ => Err(format!("Unknown notification command {verb}. {USE}")),
    }
}

fn ask(args: &[String]) -> Result<Plan, String> {
    if args.is_empty() || help_asked(args) {
        return Ok(Plan::Help(ASK_HELP));
    }
    if args.iter().any(|a| a == "--decision") {
        return decision::plan(args);
    }
    let (words, flags) = split(args, &["--many", "--no-wait", "--forum"])?;
    let question = words.join(" ");
    if question.trim().is_empty() {
        return Err("Write the question after `vapor ask`.".into());
    }
    only(
        &flags,
        &[
            "--choice",
            "--many",
            "--body",
            "--wait",
            "--expires-at",
            "--no-wait",
            "--forum",
            "--key",
        ],
        "vapor ask",
    )?;
    let options: Vec<&str> = flags
        .iter()
        .filter(|(f, _)| *f == "--choice")
        .map(|(_, v)| *v)
        .collect();
    let many = value(&flags, "--many").is_some();
    let expires = value(&flags, "--expires-at")
        .map(Timestamp::parse)
        .transpose()?;
    let mut body = json!({"request_id": request_id(), "title": question});
    if !options.is_empty() || many || expires.is_some() {
        let (answer, action, label) = match (options.len(), many) {
            (0, false) => (json!({"kind":"text"}), "reply", "Reply"),
            (0 | 1, _) => return Err("Give two or more --choice options, or none.".into()),
            (_, true) => (
                json!({"kind":"multi","options":options}),
                "choose_many",
                "Choose",
            ),
            (_, false) => (
                json!({"kind":"choice","options":options}),
                "choose",
                "Choose",
            ),
        };
        let mut actions = vec![(action, label)];
        if action != "reply" {
            // The options may all be wrong.
            actions.push(("reply", "Reply"));
        }
        actions.extend([("dismiss", "Dismiss"), ("open", "Open session")]);
        let actions = actions
            .iter()
            .map(|(id, label)| json!({"id": id, "label": label}));
        body["request"] = json!({
            "answer": answer, "answer_path": "mailbox", "actions": actions.collect::<Vec<_>>(),
        });
        if let Some(deadline) = expires {
            body["request"]["expires"] = json!(deadline);
        }
    }
    if let Some(text) = value(&flags, "--body") {
        body["body"] = json!(text);
    }
    if let Some(key) = value(&flags, "--key") {
        body["key"] = json!(key);
    }
    // An older guide told agents to ask from a mission with --forum.
    let at_once = value(&flags, "--no-wait").or(value(&flags, "--forum"));
    let wait = match (value(&flags, "--wait"), at_once) {
        (Some(_), Some(_)) => return Err("Use --wait or --no-wait, not both.".into()),
        (Some(secs), None) => Some(
            secs.parse::<u64>()
                .map_err(|_| "--wait takes a whole number of seconds.")?,
        ),
        (None, Some(_)) => Some(0),
        (None, None) => None,
    };
    Ok(Plan::Ask(body, wait))
}

/// Names the session a question comes from when the session has no token of
/// its own: the wrapper's session id, which the daemon resolves on this host.
fn with_session(mut body: Value) -> Value {
    if crate::client::session_token_from_env().is_none()
        && let Ok(session) = std::env::var("VAPOR_SESSION_ID")
        && !session.trim().is_empty()
    {
        body["session"] = json!(session);
    }
    body
}

async fn serves(client: &VaporClient) -> Result<(), String> {
    let (status, meta) = client.v2_get("/v2/meta", Duration::from_secs(10)).await?;
    let meta = serde_json::from_slice::<Value>(&meta).unwrap_or(Value::Null);
    if meta["features"]
        .as_array()
        .is_some_and(|list| list.iter().any(|f| f["name"] == "notifications"))
    {
        return Ok(());
    }
    Err(match status {
        403 => "The daemon refused the request. It answers only at its own address on this computer."
            .into(),
        200..=299 | 404 => "The running daemon does not support notification records. Install a matching CLI and daemon. Run `vapor daemon restart`.".into(),
        status => format!("The daemon answered {status} for /v2/meta."),
    })
}

/// Reads for whoever runs this command, up to `wait` seconds for an answer. The daemon shows a
/// question to the session that asked it, by where this runs, and to the person, by the token.
async fn read(client: &VaporClient, path: &str, wait: u64) -> Result<(u16, Vec<u8>), String> {
    let limit = Duration::from_secs(wait + 10);
    if crate::client::in_a_session() {
        return client.v2_get(path, limit).await;
    }
    let mut token = crate::shared::token(client).await;
    loop {
        let bearer = token.as_deref().ok();
        let reply = client.v2_send("GET", path, None, bearer, limit).await?;
        if !matches!(reply.0, 401 | 403) {
            return Ok(reply);
        }
        // Each daemon writes a new token when it starts.
        let newest = crate::shared::token(client).await;
        if newest == token {
            return token.map(|_| reply);
        }
        token = newest;
    }
}

async fn send(client: &VaporClient, path: &str, body: &Value) -> Result<Value, String> {
    let body = body.to_string();
    let wait = Duration::from_secs(10);
    let sent = crate::shared::send(client, "POST", path, Some(body.as_bytes()), wait);
    let (status, reply) = sent.await?;
    write_result(path, status, &reply)
}

fn write_result(path: &str, status: u16, reply: &[u8]) -> Result<Value, String> {
    if status == 409
        && let Some(result) = answered_elsewhere(path, reply)
    {
        return Ok(result);
    }
    let text = answer(status, reply)?;
    serde_json::from_str(&text).map_err(|e| format!("The daemon's answer was not JSON: {e}."))
}

// A changed question and an expired one also return 409. Only report a winner
// when the host supplied the same answer on the exact record we tried to answer.
fn answered_elsewhere(path: &str, reply: &[u8]) -> Option<Value> {
    let id = path
        .strip_prefix("/v2/notifications/")?
        .strip_suffix("/answer")?;
    let response: Value = serde_json::from_slice(reply).ok()?;
    let record = &response["notification"];
    if record["id"] != id
        || record["state"] != "resolved"
        || record["resolution"] != response["resolution"]
    {
        return None;
    }
    let resolution: vapor_notify::Resolution =
        serde_json::from_value(response["resolution"].clone()).ok()?;
    if resolution.reason != vapor_notify::Reason::Answered
        || resolution.action.as_deref().is_none_or(str::is_empty)
    {
        return None;
    }
    Some(json!({"id": id, "disposition": "already_resolved_elsewhere", "resolution": resolution}))
}

/// Without an explicit wait, allow two minutes for an update to restart the daemon.
const AWAY: Duration = Duration::from_secs(120);

/// Permission requests verify the full record after the wait, even if the poll failed.
async fn await_answer(client: &VaporClient, id: &str, limit: Option<u64>) -> Result<Value, String> {
    wait_for_question(client, id, None, None, limit).await
}

fn version(record: &Value) -> Result<Timestamp, String> {
    record["updated"]
        .as_str()
        .and_then(|s| Timestamp::parse(s).ok())
        .ok_or_else(|| "The daemon gave no valid version for this question.".into())
}

/// Waits for the answer to the question `id`, which the request `asked` opened.
async fn wait_for_question(
    client: &VaporClient,
    id: &str,
    asked: Option<&str>,
    updated: Option<Timestamp>,
    limit: Option<u64>,
) -> Result<Value, String> {
    let poll = |wait: u64| async move {
        let path = format!("/v2/notifications/{id}/answer?wait={wait}");
        let reply = read(client, &path, wait).await?;
        if asked.is_none() || !matches!(reply.0, 401 | 403) {
            return Ok(reply);
        }
        // The terminal that this command began in can close while it waits. Then the daemon can't
        // tell who reads, and the request shows that this command asked.
        let limit = Duration::from_secs(wait + 10);
        let own = client.v2_send("GET", &path, None, asked, limit).await?;
        Ok(if matches!(own.0, 401 | 403) {
            reply
        } else {
            own
        })
    };
    settle(id, updated, limit, poll)
        .await
        .map_err(|err| match updated {
            Some(at) => format!(
                "{err} Run `vapor notification show {id}`. Use the answer only if updated is {at}."
            ),
            None => err,
        })
}

/// Reads until there is an answer, a minute at a time.
async fn settle<R>(
    id: &str,
    updated: Option<Timestamp>,
    limit: Option<u64>,
    mut read: impl FnMut(u64) -> R,
) -> Result<Value, String>
where
    R: Future<Output = Result<(u16, Vec<u8>), String>>,
{
    let started = Instant::now();
    let mut away = None;
    loop {
        let left = limit.map(|l| l.saturating_sub(started.elapsed().as_secs()));
        let wait = left.unwrap_or(60).min(60);
        let text = match read(wait).await {
            Ok((status, reply)) if status != 503 => {
                away = None;
                answer(status, &reply)?
            }
            _ if left != Some(0)
                && (limit.is_some() || away.get_or_insert_with(Instant::now).elapsed() < AWAY) =>
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            Ok((status, reply)) => answer(status, &reply)?,
            Err(err) => return Err(err),
        };
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| format!("The daemon's answer was not JSON: {e}."))?;
        // Older daemons reused the id for a changed question. Keep checking
        // the version for waits that span a rollback.
        if let Some(opened) = updated {
            if value["id"] != id {
                return Err("The daemon returned a different question.".into());
            }
            let current = version(&value)?;
            if current < opened {
                return Err("The daemon returned an older version of the question.".into());
            }
            if decision::requested(&value)
                && (current == opened || value["requested_from"] == json!(opened))
            {
                return Ok(value);
            }
            if current != opened {
                return Ok(json!({
                    "id": id, "updated": opened, "state": "resolved",
                    "resolution": {"reason": vapor_notify::Reason::Superseded, "at": current}
                }));
            }
        }
        // Shutdown can end a long poll early with the still-open record.
        if value["state"] == "resolved" || limit.is_some_and(|l| started.elapsed().as_secs() >= l) {
            return Ok(value);
        }
    }
}

fn pretty(value: &Value) -> String {
    terminal_safe(&serde_json::to_string_pretty(value).unwrap_or_default())
}

async fn execute(plan: Plan) -> Result<i32, String> {
    if let Plan::Help(text) = plan {
        println!("{text}");
        return Ok(0);
    }
    let client = VaporClient::from_env()?;
    serves(&client).await?;
    match plan {
        Plan::Read(path) => {
            let (status, reply) = read(&client, &path, 0).await?;
            println!("{}", answer(status, &reply)?);
            Ok(0)
        }
        Plan::Write(path, body) => {
            println!("{}", pretty(&send(&client, &path, &body).await?));
            Ok(0)
        }
        Plan::Ask(body, wait) => {
            let body = with_session(body);
            let path = if body.get("decision").is_some() {
                "/v2/notifications/decision"
            } else {
                "/v2/notifications"
            };
            let opened = send(&client, path, &body).await?;
            let record = &opened["notification"];
            if wait == Some(0) {
                println!("{}", pretty(record));
                return Ok(0);
            }
            let id = record["id"].as_str().ok_or("The daemon named no record.")?;
            let asked = body["request_id"].as_str().map(str::to_owned);
            drop(body); // Release both imported pictures before the long poll.
            let settled =
                wait_for_question(&client, id, asked.as_deref(), Some(version(record)?), wait)
                    .await?;
            println!("{}", pretty(&settled));
            Ok(ask_exit(&settled))
        }
        Plan::Help(_) => Ok(0),
    }
}

/// The exit code of a settled `vapor ask`: 0 answered, 3 expired, 4 withdrawn,
/// replaced, or cleared, 5 dismissed, 6 more information requested, and
/// 2 when the wait ran out first.
fn ask_exit(settled: &Value) -> i32 {
    if decision::requested(settled) {
        return 6;
    }
    if settled["state"] != "resolved" {
        return 2;
    }
    let resolution = &settled["resolution"];
    match resolution["reason"].as_str() {
        Some("answered") if resolution["action"] == "dismiss" => 5,
        Some("answered") => 0,
        Some("expired") => 3,
        _ => 4,
    }
}

/// Runs `vapor notification ...` and returns the exit code.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let own = std::env::var(crate::swap::SESSION_ID_ENV).ok();
    execute(notification(args, own.as_deref())?).await
}

/// Runs `vapor ask ...` and returns the exit code.
pub async fn run_ask(args: &[String]) -> Result<i32, String> {
    // Reserve the flag even where the question parser could consume it as
    // a choice, a body, or part of a successful help request.
    if args
        .iter()
        .any(|arg| arg == "--permission" || arg.starts_with("--permission="))
    {
        return permission::run(&permission::Ask::parse(args)?).await;
    }
    execute(ask(args)?).await
}

#[cfg(test)]
mod tests {
    mod decision;

    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    fn notification(args: &[String]) -> Result<Plan, String> {
        super::notification(args, None)
    }

    fn write(plan: Plan) -> (String, Value) {
        match plan {
            Plan::Write(path, body) => (path, body),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn permission_cannot_fall_through_to_an_ordinary_question_or_help() {
        for mixed in [
            "--permission --help",
            "--permission=ambiguous --help",
            "--permission --forum Ready?",
            "Ready? --body --permission",
            "Ready? --permission --choice yes",
            "--permission Write --no-wait",
            "--permission Write --key reuse",
        ] {
            assert!(run_ask(&args(mixed)).await.is_err(), "{mixed}");
        }
    }

    #[test]
    fn asks_persist_the_same_deadline_for_text_choices_and_parked_waits() {
        let deadline = "2026-12-18T12:30:00.000Z";
        for (options, kind) in [("", "text"), ("--choice first --choice second", "choice")] {
            let Plan::Ask(body, Some(0)) = ask(&args(&format!(
                "Ready? --no-wait {options} --expires-at {deadline}"
            )))
            .unwrap() else {
                panic!()
            };
            assert_eq!(body["request"]["expires"], deadline);
            assert_eq!(body["request"]["answer"]["kind"], kind);
        }
        assert!(ask(&args("Ready? --expires-at 2026-02-31T00:00:00.000Z")).is_err());
    }

    // [queue.answer-once] Two callers used the same key for different questions.
    #[tokio::test(start_paused = true)]
    async fn only_the_caller_that_opened_this_question_gets_its_answer() {
        let id = "ntf_1";
        let first = Timestamp::from_millis(100);
        let second = Timestamp::from_millis(101);
        let answered = json!({
            "id": id, "updated": second, "state": "resolved",
            "resolution": {"reason":"answered", "action":"choose", "value":"yes",
                           "at": Timestamp::from_millis(102)}
        });
        let read = |_| std::future::ready(Ok((200, answered.to_string().into_bytes())));
        let old = settle(id, Some(first), None, read).await.unwrap();
        assert_eq!(ask_exit(&old), 4);
        assert_eq!(old["updated"], json!(first));
        assert_eq!(
            old["resolution"],
            json!({"reason":"superseded", "at":second})
        );
        let current = settle(id, Some(second), None, read).await.unwrap();
        assert_eq!(ask_exit(&current), 0);
        assert_eq!(current, answered);

        // Even if the new question is still open after a restart, stop waiting.
        let mut replies = [
            Err("Disconnected.".to_owned()),
            Ok((
                200,
                json!({"id":id, "updated":second, "state":"open"})
                    .to_string()
                    .into_bytes(),
            )),
        ]
        .into_iter();
        let read = |_| std::future::ready(replies.next().unwrap());
        assert_eq!(settle(id, Some(first), None, read).await.unwrap(), old);

        for invalid in [
            json!({"id":"ntf_2", "updated":second}),
            json!({"id":id}),
            json!({"id":id, "updated":"unknown"}),
            json!({"id":id, "updated":Timestamp::from_millis(99)}),
        ] {
            let read = |_| std::future::ready(Ok((200, invalid.to_string().into_bytes())));
            assert!(settle(id, Some(first), Some(0), read).await.is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_open_reply_before_restart_does_not_finish_a_timed_wait() {
        let mut waits = Vec::new();
        let mut replies = [
            Ok((200, br#"{"state":"open"}"#.to_vec())),
            Err("Restarting".to_owned()),
            Ok((
                200,
                br#"{"state":"resolved","resolution":{"reason":"answered"}}"#.to_vec(),
            )),
        ]
        .into_iter();
        let result = settle("ntf_1", None, Some(45), |wait| {
            waits.push(wait);
            std::future::ready(replies.next().unwrap())
        })
        .await
        .unwrap();
        assert_eq!(waits, [45, 45, 44]);
        assert_eq!(ask_exit(&result), 0);
    }

    // Regression: an update restarted the daemon, and every question that waited for an
    // answer failed.
    #[tokio::test(start_paused = true)]
    async fn a_question_waits_for_a_daemon_that_restarts() {
        let id = "ntf_1";
        let updated = Some(Timestamp::from_millis(100));
        let state = |state: &str| {
            Ok((
                200,
                json!({"id":id, "updated":updated, "state": state})
                    .to_string()
                    .into_bytes(),
            ))
        };
        let away = || Err("Could not reach vapord.".to_owned());
        let mut replies = [
            state("open"),
            away(),
            Ok((503, b"{}".to_vec())),
            state("open"),
            away(),
            state("resolved"),
        ]
        .into_iter();
        let read = |_| std::future::ready(replies.next().unwrap());
        assert_eq!(
            settle(id, updated, None, read).await.unwrap()["state"],
            "resolved"
        );

        // It gives up on a daemon that stays away, and at the end of its own time.
        let tries = std::cell::Cell::new(0);
        let gone = |_| {
            tries.set(tries.get() + 1);
            std::future::ready(away())
        };
        assert_eq!(
            settle(id, updated, None, gone).await,
            Err("Could not reach vapord.".into())
        );
        assert_eq!(tries.replace(0), 121);
        assert!(settle(id, updated, Some(5), gone).await.is_err());
        assert_eq!(tries.replace(0), 6);
        assert!(settle(id, updated, Some(125), gone).await.is_err());
        assert_eq!(tries.get(), 126);
        // A refusal is an answer.
        let refused = |_| std::future::ready(Ok((404, b"{}".to_vec())));
        assert!(settle(id, updated, None, refused).await.is_err());
    }

    #[test]
    fn losing_an_answer_race_reports_the_recorded_answer() {
        let (path, _) = write(notification(&args("answer ntf_1 --choose Postgres")).unwrap());
        let first = json!({"reason":"answered","action":"choose","value":"SQLite",
                           "at":"2026-12-20T02:03:04.000Z"});
        let record =
            json!({"id":"ntf_1","state":"resolved","resolution":first,"body":"private context"});
        let won = json!({"notification":record});
        let conflict = json!({"error":"already resolved","resolution":first,"notification":record});
        let parse = |path: &str, code, value: &Value| {
            write_result(path, code, &serde_json::to_vec(value).unwrap())
        };
        assert_eq!(parse(&path, 200, &won).unwrap(), won);
        let expected =
            json!({"disposition":"already_resolved_elsewhere","id":"ntf_1","resolution":first});
        assert_eq!(parse(&path, 409, &conflict).unwrap(), expected);

        for route in [
            "/v2/notifications/ntf_2/answer",
            "/v2/notifications/ntf_1/acknowledge",
            "/v2/notifications/ntf_1/resolve",
            "/v2/notifications",
        ] {
            assert!(parse(route, 409, &conflict).is_err());
        }
        assert!(parse(&path, 403, &conflict).is_err());
        assert!(
            parse(
                &path,
                409,
                &json!({"error":"changed","notification":record})
            )
            .is_err()
        );
        let mut open = conflict.clone();
        open["notification"]["state"] = json!("open");
        assert!(parse(&path, 409, &open).is_err());
        let mut inconsistent = conflict.clone();
        inconsistent["notification"]["resolution"]["value"] = json!("Postgres");
        assert!(parse(&path, 409, &inconsistent).is_err());
        for invalid in [
            json!(null),
            json!({"reason":"answered"}),
            json!({"reason":"answered","at":"2026-12-20T02:03:04.000Z"}),
            json!({"reason":"answered","action":"","at":"2026-12-20T02:03:04.000Z"}),
            json!({"reason":"expired","at":"2026-12-20T02:03:04.000Z"}),
        ] {
            let mut other = conflict.clone();
            other["notification"]["resolution"] = invalid.clone();
            other["resolution"] = invalid;
            assert!(parse(&path, 409, &other).is_err());
        }
    }

    #[test]
    fn notification_commands_name_one_route_each() {
        assert_eq!(
            notification(&args("ls --all --limit 5")).unwrap(),
            Plan::Read("/v2/notifications?all=true&limit=5".into())
        );
        assert_eq!(
            notification(&args("status")).unwrap(),
            Plan::Read("/v2/notifications?count_only=1".into())
        );
        let (path, body) = write(notification(&args("snooze ntf_1 --for 2h")).unwrap());
        assert_eq!(path, "/v2/notifications/ntf_1/snooze");
        assert_eq!(body["seconds"], 7200);
        assert_eq!(body["request_id"].as_str().unwrap().len(), 32);
        let (_, body) = write(notification(&args("answer ntf_1 --choose a --choose b")).unwrap());
        assert_eq!(body["action"], "choose_many");
        assert_eq!(body["value"], json!(["a", "b"]));
        let (_, body) = write(
            notification(&args(
                "answer ntf_1 --reply yes --seen 2026-12-08T00:00:00.000Z",
            ))
            .unwrap(),
        );
        assert_eq!(body["text"], "yes");
        assert_eq!(body["seen_updated"], "2026-12-08T00:00:00.000Z");
        let (path, body) = write(notification(&args("resolve ntf_1")).unwrap());
        assert_eq!(path, "/v2/notifications/ntf_1/resolve");
        assert_eq!(body["reason"], "withdrawn");
        for refused in [
            "show",
            "show a/b",
            "ack ntf_1 --for 2",
            "snooze ntf_1 --for 0",
            "answer ntf_1 --choose a --reply b",
            "ls --session a/b",
            "frob",
        ] {
            assert!(notification(&args(refused)).is_err(), "{refused}");
        }
        assert_eq!(notification(&args("ls --help")).unwrap(), Plan::Help(HELP));
    }

    #[test]
    fn ask_builds_a_request_and_report_a_passive_record() {
        let Plan::Ask(body, wait) = ask(&args(
            "Which database? --choice Postgres --choice SQLite --wait 30",
        ))
        .unwrap() else {
            panic!()
        };
        assert_eq!(wait, Some(30));
        assert_eq!(body["title"], "Which database?");
        assert_eq!(
            body["request"]["answer"]["options"],
            json!(["Postgres", "SQLite"])
        );
        assert_eq!(body["request"]["answer_path"], "mailbox");
        let actions = body["request"]["actions"].as_array().unwrap();
        let actions: Vec<_> = actions.iter().map(|action| &action["id"]).collect();
        assert_eq!(actions, ["choose", "reply", "dismiss", "open"]);
        let Plan::Ask(body, wait) = ask(&args("Ready? --no-wait --key ready")).unwrap() else {
            panic!()
        };
        assert_eq!(wait, Some(0));
        assert!(
            body.get("request").is_none(),
            "the daemon answers with text by default"
        );
        assert_eq!(body["key"], "ready");
        let Plan::Ask(again, _) = ask(&args("Ready? --no-wait --key ready")).unwrap() else {
            panic!()
        };
        assert_ne!(
            again["request_id"], body["request_id"],
            "each ask is its own request; the key finds an open question"
        );
        let Plan::Ask(body, wait) = ask(&args("--forum Is it done?")).unwrap() else {
            panic!()
        };
        assert_eq!((&body["title"], wait), (&json!("Is it done?"), Some(0)));
        assert!(ask(&args("Pick --choice one")).is_err());
        assert!(ask(&args("Pick --wait 3 --no-wait")).is_err());
    }

    #[test]
    fn ask_exits_by_how_the_question_resolved() {
        let settled = |reason: &str, action: Option<&str>| json!({"state": "resolved", "resolution": {"reason": reason, "action": action}});
        assert_eq!(ask_exit(&settled("answered", Some("reply"))), 0);
        assert_eq!(ask_exit(&settled("answered", Some("dismiss"))), 5);
        assert_eq!(ask_exit(&settled("expired", None)), 3);
        for reason in ["withdrawn", "superseded", "cleared"] {
            assert_eq!(ask_exit(&settled(reason, None)), 4);
        }
        assert_eq!(ask_exit(&json!({"state": "open"})), 2);
    }

    #[test]
    fn durations_read_as_seconds() {
        assert_eq!(duration("90").unwrap(), 90);
        assert_eq!(duration("10m").unwrap(), 600);
        assert_eq!(duration("1d").unwrap(), 86_400);
        assert!(duration("5w").is_err());
        assert!(duration("m").is_err());
    }
}
