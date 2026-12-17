// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A running Codex session owns both the profile and the native thread ID.
//! A missing control socket, closed turn, or dialog makes steering unavailable.
//! No request starts or resumes a thread, or writes to the terminal.

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use vapor_proto::selection_effects::WrapperObservation;
use vapor_providers::trail::uuid;

const LIMIT: Duration = Duration::from_millis(900);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Channel {
    pub(crate) home: PathBuf,
    pub(crate) thread: String,
    pub(crate) cwd: String,
}

pub(crate) struct Turn<S> {
    socket: WebSocketStream<S>,
    thread: String,
    cwd: String,
    id: String,
}

impl Channel {
    pub(crate) async fn active(
        &self,
    ) -> Option<Turn<impl AsyncRead + AsyncWrite + Unpin + Send + use<>>> {
        timeout(LIMIT, async {
            let stream = vapor_os::codex::control(&self.home).await.ok()?;
            self.discover(stream).await
        })
        .await
        .ok()?
    }

    async fn discover<S: AsyncRead + AsyncWrite + Unpin>(&self, stream: S) -> Option<Turn<S>> {
        if !uuid(&self.thread) {
            return None;
        }
        let config = WebSocketConfig::default()
            .max_frame_size(Some(65536))
            .max_message_size(Some(65536));
        let (mut socket, _) =
            tokio_tungstenite::client_async_with_config("ws://localhost/", stream, Some(config))
                .await
                .ok()?;
        let init = rpc(
            &mut socket,
            1,
            "initialize",
            json!({
                "clientInfo":{"name":"vapor","title":"Vapor","version":env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
        if init["result"]["codexHome"].as_str()? != self.home.to_str()? {
            return None;
        }
        socket
            .send(Message::text(
                json!({"method":"initialized","params":{}}).to_string(),
            ))
            .await
            .ok()?;
        // Ask for one header. The thread's turns and tool output stay in Codex.
        let page = rpc(
            &mut socket,
            2,
            "thread/turns/list",
            json!({
                "threadId":self.thread, "limit":1, "sortDirection":"desc", "itemsView":"notLoaded"
            }),
        )
        .await?;
        let [item] = page["result"]["data"].as_array()?.as_slice() else {
            return None;
        };
        let id = item["id"].as_str()?;
        if !uuid(id) || item["status"] != "inProgress" || item["itemsView"] != "notLoaded" {
            return None;
        }
        let mut turn = Turn {
            socket,
            thread: self.thread.clone(),
            cwd: self.cwd.clone(),
            id: id.to_owned(),
        };
        turn.clear(3).await.then_some(turn)
    }
}

async fn rpc<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    id: u32,
    method: &str,
    params: Value,
) -> Option<Value> {
    let request = json!({"id":id,"method":method,"params":params});
    socket.send(Message::text(request.to_string())).await.ok()?;
    for _ in 0..16 {
        let frame = socket.next().await?.ok()?;
        if matches!(frame, Message::Ping(_) | Message::Pong(_)) {
            continue;
        }
        let Message::Text(bytes) = frame else {
            return None;
        };
        let response: Value = serde_json::from_str(&bytes).ok()?;
        if response.get("method").is_some() {
            if response.get("id").is_some() {
                return None;
            }
            continue;
        }
        return (response["id"] == id
            && (response.get("result").is_some() != response.get("error").is_some()))
        .then_some(response);
    }
    None
}

impl<S: AsyncRead + AsyncWrite + Unpin> Turn<S> {
    // The app echoes only an opaque reference bound to this thread and turn.
    pub(crate) fn token(&self) -> String {
        vapor_providers::codex::turn_token(&self.thread, &self.id)
    }

    async fn clear(&mut self, id: u32) -> bool {
        let Some(reply) = rpc(
            &mut self.socket,
            id,
            "thread/read",
            json!({
                "threadId":self.thread,"includeTurns":false
            }),
        )
        .await
        else {
            return false;
        };
        let thread = &reply["result"]["thread"];
        thread["id"] == self.thread
            && thread["cwd"] == self.cwd
            && thread["threadSource"] == "user"
            && thread["originator"] == "codex-tui"
            && thread["status"]["type"] == "active"
            && thread["status"]["activeFlags"]
                .as_array()
                .is_some_and(Vec::is_empty)
    }

    // spec[impl session.live.steer]
    pub(crate) async fn steer(
        mut self,
        text: &str,
        current: impl FnOnce() -> bool,
    ) -> WrapperObservation {
        use WrapperObservation::*;
        if !vapor_proto::session_input::valid_text(text)
            || !matches!(timeout(LIMIT, self.clear(4)).await, Ok(true))
            || !current()
        {
            return Untyped;
        }
        let answer = timeout(
            LIMIT,
            rpc(
                &mut self.socket,
                5,
                "turn/steer",
                json!({
                    "threadId":self.thread,"expectedTurnId":self.id,
                    "input":[{"type":"text","text":text}]
                }),
            ),
        )
        .await;
        let Ok(Some(reply)) = answer else {
            return Uncertain;
        };
        if reply["result"]["turnId"] == self.id {
            Submitted
        } else if matches!(reply["error"]["code"].as_i64(), Some(-32602..=-32600)) {
            Untyped
        } else {
            Uncertain
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, duplex};

    const THREAD: &str = "11111111-2222-4333-8444-555555555555";
    const TURN: &str = "77777777-2222-4333-8444-555555555555";

    async fn next(socket: &mut WebSocketStream<DuplexStream>, method: &str) -> Value {
        let frame = socket.next().await.unwrap().unwrap();
        let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(request["method"], method);
        request
    }

    async fn respond(socket: &mut WebSocketStream<DuplexStream>, result: Value) {
        socket
            .send(Message::text(result.to_string()))
            .await
            .unwrap();
    }

    async fn scripted(stream: DuplexStream, case: &str) {
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let init = next(&mut socket, "initialize").await;
        respond(
            &mut socket,
            json!({"id":init["id"],"result":{"codexHome":"/fixture"}}),
        )
        .await;
        next(&mut socket, "initialized").await;
        respond(
            &mut socket,
            json!({"method":"remoteControl/status/changed","params":{}}),
        )
        .await;
        let page = next(&mut socket, "thread/turns/list").await;
        assert_eq!(
            page["params"],
            json!({"threadId":THREAD,"limit":1,"sortDirection":"desc","itemsView":"notLoaded"})
        );
        let status = if case == "ended" {
            "completed"
        } else {
            "inProgress"
        };
        let id = if case == "advanced" {
            "88888888-2222-4333-8444-555555555555"
        } else {
            TURN
        };
        respond(&mut socket,json!({"id":page["id"],"result":{"data":[{"status":status,"itemsView":"notLoaded","id":id}]}})).await;
        if case != "ended" {
            for pass in [1, 2] {
                let read = next(&mut socket, "thread/read").await;
                assert_eq!(
                    read["params"],
                    json!({"threadId":THREAD,"includeTurns":false})
                );
                let flags = match (case, pass) {
                    ("approval", 1) => vec!["waitingOnApproval"],
                    ("question", 2) | ("asking", 1) => vec!["waitingOnUserInput"],
                    _ => vec![],
                };
                respond(
                    &mut socket,
                    json!({"id":read["id"],"result":{"thread":{
                        "id":THREAD,"cwd":"/work","threadSource":"user","originator":"codex-tui","status":{"type":"active","activeFlags":flags}
                    }}}),
                )
                .await;
                if !flags.is_empty() || matches!(case, "tools" | "advanced") {
                    break;
                }
            }
        }
        if matches!(
            case,
            "ended" | "approval" | "question" | "menu" | "tools" | "advanced" | "asking"
        ) {
            assert!(!matches!(socket.next().await, Some(Ok(Message::Text(_)))));
            return;
        }
        let request = next(&mut socket, "turn/steer").await;
        assert_eq!(
            request["params"],
            json!({
                "threadId":THREAD,"expectedTurnId":TURN,"input":[{"type":"text","text":"Use both examples"}]
            })
        );
        let id = &request["id"];
        let result = match case {
            "lost" => return,
            "replaced" => json!({"id":id,"error":{"code":-32600,"message":"turn changed"}}),
            "wrong" => json!({"id":id,"result":{"turnId":THREAD}}),
            "accepted" => json!({"id":id,"result":{"turnId":TURN}}),
            _ => unreachable!(),
        };
        respond(&mut socket, result).await;
    }

    // An in-memory client supplies only an active turn header. It never
    // receives a request to read turn content or send a correction.
    // spec[verify session.activity.tools-summarized]
    #[tokio::test]
    async fn active_tools_require_a_live_turn_and_matching_working_screen() {
        use crate::autopilot::{Pace, Status, StatusTracker, tool_activity};
        use vapor_proto::{ProviderKind, SessionId};
        let channel = Channel {
            home: "/fixture".into(),
            thread: THREAD.into(),
            cwd: "/work".into(),
        };
        let records = [
            json!({"type":"session_meta","payload":{"id":THREAD,"originator":"codex-tui","source":"cli","cwd":"/work","model_provider":"openai"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":TURN}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"first","arguments":"private"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"first","output":"private"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"exec_command","call_id":"second","arguments":"private"}}),
        ]
        .into_iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
        async fn header(channel: &Channel, case: &str) -> Option<(String, String)> {
            let (stream, client) = duplex(16384);
            let probe = async {
                let turn = channel.discover(stream).await?;
                Some((turn.thread.clone(), turn.token()))
            };
            let (result, ()) = tokio::join!(probe, scripted(client, case));
            result
        }

        timeout(Duration::from_secs(3), async {
            let before = header(&channel, "tools").await.unwrap();
            let (kind, count) = vapor_providers::codex::active_tool_run(
                records.as_bytes(),
                &before.0,
                &before.1,
                "/work",
            )
            .unwrap();
            let label = tool_activity(kind);
            let mut tracker = StatusTracker::new(
                SessionId("fixture".into()),
                std::time::Instant::now(),
                Pace::default(),
            );
            let show = |state: &StatusTracker, after: Option<&(String, String)>| {
                (after == Some(&before) && state.working_detail() == Some(label))
                    .then_some((label.label(), count.get()))
            };
            for (visible, matched) in [
                ("• Running private", true),
                ("• Reading private", false),
                ("• Thinking…", false),
                ("• Running private", true),
            ] {
                let grid = vec![visible.chars().collect()];
                tracker.set_base(Status::working().with_working_frame(ProviderKind::Codex, &grid));
                assert_eq!(show(&tracker, Some(&before)).is_some(), matched);
            }
            for (case, expected) in [
                ("tools", Some(("Running commands", 2))),
                ("ended", None),
                ("approval", None),
                ("asking", None),
                ("advanced", None),
            ] {
                let after = header(&channel, case).await;
                assert_eq!(show(&tracker, after.as_ref()), expected, "{case}");
            }
            tracker.set_base(Status::idle());
            assert!(show(&tracker, Some(&before)).is_none());
        })
        .await
        .unwrap();
    }

    // spec[verify session.live.steer]
    #[tokio::test]
    async fn session_input_only_confirms_the_exact_working_turn() {
        use WrapperObservation::*;
        let channel = Channel {
            home: "/fixture".into(),
            thread: THREAD.to_owned(),
            cwd: "/work".into(),
        };
        for (case, expected) in [
            ("ended", None),
            ("approval", None),
            ("question", Some(Untyped)),
            ("menu", Some(Untyped)),
            ("accepted", Some(Submitted)),
            ("lost", Some(Uncertain)),
            ("replaced", Some(Untyped)),
            ("wrong", Some(Uncertain)),
        ] {
            let (stream, client) = duplex(16384);
            let test = async {
                let attempt = async {
                    let turn = channel.discover(stream).await?;
                    assert!(vapor_proto::selection_effects::request_id(&turn.token()));
                    Some(turn.steer("Use both examples", || case != "menu").await)
                };
                let (result, ()) = tokio::join!(attempt, scripted(client, case));
                assert_eq!(result, expected, "{case}");
            };
            timeout(Duration::from_secs(3), test).await.unwrap();
        }
    }
}
