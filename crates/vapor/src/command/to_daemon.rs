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
use crate::client::{Sent, VaporClient};

/// Registrations back off from one second to the same interval as reports.
const AGAIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });
const REPORT_AGAIN: Duration = Duration::from_secs(3);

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
            pause: (pause * 2).min(REPORT_AGAIN),
        });
    }
    if let Registration::Attach(id, _) = registration {
        // The terminal is in raw mode: a bare newline would stair-step.
        eprint!("vapor: warning: failed to attach session `{id}`: {refused}\r\n");
    }
    None
}

/// The newest value of one part of the session. Only an unanswered report
/// has a deadline. A change supersedes it even while the daemon is away.
struct Report {
    event: Box<PoolEvent>,
    id: Option<String>,
    retry: Option<Instant>,
}

impl Report {
    async fn send(&mut self, client: &VaporClient) {
        self.retry = match client.report_event(&self.event, &mut self.id).await {
            Ok(Sent::Accepted | Sent::Unsupported) => None,
            _ => Some(Instant::now() + REPORT_AGAIN),
        };
    }

    async fn update(
        slot: &mut Option<Self>,
        event: Box<PoolEvent>,
        client: &VaporClient,
        registering: bool,
    ) {
        // During an outage keep the deadline and replace just the value.
        let retry = slot.as_ref().and_then(|last| last.retry);
        let report = slot.insert(Self {
            event,
            id: None,
            retry,
        });
        if registering {
            // The daemon needs a session record to apply the report to.
            report.retry = Some(Instant::now());
        } else if retry.is_none() {
            report.send(client).await;
        }
    }
}

