// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a running session tells the daemon. It all goes out from one task, in the order it
//! happened, so a slow or absent daemon never holds up terminal output, and a registration
//! after an account switch arrives after the switch.

use std::sync::{Arc, Mutex, mpsc::SyncSender};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, timeout_at};
use vapor_proto::{AdoptSessionRequest, PoolEvent, dispatch::Attachment};
use vapor_providers::session_options::WithOptions;

use super::InputPoll;
use crate::client::VaporClient;

/// How long a registration waits before it goes out again: at first, and at most.
const AGAIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });
const AGAIN_MAX: Duration = Duration::from_secs(60);

pub(super) enum ToDaemon {
    Event(Box<PoolEvent>, Option<SyncSender<()>>),
    /// Which session this process runs.
    Register(Registration),
    /// What became of the inbox message with this id.
    InboxSettled(String, &'static str),
}

pub(super) enum Registration {
    /// The dispatched task with this id.
    Attach(String, WithOptions<Attachment>),
    /// A session that a person started by hand.
    Adopt(WithOptions<AdoptSessionRequest>),
}

/// A registration that the daemon doesn't have yet, and when it goes out again.
struct Missed {
    registration: Registration,
    at: Instant,
    pause: Duration,
}

/// Sends a registration. The daemon knows a session by it, so one that the daemon may take
/// later is kept.
async fn register(
    client: &VaporClient,
    registration: Registration,
    pause: Duration,
) -> Option<Missed> {
    let refused = match &registration {
        Registration::Attach(id, request) => client.attach_launch(id, request).await.err(),
        Registration::Adopt(request) => client.adopt_with_options(request).await.err(),
    }?;
    if refused.later {
        let at = Instant::now() + pause;
        return Some(Missed {
            registration,
            at,
            pause: (pause * 2).min(AGAIN_MAX),
        });
    }
    if let Registration::Attach(id, _) = registration {
        // The terminal is in raw mode: a bare newline would stair-step.
        eprint!("vapor: warning: failed to attach session `{id}`: {refused}\r\n");
    }
    None
}

pub(super) async fn tell(
    client: VaporClient,
    session: String,
    mut messages: UnboundedReceiver<ToDaemon>,
    settling: Arc<Mutex<InputPoll>>,
) {
    let mut missed: Option<Missed> = None;
    loop {
        let message = match missed.take() {
            None => messages.recv().await,
            Some(waits) => match timeout_at(waits.at, messages.recv()).await {
                Ok(message) => {
                    missed = Some(waits);
                    message
                }
                Err(_) => {
                    missed = register(&client, waits.registration, waits.pause).await;
                    continue;
                }
            },
        };
        match message {
            None => return,
            Some(ToDaemon::Register(newer)) => missed = register(&client, newer, AGAIN).await,
            Some(ToDaemon::Event(event, settled)) => {
                let _ = client.emit_event(&event).await;
                if let Some(settled) = settled {
                    let _ = settled.send(());
                }
            }
            // Best effort: a message the daemon never hears about is offered again,
            // and the session answers with the same outcome without typing it.
            Some(ToDaemon::InboxSettled(id, outcome)) => {
                let _ = client.settle_inbox(&session, &id, outcome).await;
                if id.starts_with(vapor_proto::session_input::INBOX_REF) {
                    let mut settling = settling.lock().unwrap_or_else(|e| e.into_inner());
                    settling.finished(&id);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    /// Answers one request with `status`, and returns the pid that it registers.
    async fn answers(listener: &TcpListener, status: u16) -> u64 {
        let asked = timeout(Duration::from_secs(10), listener.accept()).await;
        let mut stream = BufReader::new(asked.unwrap().unwrap().0);
        let (mut line, mut length) = (String::new(), 0);
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /v1/sessions/adopt "), "{line}");
        while line.trim_end() != "" {
            line.clear();
            stream.read_line(&mut line).await.unwrap();
            let header = line.to_ascii_lowercase();
            if let Some(value) = header.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let reply =
            format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        stream.write_all(reply.as_bytes()).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        body["pid"].as_u64().unwrap()
    }

    #[tokio::test]
    async fn a_registration_goes_out_until_the_daemon_takes_or_refuses_it() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&daemon, None).unwrap();
        let (says, messages) = tokio::sync::mpsc::unbounded_channel();
        let telling = tokio::spawn(tell(client, "s".into(), messages, Arc::default()));
        let registers = |pid: u32| {
            let request = serde_json::json!({"pid": pid, "session_id": "s", "cwd": "/w",
                "account_id": "claude:work", "provider": "claude"});
            let request = serde_json::from_value(request).unwrap();
            let message = ToDaemon::Register(Registration::Adopt(request));
            assert!(says.send(message).is_ok());
        };
        registers(1);
        for status in [503, 409, 500, 403] {
            assert_eq!(answers(&listener, status).await, 1);
        }
        // A newer one takes the place of the one that waits.
        registers(2);
        assert_eq!(answers(&listener, 503).await, 2);
        registers(3);
        loop {
            match answers(&listener, 503).await {
                2 => continue,
                pid => break assert_eq!(pid, 3),
            }
        }
        drop(says);
        // It ends with the session, also while a registration waits.
        let answering = tokio::spawn(async move { while answers(&listener, 503).await == 3 {} });
        telling.await.unwrap();
        answering.abort();
    }
}
