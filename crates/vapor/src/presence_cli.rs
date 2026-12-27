// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Network presence comes from this machine's daemon. Older commands
//! about the person's availability answer immediately without a request.

use crate::client::VaporClient;
use serde_json::{Value, json};
use std::time::Duration;
use vapor_proto::network::{CODEX_ROUTE, ROUTE, Reading, State};

const PRESENCE_HELP: &str = "Check whether this machine has a network route.

  vapor presence network [--json]

Use `--json` for the last return from offline, in Unix seconds.

The person's availability is always unknown. Ask them in the usual way.

  vapor presence [--json]
  vapor presence wait [--json]

`wait` exits 3 at once.";

const ATTENTION_HELP: &str =
    "Show what you have for the person at once, without taking keyboard focus.

  vapor attention take --for window|question|approval [--json]
  vapor attention release <id> [--json]
  vapor attention status [--json]";

/// The exit code of `wait`, because waiting would not help.
const UNKNOWN: i32 = 3;

pub(crate) async fn network(args: &[String]) -> Result<i32, String> {
    if matches!(args, [arg] if matches!(arg.as_str(), "--help" | "-h")) {
        println!("{PRESENCE_HELP}");
        return Ok(0);
    }
    if !args.is_empty() && args != ["--json"] {
        return Err("Use `vapor presence network [--json]`.".into());
    }
    let client = VaporClient::local_from_env()?;
    let (status, body) = client.v2_get(ROUTE, Duration::from_secs(3)).await?;
    if status != 200 {
        return Err(format!(
            "The local service returned HTTP {status} for network presence. Run `vapor doctor`."
        ));
    }
    let reading: Reading = serde_json::from_slice(&body)
        .map_err(|_| "Vapor couldn't read network presence. Run `vapor doctor`.")?;
    if args.is_empty() {
        println!("{}", reading.state.as_str());
    } else {
        println!("{}", json!(reading));
    }
    Ok(0)
}

/// The authenticated check is separate from the route reading. An older
/// or unreachable daemon never authorizes a key.
pub(crate) async fn codex(client: &VaporClient) -> State {
    let Ok((200, body)) = crate::shared::send_authenticated(
        client,
        "POST",
        CODEX_ROUTE,
        Some(b"{}"),
        Duration::from_secs(6),
    )
    .await
    else {
        return State::Unknown;
    };
    serde_json::from_slice(&body).unwrap_or_default()
}

/// Runs `vapor presence ...` or `vapor attention ...`, and returns the exit code.
pub fn run(command: &str, args: &[String]) -> i32 {
    let (text, code) = answer(command, args);
    println!("{text}");
    code
}

/// What a command prints, and its exit code. Other flags of older versions change nothing.
fn answer(command: &str, args: &[String]) -> (String, i32) {
    let has = |flag: &str| args.iter().any(|arg| arg == flag);
    let say = |words: String, value: Value| match has("--json") {
        true => value.to_string(),
        false => words,
    };
    let verb = args.first().map_or("", String::as_str);
    let help = has("-h") || has("--help") || verb == "help";
    if command == "presence" {
        if help {
            return (PRESENCE_HELP.into(), 0);
        }
        let start = "1970-01-01T00:00:00Z";
        let reading = json!({
            "state": "unknown", "since": start, "sampled_at": start, "unread": ["session"],
        });
        let words =
            "unknown\nVapor can't tell whether the person is free. Ask them in the usual way.";
        return (
            say(words.into(), reading),
            if verb == "wait" { UNKNOWN } else { 0 },
        );
    }
    let text = match verb {
        "take" if !help => {
            let purpose = args.iter().skip_while(|arg| *arg != "--for").nth(1);
            let purpose = purpose.map_or("question", String::as_str);
            say(
                format!("att_0 {purpose} held, show no_focus"),
                json!({
                    "id": "att_0", "purpose": purpose, "state": "held",
                    "presentation": "no_focus", "ahead": 0, "presence": "unknown",
                }),
            )
        }
        "release" if !help => {
            let id = args.get(1).map_or("att_0", String::as_str);
            say(
                format!("{id} ended"),
                json!({
                    "id": id, "purpose": "question", "state": "ended", "ahead": 0,
                    "presence": "unknown", "ended": "released",
                }),
            )
        }
        "status" if !help => say(
            "held: nobody".into(),
            json!({ "presence": "unknown", "waiting": [] }),
        ),
        _ => ATTENTION_HELP.into(),
    };
    (text, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn network_rejects_unknown_options_before_consulting_the_daemon() {
        assert!(
            network(&["--host".into(), "example.invalid".into()])
                .await
                .is_err()
        );
        assert_eq!(network(&["--help".into()]).await.unwrap(), 0);
    }

    fn run(line: &str) -> (String, i32) {
        let words: Vec<String> = line.split(' ').map(str::to_owned).collect();
        answer(&words[0], &words[1..])
    }

    // An agent runs these commands before it interrupts the person. Exit code 3 says "ask
    // in the usual way", and a turn is held as soon as it is taken.
    #[test]
    fn both_commands_answer_at_once() {
        let (text, code) = run("presence wait --until available,idle --timeout 60");
        assert!(text.starts_with("unknown\n"), "{text}");
        assert_eq!(code, 3);
        let (text, code) = run("presence --json");
        let reading: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((&reading["state"], code), (&json!("unknown"), 0));

        let (text, code) = run("attention take --for window --hold 30 --json");
        let turn: Value = serde_json::from_str(&text).unwrap();
        assert_eq!((&turn["state"], code), (&json!("held"), 0));
        assert_eq!(turn["purpose"], "window");
        assert_eq!(run("attention release att_1"), ("att_1 ended".into(), 0));
        assert_eq!(run("attention take --help"), (ATTENTION_HELP.into(), 0));
    }
}