pub(super) async fn tell(
    client: VaporClient,
    session: String,
    mut messages: UnboundedReceiver<ToDaemon>,
    settling: Arc<Mutex<InputPoll>>,
) {
    let mut missed: Option<Missed> = None;
    let mut activity: Option<Report> = None;
    let mut title: Option<Report> = None;
    loop {
        let due = [&mut activity, &mut title]
            .into_iter()
            .flatten()
            .filter_map(|report| Some((report.retry?, report)))
            .min_by_key(|(at, _)| *at);
        let next = missed
            .as_ref()
            .map(|m| m.at)
            .or_else(|| due.as_ref().map(|r| r.0));
        let message = match next {
            None => messages.recv().await,
            Some(at) => match timeout_at(at, messages.recv()).await {
                Ok(message) => message,
                Err(_) => {
                    if let Some(waits) = missed.take() {
                        missed = register(&client, waits.registration, waits.pause).await;
                    } else if let Some((_, report)) = due {
                        report.send(&client).await;
                    }
                    continue;
                }
            },
        };
        match message {
            None => return,
            Some(ToDaemon::Register(newer)) => missed = register(&client, newer, AGAIN).await,
            Some(ToDaemon::Event(event, settled)) => {
                match *event {
                    PoolEvent::SessionStatus { .. } => {
                        Report::update(&mut activity, event, &client, missed.is_some()).await;
                    }
                    PoolEvent::SessionTitle { .. } => {
                        Report::update(&mut title, event, &client, missed.is_some()).await;
                    }
                    _ => {
                        // A move or exit retires any pending state of the previous client.
                        if matches!(
                            *event,
                            PoolEvent::SessionEnded { .. } | PoolEvent::HandoffCommitted(_)
                        ) {
                            activity = None;
                            title = None;
                            missed = None;
                        }
                        let _ = client.emit_event(&event).await;
                    }
                }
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
    use tokio::net::{TcpListener, TcpSocket};
    use tokio::sync::mpsc::UnboundedSender;
    use tokio::task::JoinHandle;
    use tokio::time::timeout;
    use vapor_proto::{
        AccountId, AttentionKind, ProviderKind, SessionActivity, SessionId, TaskAttention,
    };

    async fn answer(listener: &TcpListener, path: &str, status: u16) -> serde_json::Value {
        let asked = timeout(Duration::from_secs(10), listener.accept()).await;
        let mut stream = BufReader::new(asked.unwrap().unwrap().0);
        let (mut line, mut length) = (String::new(), 0);
        stream.read_line(&mut line).await.unwrap();
        assert!(line.starts_with(path), "{line}");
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
        if body.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::from_slice(&body).unwrap()
    }

    async fn answers(listener: &TcpListener, status: u16) -> u64 {
        answer(listener, "POST /v1/sessions/adopt ", status).await["pid"]
            .as_u64()
            .unwrap()
    }

    fn activity(activity: SessionActivity) -> PoolEvent {
        PoolEvent::SessionStatus {
            session_id: SessionId("s".into()),
            activity,
            attention: (activity == SessionActivity::NeedsYou).then(|| TaskAttention {
                kind: AttentionKind::Question,
                message: "Which file?".into(),
                since_secs: 12,
            }),
            detail: None,
        }
    }

    // Wait until the sender has handled a message, including any first attempt.
    async fn offer(says: &UnboundedSender<ToDaemon>, event: PoolEvent) {
        let (sent, received) = std::sync::mpsc::sync_channel(1);
        assert!(
            says.send(ToDaemon::Event(Box::new(event), Some(sent)))
                .is_ok()
        );
        tokio::task::spawn_blocking(move || received.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();
    }

    async fn advance_retry() {
        tokio::time::pause();
        tokio::time::advance(REPORT_AGAIN).await;
        tokio::time::resume();
    }

    async fn reported(listener: &TcpListener, status: u16) -> PoolEvent {
        let body = answer(listener, "POST /v1/events/emit ", status).await;
        serde_json::from_value(body["event"].clone()).unwrap()
    }

    // Reserve the port so we can start the daemon after the wrapper.
    fn wrapper() -> (TcpSocket, UnboundedSender<ToDaemon>, JoinHandle<()>) {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let daemon = format!("http://{}", socket.local_addr().unwrap());
        let client = VaporClient::new(&daemon, None).unwrap();
        let (says, messages) = tokio::sync::mpsc::unbounded_channel();
        let telling = tokio::spawn(tell(client, "s".into(), messages, Arc::default()));
        (socket, says, telling)
    }

    #[tokio::test]
    async fn a_turn_that_ends_while_the_daemon_is_away_reports_idle_on_return() {
        let (socket, says, telling) = wrapper();
        let idle = activity(SessionActivity::Idle);
        let title = |text: &str| PoolEvent::SessionTitle {
            session_id: SessionId("s".into()),
            title: text.into(),
        };
        let listener = socket.listen(8).unwrap();
        // Drop connections immediately. On a Mac, connecting before listen()
        // can time out, which makes the client skip the next /v2/meta probe.
        {
            let away = async {
                offer(&says, idle.clone()).await;
                offer(&says, title("First")).await;
                offer(&says, title("Last")).await;
            };
            tokio::pin!(away);
            loop {
                tokio::select! {
                    () = &mut away => break,
                    connection = listener.accept() => drop(connection.unwrap()),
                }
            }
        }
        advance_retry().await;
        answer(&listener, "GET /v2/meta ", 404).await;
        assert_eq!(reported(&listener, 204).await, idle);
        assert_eq!(reported(&listener, 204).await, title("Last"));
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_newer_status_replaces_a_failed_one_and_keeps_the_question() {
        let (socket, says, telling) = wrapper();
        let listener = socket.listen(8).unwrap();
        let working = activity(SessionActivity::Working);
        tokio::join!(offer(&says, working.clone()), async {
            answer(&listener, "GET /v2/meta ", 404).await;
            assert_eq!(reported(&listener, 503).await, working);
        });
        offer(&says, activity(SessionActivity::Idle)).await;
        let question = activity(SessionActivity::NeedsYou);
        offer(&says, question.clone()).await;
        advance_retry().await;
        assert_eq!(reported(&listener, 204).await, question);
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_pending_status_does_not_keep_the_wrapper_alive() {
        let (_socket, says, telling) = wrapper();
        offer(&says, activity(SessionActivity::Working)).await;
        let ended = PoolEvent::SessionEnded {
            session_id: SessionId("s".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 10,
        };
        offer(&says, ended).await;
        tokio::time::pause();
        drop(says);
        timeout(REPORT_AGAIN / 2, telling).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_registration_goes_out_until_the_daemon_takes_or_refuses_it() {
        let (socket, says, telling) = wrapper();
        let listener = socket.listen(8).unwrap();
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
