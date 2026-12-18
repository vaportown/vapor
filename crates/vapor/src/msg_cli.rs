// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor msg`: session-to-session messaging with `/btw` side-chat and replies.

use crate::VaporClient;
use std::env;
use vapor_proto::{MessageDeliveryMode, ReplySessionMessageRequest, SendSessionMessageRequest};

const HELP: &str = "Ask another Vapor session on this host a question or send a reply.

  vapor msg send <session-id> <message...> [--mode btw|main|urgent] [--expect-reply] [--from <session-id>] [--json]
  vapor msg reply <correlation-id> <message...> [--mode btw|main] [--from <session-id>] [--json]

Delivery modes
  btw     Ask via `/btw` if supported, otherwise wait for a free main prompt (default).
  main    Wait until the foreground turn ends and the prompt is free.
  urgent  Flag a blocker during a turn. All modes wait while a person types or reviews a prompt.

Side questions and urgent messages expire after two minutes. Use --mode main for work
that can wait longer. A queue receipt confirms only that the host accepted the message.

When run inside a Vapor session, --from defaults to VAPOR_SESSION_ID (or VAPOR_TASK_ID).
Pass --expect-reply to include a correlation ID so the recipient can answer with
`vapor msg reply <correlation-id> <answer>`.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Help,
    Send {
        session: String,
        text: String,
        mode: MessageDeliveryMode,
        expects_reply: bool,
        from_session: Option<String>,
        json: bool,
    },
    Reply {
        correlation_id: String,
        text: String,
        mode: MessageDeliveryMode,
        from_session: Option<String>,
        json: bool,
    },
}

fn parse_mode(raw: &str) -> Result<MessageDeliveryMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "btw" | "side" | "side_chat" | "btw_side_chat" => Ok(MessageDeliveryMode::BtwSideChat),
        "main" | "turn" | "main_turn" => Ok(MessageDeliveryMode::MainTurn),
        "urgent" | "interrupt" | "urgent_interrupt" => Ok(MessageDeliveryMode::UrgentInterrupt),
        other => Err(format!(
            "unknown --mode `{other}` (expected `btw`, `main`, or `urgent`)"
        )),
    }
}

fn parse(args: &[String]) -> Result<Plan, String> {
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Plan::Help);
    };
    match first {
        "-h" | "--help" | "help" => Ok(Plan::Help),
        "send" => parse_send(&args[1..]),
        "reply" => parse_reply(&args[1..]),
        other => Err(format!(
            "unknown `vapor msg` subcommand `{other}`. Run `vapor msg --help`."
        )),
    }
}

