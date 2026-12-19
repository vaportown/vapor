// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor attention`: take a turn to interrupt the person, so only one agent at a
//! time does.
use std::time::{Duration, Instant};

use vapor_events::attention::{Answer, Ask, Line, MAX_WAIT_SECS, Purpose, Standing};

use crate::VaporClient;

const HELP: &str = "Take a turn before you interrupt the person, so only one agent at a time does.

  vapor attention take --for window|question|approval [--urgent] [--now]
                       [--hold SECS] [--timeout SECS] [--pid PID] [--json]
  vapor attention release <id> [--json]
  vapor attention status [--json]

`take` waits in one line per host until the turn is yours, then prints its id and
how to show yourself: front (bring a window forward), no_focus (show without
taking keyboard focus), or behind (open behind the active window, no sound). While
the person is away the line waits. During a call or a screen share the turn comes
as behind, while they watch video as no_focus, and while they type after a short
pause, or as no_focus after 8 seconds. --urgent goes ahead of the line and --now
ignores presence; both take focus. The turn lasts --hold seconds (default 120, at
most 600), until you release it, or until your session or --pid exits. Outside a
session, pass --pid for the program that shows the window, or the turn lasts until
--hold ends. A session can renew or release only its own requests. `take` exits 0
with the turn, 2 when --timeout passes first (default 600 seconds, and the request
is withdrawn), and 4 when the request ended without the turn.

Presence and the line stay on this host.";

/// How long `take` waits without --timeout.
const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// The exit code when the wait ends before the turn comes.
const TIMED_OUT: i32 = 2;
/// The exit code when the request ended before the turn came.
const ENDED: i32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help,
    Take {
        ask: Ask,
        timeout: Duration,
        json: bool,
    },
    Release {
        id: String,
        json: bool,
    },
    Status {
        json: bool,
    },
}

fn parse(args: &[String]) -> Result<Command, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    let mut json = false;
    let mut ask = Ask::default();
    let mut timeout = None;
    let mut words = Vec::new();
    let mut iter = rest.iter();
    let number = |name: &str, value: Option<&String>| -> Result<u64, String> {
        value
            .ok_or_else(|| format!("{name} needs a value. Run `vapor attention --help`."))?
            .parse::<u64>()
            .map_err(|_| format!("Use a whole number for {name}."))
    };
    let take = verb == "take";
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Command::Help),
            "--json" => json = true,
            "--for" if take => {
                let name = iter
                    .next()
                    .ok_or("--for needs window, question, or approval.")?;
                ask.purpose =
                    Some(Purpose::parse(name).ok_or_else(|| {
                        format!("{name:?} is not window, question, or approval.")
                    })?);
            }
            "--urgent" if take => ask.urgent = true,
            "--now" if take => ask.now = true,
            "--hold" if take => ask.hold_secs = Some(number("--hold", iter.next())?),
            "--timeout" if take => timeout = Some(number("--timeout", iter.next())?),
            "--pid" if take => {
                ask.pid = Some(
                    u32::try_from(number("--pid", iter.next())?)
                        .map_err(|_| "--pid is out of range.")?,
                )
            }
            other if !other.starts_with('-') => words.push(other.to_owned()),
            other => {
                return Err(format!(
                    "Unknown argument {other}. Run `vapor attention --help`."
                ));
            }
        }
    }
    match verb.as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "take" if words.is_empty() => {
            if ask.purpose.is_none() {
                return Err("Name a purpose with --for window, question, or approval.".into());
            }
            Ok(Command::Take {
                ask,
                timeout: Duration::from_secs(timeout.unwrap_or(DEFAULT_TIMEOUT_SECS)),
                json,
            })
        }
        "release" => match words.as_slice() {
            [id] if is_id(id) => Ok(Command::Release {
                id: id.clone(),
                json,
            }),
            _ => Err("Name one attention id, such as att_0123456789abcdef.".into()),
        },
        "status" if words.is_empty() => Ok(Command::Status { json }),
        _ => Err(format!(
            "Unknown attention command {verb}. Run `vapor attention --help`."
        )),
    }
}

fn is_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with("att_")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whether the daemon has no attention routes: an older daemon (404 for an unknown
/// route), or one reached through the relay or another host (a refusal with no
/// message of the attention routes' own).
fn missing(status: u16, body: &[u8]) -> bool {
    let error = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_owned));
    match status {
        404 => error.is_none_or(|e| e != "no such attention request"),
        403 => error.is_none_or(|e| !e.contains("attention") && !e.contains("another session")),
        _ => false,
    }
}

fn refusal(status: u16, body: &[u8]) -> String {
    let message = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(crate::trigger_cli::terminal_safe))
        .unwrap_or_else(|| format!("status {status}"));
    format!("The daemon refused the attention request: {message}.")
}

