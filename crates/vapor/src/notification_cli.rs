// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor notification`, `vapor ask`, and `vapor report`: read and act on this
//! host's notification records, ask the person a question from a session, and
//! leave a report.
//!
//! The daemon checks every request and answers in JSON; the CLI builds one request,
//! prints the answer, and leaves the checking to the daemon.
mod form;
mod paired;
mod permission;

use crate::VaporClient;
use crate::trigger_cli::{answer, request_id, terminal_safe, write_token};
use serde_json::{Value, json};
use std::time::Duration;

const HELP: &str = "Read and act on what needs you on this host.

  vapor notification ls [--all] [--session <session>] [--limit <n>]
  vapor notification show <id>
  vapor notification status
  vapor notification form (list | show ID | answer ID) --stdin
  vapor notification paired <prepare | approve | grants | revoke> --stdin
  vapor notification ack <id>
  vapor notification snooze <id> --for <seconds | 10m | 2h | 1d>
  vapor notification answer <id> (--choose <option>... | --reply <text> | --action <id>) [--seen <updated>]
  vapor notification resolve <id> [--reason withdrawn | expired | superseded | cleared]

ls lists open records, newest first; --all adds resolved ones. status prints the
needs-you count every surface shows. ack marks a record seen; it stays open, still
counts, and is reminded until it resolves. snooze hides it until the time given,
then it returns. The first answer wins. If another client answers first, look for
already_resolved_elsewhere and the recorded answer in resolution. --seen refuses
an answer if the open record changed after the version you read.
A session's own token cannot answer. Answers print as JSON.";

const ASK_HELP: &str = "Ask the person a question and wait for the answer.

  vapor ask <question...> [--choice <option>]... [--many] [--body <text>]
            [--wait <seconds> | --no-wait] [--key <key>] [--expires-at <UTC timestamp>]
  vapor ask --forum <question...>
  vapor ask --permission \"Write fixture.txt?\" [--wait <seconds>]

With no --choice the person answers with text. Two or more --choice options make
it a choice; --many lets the person pick several. The command waits until the
question resolves or --wait seconds pass, prints the record's state and resolution
as JSON, and exits 0 when the person answered, 3 when the question expired, 4 when
it was withdrawn or replaced, 5 when the person dismissed it, and 2 when the wait
ran out first. --no-wait prints the record at once. --expires-at takes a UTC time
like 2030-03-15T12:00:00.000Z and persists after the asking session exits. While
a question with the same --key is open, asking again finds it instead of opening a second one; once it is
answered, the same key asks anew. Keys belong to the session that asks. --forum
asks the Mission's Forum instead.

Before it opens the question, ask waits for its turn to interrupt (see `vapor
attention`). While the person is away the question goes to the phone, and during
a call or a screen share it is listed quietly with no window.

Use --permission inside a session outside a Mission. Quote one action and its
target. The person can allow or reject it once. The request expires after 300
seconds or the --wait interval of 1 to 300 seconds. Only Allow once exits 0.
Reject once exits 6. Stop on any other result. Vapor never performs the action,
types an answer, or changes an approval setting.";

const REPORT_HELP: &str = "Leave the person a report or a problem.

  vapor report <title...> [--body <text>] [--problem]

A report is listed and never interrupts; --problem names something that went wrong
and is shown on the Mac app.";

const USE: &str = "Run `vapor notification --help` for the commands.";

