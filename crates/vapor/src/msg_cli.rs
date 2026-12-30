// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! `vapor msg`: messages from one session to another, and the replies.

use crate::{VaporClient, shared};
use vapor_proto::{
    MessageBatch, MessageDeliveryMode, MessageResolution, MessageStatus, MessageUntil,
    ReplySessionMessageRequest, ScopedMessage, SendSessionMessageRequest,
    SendSessionMessageResponse,
};

const HELP: &str = "Message another session on this host or check delivery.

  vapor msg send <session-id> <message...> [--until-merged <url> | --until-done <work-id>]
      [--mode btw|main|urgent] [--expect-reply] [--from <session-id>] [--json]
  vapor msg reply <correlation-id> <message...> [--mode btw|main|urgent] [--from <session-id>] [--json]
  vapor msg status <message-id> [--json]
  vapor msg read <message-id> [--json]

Use --until-merged with a full pull request URL or --until-done with a request ID
from `vapor work`. Both default to --mode main. Vapor skips pending messages and
replies when `vapor land` confirms the merge or the work finishes or is cancelled.

Delivery modes
  btw     Ask during a turn (default without a condition). Codex and Antigravity use `/btw`.
          Claude Code reads the message with its next tool result, or as its next prompt
          if the turn ends first.
  main    Wait until the foreground turn ends and the prompt is free.
  urgent  Flag a blocker during a turn. All modes wait while a person types or reviews a prompt.

Side questions and urgent messages expire after two minutes. Use --mode main for work
that can wait longer. Queued means the host accepted the message. Use status with
the message ID from send or reply to check delivery. Notified means the recipient
received a batch notice. Use read with the ID in that notice to open the batch.

Vapor identifies the sending session by its key. --from can name only that session.
Outside a session, you send as the person and have no session to receive replies.
Pass --expect-reply to include a correlation ID so the recipient can answer with
`vapor msg reply <correlation-id> <answer>`.";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    Help,
    Send {
        session: String,
        text: String,
        mode: MessageDeliveryMode,
        until: Option<MessageUntil>,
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
    Status {
        id: String,
        json: bool,
    },
    Read {
        id: String,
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
        "status" | "read" => {
            let (id, json) = match &args[1..] {
                [flag] if flag == "-h" || flag == "--help" => return Ok(Plan::Help),
                [id] => (id, false),
                [id, flag] | [flag, id] if flag == "--json" => (id, true),
                _ => return Err(format!("usage: vapor msg {first} <message-id> [--json]")),
            };
            if !vapor_proto::valid_peer_message_id(id) {
                return Err("Use the full message ID starting with msg/ or reply/.".into());
            }
            let id = id.clone();
            Ok(if first == "status" {
                Plan::Status { id, json }
            } else {
                Plan::Read { id, json }
            })
        }
        other => Err(format!(
            "unknown `vapor msg` subcommand `{other}`. Run `vapor msg --help`."
        )),
    }
}