/// One `POST /v2/attention`. `Ok(None)` when the daemon has no such route.
pub(crate) async fn ask_once(
    client: &VaporClient,
    token: &str,
    ask: &Ask,
) -> Result<Option<Answer>, String> {
    let body = serde_json::to_vec(ask).map_err(|e| e.to_string())?;
    let wait = ask.wait_secs.unwrap_or(0);
    let (status, reply) = client
        .v2_send(
            "POST",
            "/v2/attention",
            Some(&body),
            Some(token),
            Duration::from_secs(wait + 10),
        )
        .await?;
    if (200..300).contains(&status) {
        return serde_json::from_slice(&reply)
            .map(Some)
            .map_err(|e| format!("The daemon returned an unreadable attention answer: {e}."));
    }
    if missing(status, &reply) {
        return Ok(None);
    }
    Err(refusal(status, &reply))
}

/// Releases a request. Errors are reported, not fatal, to callers that clean up.
pub(crate) async fn release(
    client: &VaporClient,
    token: &str,
    id: &str,
) -> Result<Option<Answer>, String> {
    let (status, reply) = client
        .v2_send(
            "POST",
            &format!("/v2/attention/{id}/release"),
            Some(b"{}"),
            Some(token),
            Duration::from_secs(10),
        )
        .await?;
    if (200..300).contains(&status) {
        return serde_json::from_slice(&reply)
            .map(Some)
            .map_err(|e| format!("The daemon returned an unreadable attention answer: {e}."));
    }
    if missing(status, &reply) {
        return Ok(None);
    }
    Err(refusal(status, &reply))
}

/// What a caller of [`take`] wants after each answer while it waits.
pub(crate) enum Keep {
    Waiting,
    Stop,
}

/// Waits for the turn up to `timeout`. Returns the last answer, or `None` when the
/// daemon has no attention routes. `keep` sees each waiting answer and may stop.
pub(crate) async fn take(
    client: &VaporClient,
    token: &str,
    mut ask: Ask,
    timeout: Duration,
    mut keep: impl FnMut(&Answer) -> Keep,
) -> Result<Option<Answer>, String> {
    let started = Instant::now();
    loop {
        let left = timeout.saturating_sub(started.elapsed()).as_secs();
        ask.wait_secs = Some(left.min(MAX_WAIT_SECS));
        let Some(answer) = ask_once(client, token, &ask).await? else {
            return Ok(None);
        };
        if answer.state != Standing::Waiting {
            return Ok(Some(answer));
        }
        if left == 0 || matches!(keep(&answer), Keep::Stop) {
            return Ok(Some(answer));
        }
        ask = Ask {
            id: Some(answer.id.clone()),
            pid: None,
            purpose: None,
            ..ask
        };
    }
}

fn line(answer: &Answer) -> String {
    let mut text = format!(
        "{} {} {}",
        answer.id,
        answer.purpose.as_str(),
        state_name(answer)
    );
    if let Some(presentation) = answer.presentation {
        text.push_str(&format!(", show {}", presentation.as_str()));
    }
    if let Some(until) = &answer.expires_at {
        let until = until.to_string();
        text.push_str(&format!(", until {}Z", until.get(11..19).unwrap_or(&until)));
    }
    if answer.state == Standing::Waiting {
        text.push_str(&format!(", {} ahead", answer.ahead));
    }
    text.push_str(&format!(", presence {}", answer.presence));
    text
}

fn state_name(answer: &Answer) -> String {
    match (answer.state, answer.ended) {
        (Standing::Held, _) => "held".into(),
        (Standing::Waiting, _) => "waiting".into(),
        (Standing::Ended, Some(how)) => format!(
            "ended ({})",
            serde_json::to_value(how)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        (Standing::Ended, None) => "ended".into(),
    }
}

fn print<T: serde::Serialize>(value: &T, text: String, json: bool) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string(value).map_err(|e| e.to_string())?
        );
    } else {
        println!("{text}");
    }
    Ok(())
}

const NO_ROUTE: &str = "The daemon has no attention line. Attention is read on its own host only, and an older daemon needs `vapor daemon restart` after you install this version.";