/// One request to the daemon: the path and, for a write, its body.
#[derive(Debug, PartialEq)]
enum Plan {
    Help(&'static str),
    Read(String),
    Write(String, Value),
    /// Open the record, then wait for its answer up to the seconds given, or not
    /// at all for zero, or until it resolves for `None`.
    Ask(Value, Option<u64>),
    Forum(String),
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

fn notification(args: &[String]) -> Result<Plan, String> {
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
            if let Some(session) = value(&flags, "--session") {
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
    let (words, flags) = split(args, &["--many", "--no-wait", "--forum"])?;
    let question = words.join(" ");
    if question.trim().is_empty() {
        return Err("Write the question after `vapor ask`.".into());
    }
    if value(&flags, "--forum").is_some() {
        only(&flags, &["--forum"], "vapor ask --forum")?;
        return Ok(Plan::Forum(question));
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
        .map(vapor_events::Timestamp::parse)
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
        body["request"] = json!({
            "answer":answer, "answer_path":"mailbox",
            "actions":[{"id":action,"label":label},{"id":"dismiss","label":"Dismiss"},{"id":"open","label":"Open session"}]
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
    let wait = match (value(&flags, "--wait"), value(&flags, "--no-wait")) {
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

fn report(args: &[String]) -> Result<Plan, String> {
    if args.is_empty() || help_asked(args) {
        return Ok(Plan::Help(REPORT_HELP));
    }
    let (words, flags) = split(args, &["--problem"])?;
    only(&flags, &["--body", "--problem"], "vapor report")?;
    let title = words.join(" ");
    if title.trim().is_empty() {
        return Err("Write the report's title after `vapor report`.".into());
    }
    let kind = if value(&flags, "--problem").is_some() {
        "problem"
    } else {
        "report"
    };
    let mut body = json!({"request_id": request_id(), "kind": kind, "title": title});
    if let Some(text) = value(&flags, "--body") {
        body["body"] = json!(text);
    }
    Ok(Plan::Write("/v2/notifications".into(), body))
}

/// The token a write sends: the session's own inside a session, else the person's.
pub(crate) fn token(client: &VaporClient) -> Result<String, String> {
    let local = client.endpoint().is_some_and(|e| e.is_local());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let session = crate::client::session_token_from_env_strict()?;
    write_token(
        local,
        session,
        std::env::var("VAPOR_AUTH_TOKEN").ok(),
        home.as_deref(),
    )
    .map_err(|e| e.replace("Triggers are written", "Notifications change"))
}

/// Names the session an ask or a report comes from when the session has no token of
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
        403 => "Notifications are reachable only on their own host, not through Cloud Relay."
            .into(),
        200..=299 | 404 => "The running daemon predates notification records. Install this version of Vapor and run `vapor daemon restart`.".into(),
        status => format!("The daemon answered {status} for /v2/meta."),
    })
}

async fn send(client: &VaporClient, path: &str, body: &Value) -> Result<Value, String> {
    let token = token(client)?;
    let (status, reply) = client
        .v2_send(
            "POST",
            path,
            Some(body.to_string().as_bytes()),
            Some(&token),
            Duration::from_secs(10),
        )
        .await?;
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
// spec[impl notification.answer.first-wins]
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

/// Waits for the answer to record `id`, a minute at a time, up to `limit` seconds
/// or until it resolves for `None`.
async fn await_answer(
    client: &VaporClient,
    id: &str,
    limit: Option<u64>,
    turn: Option<&Turn>,
) -> Result<Value, String> {
    let started = std::time::Instant::now();
    loop {
        if let Some(turn) = turn {
            turn.renew(client).await;
        }
        let left = limit.map(|l| l.saturating_sub(started.elapsed().as_secs()));
        let wait = left.unwrap_or(60).min(60);
        let (status, reply) = client
            .v2_get(
                &format!("/v2/notifications/{id}/answer?wait={wait}"),
                Duration::from_secs(wait + 10),
            )
            .await?;
        let text = answer(status, &reply)?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| format!("The daemon's answer was not JSON: {e}."))?;
        if value["state"] == "resolved" || left.is_some_and(|l| l <= wait) {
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
    if let Plan::Forum(question) = &plan {
        let asked = crate::mission_checkpoint::ask(&client, question).await?;
        println!(
            "{}",
            serde_json::to_string_pretty(&asked).map_err(|e| e.to_string())?
        );
        return Ok(0);
    }
    serves(&client).await?;
    match plan {
        Plan::Read(path) => {
            let (status, reply) = client.v2_get(&path, Duration::from_secs(10)).await?;
            println!("{}", answer(status, &reply)?);
            Ok(0)
        }
        Plan::Write(path, body) => {
            let body = if path == "/v2/notifications" {
                with_session(body)
            } else {
                body
            };
            println!("{}", pretty(&send(&client, &path, &body).await?));
            Ok(0)
        }
        Plan::Ask(body, wait) => {
            let started = std::time::Instant::now();
            // Wait for the turn at most a minute, or the whole --wait when shorter. If
            // another program keeps it, the question opens anyway and the host delivers
            // it quietly, without sound or focus.
            // spec[impl person.ask.open-without-attention]
            let turn_wait = wait.map_or(TURN_WAIT_SECS, |w| w.min(TURN_WAIT_SECS));
            let turn = Turn::take(
                &client,
                Some(turn_wait),
                vapor_events::attention::Purpose::Question,
            )
            .await;
            let opened = send(&client, "/v2/notifications", &with_session(body)).await;
            let opened = match opened {
                Ok(opened) => opened,
                Err(err) => {
                    if let Some(turn) = &turn {
                        turn.release(&client).await;
                    }
                    return Err(err);
                }
            };
            let record = &opened["notification"];
            if wait == Some(0) {
                if let Some(turn) = &turn {
                    turn.release(&client).await;
                }
                println!("{}", pretty(record));
                return Ok(0);
            }
            let left = wait.map(|w| w.saturating_sub(started.elapsed().as_secs()));
            let Some(id) = record["id"].as_str() else {
                if let Some(turn) = &turn {
                    turn.release(&client).await;
                }
                return Err("The daemon named no record.".into());
            };
            let settled = await_answer(&client, id, left, turn.as_ref()).await;
            if let Some(turn) = &turn {
                turn.release(&client).await;
            }
            let settled = settled?;
            println!("{}", pretty(&settled));
            Ok(ask_exit(&settled))
        }
        Plan::Help(_) | Plan::Forum(_) => Ok(0),
    }
}

/// How long `vapor ask` waits for the turn before it opens the question quietly.
const TURN_WAIT_SECS: u64 = 60;

/// The person's attention, held while a question waits for its answer, for at most
/// the longest hold the daemon grants. After that the question stays in Needs You
/// and the next program gets the turn.
struct Turn {
    token: String,
    id: String,
    granted: std::time::Instant,
}

impl Turn {
    /// Waits for the turn to interrupt before a question opens, unless the person is
    /// away (the daemon delivers the question to the phone), on a call, or sharing
    /// (it delivers quietly). `None` when no turn is held: those states, a daemon
    /// without the line, or another program keeping the turn past `wait`. The
    /// question then opens anyway, and the daemon delivers it quietly while another
    /// program holds the turn.
    // spec[impl person.ask.takes-attention]
    async fn take(
        client: &VaporClient,
        wait: Option<u64>,
        purpose: vapor_events::attention::Purpose,
    ) -> Option<Turn> {
        let token = token(client).ok()?;
        let session = crate::client::session_token_from_env()
            .is_none()
            .then(|| std::env::var("VAPOR_SESSION_ID").ok())
            .flatten()
            .filter(|s| !s.trim().is_empty());
        Self::take_with(client, token, wait, purpose, session).await
    }

    async fn take_with(
        client: &VaporClient,
        token: String,
        wait: Option<u64>,
        purpose: vapor_events::attention::Purpose,
        session: Option<String>,
    ) -> Option<Turn> {
        use crate::attention_cli::{Keep, ask_once, release, take};
        use vapor_events::attention::{Ask, Standing};
        use vapor_events::presence::State as P;
        let routed = |presence: P| matches!(presence, P::Away | P::OnCall | P::Sharing);
        let first = ask_once(
            client,
            &token,
            &Ask {
                purpose: Some(purpose),
                wait_secs: Some(0),
                session,
                // The hold ends when this command exits, even if it is killed.
                pid: Some(std::process::id()),
                ..Ask::default()
            },
        )
        .await
        .ok()??;
        let mut answer = first;
        if answer.state == Standing::Waiting && !routed(answer.presence) && wait != Some(0) {
            let timeout = std::time::Duration::from_secs(wait.unwrap_or(24 * 3600));
            let ask = Ask {
                id: Some(answer.id.clone()),
                ..Ask::default()
            };
            let mut told = false;
            if let Ok(Some(next)) = take(client, &token, ask, timeout, |waiting| {
                if !told {
                    eprintln!(
                        "Waiting for the person's attention before asking ({} ahead, presence {}).",
                        waiting.ahead, waiting.presence
                    );
                    told = true;
                }
                if routed(waiting.presence) {
                    Keep::Stop
                } else {
                    Keep::Waiting
                }
            })
            .await
            {
                answer = next;
            }
        }
        let turn = Turn {
            token,
            id: answer.id.clone(),
            granted: std::time::Instant::now(),
        };
        if answer.state == Standing::Held && !routed(answer.presence) {
            return Some(turn);
        }
        if answer.state != Standing::Ended {
            let _ = release(client, &turn.token, &turn.id).await;
        }
        None
    }

    /// Extends the hold while the question waits, and gives the turn up once it has
    /// lasted the longest hold.
    // spec[impl person.ask.hold-limit]
    async fn renew(&self, client: &VaporClient) {
        if self.granted.elapsed().as_secs() >= vapor_events::attention::MAX_HOLD_SECS {
            self.release(client).await;
            return;
        }
        let ask = vapor_events::attention::Ask {
            id: Some(self.id.clone()),
            ..Default::default()
        };
        let _ = crate::attention_cli::ask_once(client, &self.token, &ask).await;
    }

    // spec[impl person.ask.release]
    async fn release(&self, client: &VaporClient) {
        let _ = crate::attention_cli::release(client, &self.token, &self.id).await;
    }
}

/// The exit code of a settled `vapor ask`: 0 answered, 3 expired, 4 withdrawn,
/// replaced, or cleared, 5 dismissed, and 2 when the wait ran out first.
fn ask_exit(settled: &Value) -> i32 {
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
    if args.first().is_some_and(|name| name == "form") {
        return form::run(&args[1..]).await;
    }
    if args.first().is_some_and(|s| s == "paired") {
        return paired::run(&args[1..]).await;
    }
    execute(notification(args)?).await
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

/// Runs `vapor report ...` and returns the exit code.
pub async fn run_report(args: &[String]) -> Result<i32, String> {
    execute(report(args)?).await
}

#[cfg(test)]
mod turn_tests {
    //! `vapor ask`'s turn against a scripted daemon on a loopback port.
    use super::Turn;
    use crate::VaporClient;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use vapor_events::attention::Purpose;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    /// Answers each request with the next reply, and records its path and body.
    async fn daemon(replies: Vec<Value>) -> (VaporClient, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            for reply in replies {
                let (mut stream, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept())
                        .await
                        .expect("the client connects within 10 s")
                        .unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let n = stream.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(at) = text.find("\r\n\r\n") {
                        let length = text[..at]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if buf.len() >= at + 4 + length {
                            break (
                                text[..at].to_owned(),
                                text[at + 4..at + 4 + length].to_owned(),
                            );
                        }
                    }
                };
                let path = head.split(' ').nth(1).unwrap().to_owned();
                log.lock()
                    .unwrap()
                    .push((path, serde_json::from_str(&body).unwrap_or(Value::Null)));
                let text = reply.to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (VaporClient::new(&url, None).unwrap(), seen)
    }

    fn answer(state: &str, presence: &str, ahead: u64) -> Value {
        json!({"id":"att_0123456789abcdef","purpose":"question","state":state,
               "presentation": (state == "held").then_some("front"),
               "ahead":ahead,"presence":presence})
    }

    fn paths(seen: &Seen) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect()
    }

    // spec[verify person.ask.takes-attention]
    #[tokio::test]
    async fn a_question_takes_the_free_turn_and_names_its_session_and_process() {
        let (client, seen) = daemon(vec![answer("held", "available", 0)]).await;
        let turn = Turn::take_with(
            &client,
            "t".into(),
            Some(60),
            Purpose::Question,
            Some("s1".into()),
        )
        .await
        .expect("the turn is free");
        assert_eq!(turn.id, "att_0123456789abcdef");
        let (path, body) = seen.lock().unwrap()[0].clone();
        assert_eq!(path, "/v2/attention");
        assert_eq!(body["purpose"], "question");
        assert_eq!(body["wait_secs"], 0);
        assert_eq!(body["session"], "s1");
        assert_eq!(body["pid"], std::process::id());
    }

    // spec[verify person.ask.open-without-attention]
    #[tokio::test]
    async fn away_or_busy_gives_the_request_back_and_opens_without_a_turn() {
        for (presence, ahead) in [("away", 0), ("on_call", 0), ("available", 1)] {
            let (client, seen) = daemon(vec![
                answer("waiting", presence, ahead),
                answer("ended", presence, 0),
            ])
            .await;
            // --no-wait: no wait for the turn at all.
            let turn = Turn::take_with(&client, "t".into(), Some(0), Purpose::Question, None).await;
            assert!(turn.is_none(), "{presence}");
            assert_eq!(
                paths(&seen),
                [
                    "/v2/attention",
                    "/v2/attention/att_0123456789abcdef/release"
                ],
                "{presence}: the waiting request is withdrawn"
            );
        }
    }

    // spec[verify person.ask.release]
    // spec[verify person.ask.hold-limit]
    #[tokio::test]
    async fn a_hold_is_renewed_until_the_longest_hold_then_given_up() {
        let (client, seen) = daemon(vec![
            answer("held", "available", 0),
            answer("ended", "available", 0),
        ])
        .await;
        let mut turn = Turn {
            token: "t".into(),
            id: "att_0123456789abcdef".into(),
            granted: std::time::Instant::now(),
        };
        turn.renew(&client).await;
        let max = std::time::Duration::from_secs(vapor_events::attention::MAX_HOLD_SECS);
        turn.granted = std::time::Instant::now()
            .checked_sub(max)
            .expect("the clock reaches back ten minutes");
        turn.renew(&client).await;
        assert_eq!(
            paths(&seen),
            [
                "/v2/attention",
                "/v2/attention/att_0123456789abcdef/release"
            ]
        );
        assert_eq!(seen.lock().unwrap()[0].1["id"], "att_0123456789abcdef");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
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

    // spec[verify notification.answer.first-wins]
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
        assert_eq!(
            ask(&args("--forum Is it done?")).unwrap(),
            Plan::Forum("Is it done?".into())
        );
        assert!(ask(&args("Pick --choice one")).is_err());
        assert!(ask(&args("Pick --wait 3 --no-wait")).is_err());
        let (path, body) = write(report(&args("Tests pass --problem --body all")).unwrap());
        assert_eq!(path, "/v2/notifications");
        assert_eq!(
            (body["kind"].as_str(), body["body"].as_str()),
            (Some("problem"), Some("all"))
        );
        assert_eq!(write(report(&args("Done")).unwrap()).1["kind"], "report");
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