fn parse_send(args: &[String]) -> Result<Plan, String> {
    let mut mode = None;
    let mut until = None;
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
                mode = Some(parse_mode(value)?);
            }
            flag @ ("--until-merged" | "--until-done") => {
                if until.is_some() {
                    return Err(
                        "Specify only one condition with --until-merged or --until-done.".into(),
                    );
                }
                i += 1;
                let value = args
                    .get(i)
                    .ok_or_else(|| format!("{flag} needs a value."))?;
                until = Some(if flag == "--until-merged" {
                    let url = vapor_core::messaging::message_pull_request(value)
                        .ok_or("Give --until-merged a full GitHub pull request URL.")?;
                    MessageUntil::Merged(url)
                } else {
                    let id = value
                        .parse::<u64>()
                        .ok()
                        .filter(|n| {
                            vapor_proto::field::valid_id(*n)
                                && value.bytes().all(|b| b.is_ascii_digit())
                        })
                        .ok_or("Give --until-done a positive request ID from `vapor work`.")?;
                    MessageUntil::Work(id)
                });
            }
            "--expect-reply" | "--expects-reply" => expects_reply = true,
            "--from" => {
                i += 1;
                let value = args
                    .get(i)
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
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
            "usage: vapor msg send <session-id> <message...> [--until-merged <url> | --until-done <work-id>] [--mode btw|main|urgent] [--expect-reply]"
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
        mode: mode.unwrap_or(if until.is_some() {
            MessageDeliveryMode::MainTurn
        } else {
            MessageDeliveryMode::BtwSideChat
        }),
        until,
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
            "usage: vapor msg reply <correlation-id> <message...> [--mode btw|main|urgent]"
                .to_owned(),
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

fn sent_text(response: &SendSessionMessageResponse, target: Option<&str>) -> String {
    let id = shared::label(&response.id);
    let item = if target.is_some() { "message" } else { "reply" };
    let outcome = if let Some(reason) = response.resolution {
        let outcome = match reason {
            MessageResolution::Merged => "The pull request already merged.",
            MessageResolution::Finished => "The work already finished.",
            MessageResolution::Cancelled => "The work was already cancelled.",
        };
        format!("Skipped {item} {id}. {outcome}")
    } else if response.queued {
        let mode = response.delivery_mode.as_str();
        let correlation = shared::label(&response.correlation_id);
        match target {
            Some(session) => format!(
                "Queued {mode} message {id} for {} (correlation ID {correlation}).",
                shared::label(session)
            ),
            None => format!("Queued {mode} reply {id} for correlation {correlation}."),
        }
    } else {
        format!("Vapor already queued {item} {id}.")
    };
    format!("{outcome}\nCheck with `vapor msg status {id}`.")
}

fn status_text(status: &MessageStatus) -> String {
    let mut text = format!(
        "{}  Delivery  {}",
        shared::label(&status.id),
        status.delivery.as_str()
    );
    match &status.until {
        Some(MessageUntil::Merged(url)) => {
            text.push_str(&format!("\n  Pull request  {}", shared::label(url)))
        }
        Some(MessageUntil::Work(id)) => text.push_str(&format!("\n  Work request  {id}")),
        None => {}
    }
    if let Some(reason) = status.resolution {
        text.push_str(&format!("\n  Resolution  {}", reason.as_str()));
    }
    if let Some(reply) = status.reply {
        text.push_str(&format!("\n  Reply delivery  {}", reply.as_str()));
    }
    text
}

fn batch_text(batch: &MessageBatch) -> String {
    if batch.lines.is_empty() {
        return "No messages remain in this batch.".into();
    }
    batch
        .lines
        .iter()
        .map(|line| shared::label(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn show<T: serde::Serialize>(
    value: &T,
    json: bool,
    text: impl FnOnce(&T) -> String,
) -> Result<i32, String> {
    let output = if json {
        serde_json::to_string_pretty(value).map_err(|e| e.to_string())?
    } else {
        text(value)
    };
    println!("{output}");
    Ok(0)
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
            until,
            expects_reply,
            from_session,
            json,
        } => {
            let client = VaporClient::local_from_env()?;
            let message = SendSessionMessageRequest {
                text,
                delivery_mode: mode,
                from_session,
                expects_reply,
                correlation_id: None,
            };
            let response = match until {
                Some(until) => {
                    client
                        .send_session_message_until(&session, &ScopedMessage { message, until })
                        .await?
                }
                None => client.send_session_message(&session, &message).await?,
            };
            show(&response, json, |sent| sent_text(sent, Some(&session)))
        }
        Plan::Reply {
            correlation_id,
            text,
            mode,
            from_session,
            json,
        } => {
            let client = VaporClient::local_from_env()?;
            let req = ReplySessionMessageRequest {
                text,
                from_session,
                delivery_mode: mode,
            };
            let response = client.reply_session_message(&correlation_id, &req).await?;
            show(&response, json, |sent| sent_text(sent, None))
        }
        Plan::Status { id, json } => {
            let status = VaporClient::local_from_env()?.message_status(&id).await?;
            show(&status, json, status_text)
        }
        Plan::Read { id, json } => {
            let batch = VaporClient::local_from_env()?
                .read_message_batch(&id)
                .await?;
            show(&batch, json, batch_text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_s(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    proptest::proptest! {
        // [sessions.open] Pasting the reply command or looking up either side's
        // receipt must preserve the entire address, including an initial dash.
        #[test]
        fn a_reply_command_keeps_its_address_and_each_receipt(
            address in "[A-Za-z0-9._-]{1,64}",
            number in proptest::prelude::any::<u64>(),
        ) {
            let line = vapor_core::messaging::format_courteous_message(
                "Ready?", Some("sender"), Some(&address), true,
            );
            let (_, command) = line.split_once("vapor msg ").unwrap();
            let (prefix, _) = command.split_once(" \"<answer>\"").unwrap();
            let mut args: Vec<&str> = prefix.split_whitespace().collect();
            args.push("Yes");
            let Plan::Reply { correlation_id, text, .. } = parse(&vec_s(&args)).unwrap() else {
                panic!("The reply command opened something else");
            };
            proptest::prop_assert_eq!(&correlation_id, &address);
            proptest::prop_assert_eq!(text, "Yes");
            for kind in ["msg", "reply"] {
                let id = format!("{kind}/{address}/{number}");
                let get = |key: &str| parse(&vec_s(&["status", key]));
                proptest::prop_assert_eq!(get(&id), Ok(Plan::Status { id: id.clone(), json: false }));
                for extra in ["/other", "\n", " ", "?"] {
                    let changed = format!("{id}{extra}");
                    proptest::prop_assert!(get(&changed).is_err());
                }
            }
        }
    }

    // [sessions.open]
    #[test]
    fn a_condition_defaults_to_main_and_respects_an_explicit_mode() {
        let url = "https://GitHub.com/Owner/Repo/pull/7/files#review";
        assert!(matches!(
            parse(&vec_s(&["send", "s", "Check", "--until-merged", url])),
            Ok(Plan::Send {
                mode: MessageDeliveryMode::MainTurn,
                ..
            })
        ));
        assert!(matches!(
            parse(&vec_s(&["send", "s", "--until-done", "7", "--expect-reply", "--", "--until-merged", "literal"])),
            Ok(Plan::Send {
                text, mode: MessageDeliveryMode::MainTurn, until: Some(MessageUntil::Work(7)),
                expects_reply: true, ..
            }) if text == "--until-merged literal"
        ));
        for args in [
            ["send", "s", "Check", "--mode", "btw", "--until-done", "7"],
            ["send", "s", "Check", "--until-merged", url, "--mode", "btw"],
        ] {
            assert!(matches!(
                parse(&vec_s(&args)),
                Ok(Plan::Send {
                    mode: MessageDeliveryMode::BtwSideChat,
                    ..
                })
            ));
        }
    }

    #[test]
    fn reject_invalid_conditions_instead_of_sending_without_one() {
        for invalid in ["", "0", "+2", "-1", "9223372036854775808", "done"] {
            assert!(parse(&vec_s(&["send", "s", "Check", "--until-done", invalid])).is_err());
        }
        for invalid in [
            "",
            "owner/repo#7",
            "https://github.com/o/r/issues/7",
            "https://github.com/o/r/pull/4294967296",
        ] {
            assert!(parse(&vec_s(&["send", "s", "Check", "--until-merged", invalid])).is_err());
        }
        for flag in ["--until-merged", "--until-done"] {
            assert!(parse(&vec_s(&["send", "s", "Check", flag])).is_err());
            assert!(parse(&vec_s(&["send", "s", "Check", "--from", flag, "1"])).is_err());
        }
        for (flag, arg) in [
            ("--until-done", "2"),
            ("--until-merged", "https://github.com/o/r/pull/7"),
        ] {
            assert!(
                parse(&vec_s(&[
                    "send",
                    "s",
                    "Check",
                    "--until-done",
                    "1",
                    flag,
                    arg
                ]))
                .is_err()
            );
            assert!(parse(&vec_s(&["reply", "x", "Check", flag, arg])).is_err());
        }
    }

    #[test]
    fn status_and_read_take_one_id() {
        for (verb, id) in [
            ("status", "msg/q/1"),
            ("status", "reply/q/2"),
            ("read", "msg/q/1"),
            ("read", "reply/q/2"),
        ] {
            assert!(parse(&vec_s(&[verb, id, "--json"])).is_ok());
            assert_eq!(
                parse(&vec_s(&[verb, "--json", id])),
                parse(&vec_s(&[verb, id, "--json"]))
            );
            assert_eq!(parse(&vec_s(&[verb, "--help"])), Ok(Plan::Help));
            for args in [
                vec![verb],
                vec![verb, ""],
                vec![verb, id, "extra"],
                vec![verb, "--mode", id],
            ] {
                assert!(parse(&vec_s(&args)).is_err());
            }
        }
        assert!(parse(&vec_s(&["status", "correlation"])).is_err());
        assert!(parse(&vec_s(&["read", "msg/q/1\n"])).is_err());
    }

    #[test]
    fn delivery_and_reply_state_survive_resolution() {
        use vapor_proto::MessageDelivery;
        let status = MessageStatus {
            id: "msg/q/1".into(),
            delivery: MessageDelivery::Delivered,
            until: Some(MessageUntil::Work(7)),
            resolution: Some(MessageResolution::Finished),
            reply: Some(MessageDelivery::Expired),
        };
        let text = status_text(&status);
        for part in [
            "msg/q/1",
            "delivered",
            "Work request  7",
            "finished",
            "Reply delivery  expired",
        ] {
            assert!(text.contains(part), "{text}");
        }
        let batch = MessageBatch {
            lines: vec_s(&["[from a] First\nline", "[from b] Second"]),
        };
        assert_eq!(batch_text(&batch), "[from a] First line\n[from b] Second");
    }

    // [sessions.open] An old host must never get a second, unconditional send.
    #[test]
    fn message_routes_keep_the_condition_and_the_exact_id() {
        const CHILD: &str = "VAPOR_TEST_MSG_ROUTES";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let url = "https://GitHub.com/Owner/Repo/pull/7/files#review";
                let error = run(&vec_s(&["send", "wrap/a", "Check", "--until-merged", url]))
                    .await
                    .unwrap_err();
                assert!(error.contains("404"), "{error}");
                for args in [
                    vec!["send", "wrap/a", "Check"],
                    vec!["reply", "q", "Fixed"],
                    vec!["status", "reply/q/2", "--json"],
                    vec!["read", "msg/q/1"],
                ] {
                    assert_eq!(run(&vec_s(&args)).await.unwrap(), 0);
                }
            });
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let addr = crate::onboarding::stand_in::serve(|call| {
            assert_eq!(call.auth.as_deref(), Some("Bearer fixture"));
            let body: serde_json::Value = serde_json::from_slice(&call.body).unwrap();
            let (status, reply) = match call.what.as_str() {
                "POST /v1/sessions/wrap%2Fa/messages/until" => {
                    assert_eq!(body["message"]["delivery_mode"], "main_turn");
                    assert_eq!(
                        body["until"]["merged"],
                        "https://github.com/owner/repo/pull/7"
                    );
                    (404, "unknown route")
                }
                "POST /v1/sessions/wrap%2Fa/messages" => {
                    assert_eq!(body["delivery_mode"], "btw_side_chat");
                    assert_eq!(body["text"], "Check");
                    (
                        200,
                        r#"{"id":"msg/q/1","correlation_id":"q","queued":true,"delivery_mode":"btw_side_chat"}"#,
                    )
                }
                "POST /v1/messages/q/reply" => (
                    200,
                    r#"{"id":"reply/q/2","correlation_id":"q","queued":false,"delivery_mode":"btw_side_chat","resolution":"cancelled"}"#,
                ),
                "POST /v1/messages/status" => {
                    assert_eq!(body, serde_json::json!({"id":"reply/q/2"}));
                    (
                        200,
                        r#"{"id":"reply/q/2","delivery":"resolved","resolution":"cancelled"}"#,
                    )
                }
                "POST /v1/messages/read" => {
                    assert_eq!(body, serde_json::json!({"id":"msg/q/1"}));
                    (200, r#"{"lines":[]}"#)
                }
                _ => panic!("unexpected request {}", call.what),
            };
            call.answer(status, reply);
        });
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "msg_cli::tests::message_routes_keep_the_condition_and_the_exact_id",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", home.path())
            .env("VAPOR_DAEMON_URL", format!("http://{addr}"))
            .env("VAPOR_SESSION_TOKEN", "fixture")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = String::from_utf8(result.stdout).unwrap();
        assert!(
            result.status.success(),
            "{text}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(text.contains("vapor msg status msg/q/1"));
        assert!(text.contains("vapor msg status reply/q/2"));
        assert!(text.contains("already cancelled"));
        assert!(text.contains(r#""delivery": "resolved""#));
        assert!(text.contains("No messages remain"));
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
                until: None,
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
                until: None,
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
                until: None,
                expects_reply: false,
                from_session: None,
                json: false,
            }
        );
    }
}
