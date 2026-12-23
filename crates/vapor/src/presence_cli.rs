// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor presence` and `vapor attention`. Vapor doesn't watch whether the person is free,
//! and keeps no line for their attention. Both commands stay for one release, because agents
//! in running sessions were told to run them before they interrupt the person. They answer
//! at once and never ask the daemon.

use serde_json::{Value, json};

const PRESENCE_HELP: &str =
    "Vapor can't tell whether the person is free, so the state is always unknown. Ask them
in the usual way.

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