/// Runs `vapor attention ...` and returns the exit code.
// spec[impl person.attention.request]
pub async fn run(args: &[String]) -> Result<i32, String> {
    let command = parse(args)?;
    if command == Command::Help {
        println!("{HELP}");
        return Ok(0);
    }
    let client = VaporClient::from_env()?;
    match command {
        Command::Help => Ok(0),
        Command::Status { json } => {
            let (status, body) = client
                .v2_get("/v2/attention", Duration::from_secs(10))
                .await?;
            if missing(status, &body) {
                return Err(NO_ROUTE.into());
            }
            if !(200..300).contains(&status) {
                return Err(refusal(status, &body));
            }
            let view: Line = serde_json::from_slice(&body)
                .map_err(|e| format!("The daemon returned an unreadable attention line: {e}."))?;
            let mut text = format!("presence {}", view.presence);
            match &view.holder {
                Some(h) => text.push_str(&format!(
                    "\nheld: {} {} show {}",
                    h.id,
                    h.purpose.as_str(),
                    h.presentation.map_or("front", |p| p.as_str())
                )),
                None => text.push_str("\nheld: nobody"),
            }
            for w in &view.waiting {
                text.push_str(&format!(
                    "\nwaiting: {} {}{}",
                    w.id,
                    w.purpose.as_str(),
                    if w.urgent { " urgent" } else { "" }
                ));
            }
            print(&view, text, json)?;
            Ok(0)
        }
        Command::Release { id, json } => {
            let token = crate::notification_cli::token(&client)?;
            let answer = release(&client, &token, &id).await?.ok_or(NO_ROUTE)?;
            print(&answer, line(&answer), json)?;
            Ok(0)
        }
        Command::Take { ask, timeout, json } => {
            let token = crate::notification_cli::token(&client)?;
            let mut told = false;
            let answer = take(&client, &token, ask, timeout, |waiting| {
                if !json && !told {
                    eprintln!("Waiting for the person's attention: {}", line(waiting));
                    told = true;
                }
                Keep::Waiting
            })
            .await?
            .ok_or(NO_ROUTE)?;
            match answer.state {
                Standing::Held => {
                    print(&answer, line(&answer), json)?;
                    Ok(0)
                }
                Standing::Waiting => {
                    // Leave the line rather than hold a place nobody watches.
                    let ended = release(&client, &token, &answer.id)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or(answer);
                    print(&ended, line(&ended), json)?;
                    if !json {
                        eprintln!(
                            "The turn did not come within {}s; the request was withdrawn.",
                            timeout.as_secs()
                        );
                    }
                    Ok(TIMED_OUT)
                }
                Standing::Ended => {
                    print(&answer, line(&answer), json)?;
                    Ok(ENDED)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_take_release_status_and_refuses_the_rest() {
        assert_eq!(parse(&[]), Ok(Command::Help));
        assert_eq!(
            parse(&args(&["status", "--json"])),
            Ok(Command::Status { json: true })
        );
        assert_eq!(
            parse(&args(&["release", "att_00ff"])),
            Ok(Command::Release {
                id: "att_00ff".into(),
                json: false
            })
        );
        assert_eq!(
            parse(&args(&[
                "take",
                "--for",
                "question",
                "--urgent",
                "--hold",
                "30",
                "--timeout",
                "5",
                "--pid",
                "77"
            ])),
            Ok(Command::Take {
                ask: Ask {
                    purpose: Some(Purpose::Question),
                    urgent: true,
                    hold_secs: Some(30),
                    pid: Some(77),
                    ..Ask::default()
                },
                timeout: Duration::from_secs(5),
                json: false
            })
        );
        for bad in [
            &["take"][..],
            &["take", "--for", "nap"],
            &["take", "--for", "window", "--hold", "x"],
            &["take", "--for", "window", "extra"],
            &["release"],
            &["release", "ntf_1"],
            &["release", "att_1", "att_2"],
            &["status", "--urgent"],
            &["later"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn an_older_daemon_reads_as_missing_but_an_unknown_id_does_not() {
        assert!(missing(404, br#"{"error":"no such /v2 route"}"#));
        assert!(missing(403, b""));
        assert!(!missing(404, br#"{"error":"no such attention request"}"#));
        assert!(!missing(400, br#"{"error":"bad"}"#));
        assert!(!missing(
            403,
            br#"{"error":"this attention request belongs to another session"}"#
        ));
        assert!(!missing(
            403,
            br#"{"error":"a wrapper token reports its session's lifecycle; it does not ask for attention"}"#
        ));
    }

    #[test]
    fn the_line_names_the_turn_and_how_to_show() {
        let answer = Answer {
            id: "att_1".into(),
            purpose: Purpose::Window,
            state: Standing::Held,
            presentation: Some(vapor_events::attention::Presentation::Behind),
            ahead: 0,
            presence: vapor_events::presence::State::OnCall,
            expires_at: Some(vapor_events::Timestamp::from_millis(3_600_000)),
            ended: None,
        };
        assert_eq!(
            line(&answer),
            "att_1 window held, show behind, until 01:00:00Z, presence on_call"
        );
    }
}