fn parse_send(args: &[String]) -> Result<Plan, String> {
    let mut mode = MessageDeliveryMode::BtwSideChat;
    let mut expects_reply = false;
    let mut from_session = None;
    let mut json = false;
    let mut after_sep = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if after_sep {
            positional.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => after_sep = true,
            "-h" | "--help" => return Ok(Plan::Help),
            "--mode" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--mode requires `btw`, `main`, or `urgent`".to_owned())?;
                mode = parse_mode(value)?;
            }
            "--expect-reply" | "--expects-reply" => expects_reply = true,
            "--from" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--from requires a session id".to_owned())?;
                from_session = Some(value.clone());
            }
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor msg send`"));
            }
            text => positional.push(text.to_owned()),
        }
        i += 1;
    }
    if positional.len() < 2 {
        return Err(
            "usage: vapor msg send <session-id> <message...> [--mode btw|main|urgent] [--expect-reply]"
                .to_owned(),
        );
    }
    let session = positional.remove(0);
    let text = positional.join(" ").trim().to_owned();
    if text.is_empty() {
        return Err("message text must not be empty".to_owned());
    }
    Ok(Plan::Send {
        session,
        text,
        mode,
        expects_reply,
        from_session,
        json,
    })
}

fn parse_reply(args: &[String]) -> Result<Plan, String> {
    let mut mode = MessageDeliveryMode::BtwSideChat;
    let mut from_session = None;
    let mut json = false;
    let mut after_sep = false;
    let mut positional = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if after_sep {
            positional.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => after_sep = true,
            "-h" | "--help" => return Ok(Plan::Help),
            "--mode" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--mode requires `btw`, `main`, or `urgent`".to_owned())?;
                mode = parse_mode(value)?;
            }
            "--from" => {
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| "--from requires a session id".to_owned())?;
                from_session = Some(value.clone());
            }
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `vapor msg reply`"));
            }
            text => positional.push(text.to_owned()),
        }
        i += 1;
    }
    if positional.len() < 2 {
        return Err(
            "usage: vapor msg reply <correlation-id> <message...> [--mode btw|main]".to_owned(),
        );
    }
    let correlation_id = positional.remove(0);
    let text = positional.join(" ").trim().to_owned();
    if text.is_empty() {
        return Err("reply text must not be empty".to_owned());
    }
    Ok(Plan::Reply {
        correlation_id,
        text,
        mode,
        from_session,
        json,
    })
}

fn current_session_id() -> Option<String> {
    env::var("VAPOR_SESSION_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            env::var("VAPOR_TASK_ID")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
}

pub async fn run(args: &[String]) -> Result<i32, String> {
    match parse(args)? {
        Plan::Help => {
            println!("{HELP}");
            Ok(0)
        }
        Plan::Send {
            session,
            text,
            mode,
            expects_reply,
            from_session,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let req = SendSessionMessageRequest {
                text,
                delivery_mode: mode,
                from_session: from_session.or_else(current_session_id),
                expects_reply,
                correlation_id: None,
            };
            let resp = client.send_session_message(&session, &req).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Queued {} message {} for {} (correlation_id: {}).",
                    resp.delivery_mode.as_str(),
                    resp.id,
                    session,
                    resp.correlation_id
                );
            }
            Ok(0)
        }
        Plan::Reply {
            correlation_id,
            text,
            mode,
            from_session,
            json,
        } => {
            let client = VaporClient::from_env()?;
            let req = ReplySessionMessageRequest {
                text,
                from_session: from_session.or_else(current_session_id),
                delivery_mode: mode,
            };
            let resp = client.reply_session_message(&correlation_id, &req).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Queued {} reply {} for correlation {}.",
                    resp.delivery_mode.as_str(),
                    resp.id,
                    correlation_id
                );
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_send_with_defaults_and_flags() {
        let plan = parse(&vec_s(&[
            "send",
            "sess-1",
            "Did",
            "CI",
            "pass?",
            "--expect-reply",
        ]))
        .unwrap();
        assert_eq!(
            plan,
            Plan::Send {
                session: "sess-1".into(),
                text: "Did CI pass?".into(),
                mode: MessageDeliveryMode::BtwSideChat,
                expects_reply: true,
                from_session: None,
                json: false,
            }
        );

        let main = parse(&vec_s(&[
            "send",
            "sess-2",
            "Rebase on main.",
            "--mode",
            "main",
            "--from",
            "sess-0",
            "--json",
        ]))
        .unwrap();
        assert_eq!(
            main,
            Plan::Send {
                session: "sess-2".into(),
                text: "Rebase on main.".into(),
                mode: MessageDeliveryMode::MainTurn,
                expects_reply: false,
                from_session: Some("sess-0".into()),
                json: true,
            }
        );
    }

    #[test]
    fn parses_reply() {
        let plan = parse(&vec_s(&["reply", "corr-123", "All", "green."])).unwrap();
        assert_eq!(
            plan,
            Plan::Reply {
                correlation_id: "corr-123".into(),
                text: "All green.".into(),
                mode: MessageDeliveryMode::BtwSideChat,
                from_session: None,
                json: false,
            }
        );

        let with_dashes = parse(&vec_s(&["send", "sess-1", "--", "-v", "flag", "worked"])).unwrap();
        assert_eq!(
            with_dashes,
            Plan::Send {
                session: "sess-1".into(),
                text: "-v flag worked".into(),
                mode: MessageDeliveryMode::BtwSideChat,
                expects_reply: false,
                from_session: None,
                json: false,
            }
        );
    }
}
