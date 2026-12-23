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
    /// The daemon no longer knows this wrapper.
    Restart,
    /// What became of the inbox message with this id.
    InboxSettled(String, &'static str),
}

pub(super) enum Registration {
    /// The dispatched task with this id.
    Attach(String, WithOptions<Attachment>),
    /// A session that a person started by hand.
    Adopt(WithOptions<AdoptSessionRequest>),
}

/// Keep the latest registration after success too. The next daemon may
/// have an older login or conversation, or no record of the session.
struct Binding {
    registration: Registration,
    retry: Option<Instant>,
    pause: Duration,
}

async fn register(
    client: &VaporClient,
    registration: Registration,
    pause: Duration,
) -> Option<Binding> {
    let result = match &registration {
        Registration::Attach(id, request) => client.attach_launch(id, request).await,
        Registration::Adopt(request) => client.adopt_with_options(request).await,
    };
    let retry = match result {
        Ok(_) => None,
        Err(refused) if refused.later => Some(Instant::now() + pause),
        Err(refused) => {
            if let Registration::Attach(id, _) = registration {
                // The terminal is in raw mode: a bare newline would stair-step.
                eprint!("vapor: warning: failed to attach session `{id}`: {refused}\r\n");
            }
            return None;
        }
    };
    Some(Binding {
        registration,
        retry,
        pause: (pause * 2).min(REPORT_AGAIN),
    })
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
    let mut binding: Option<Binding> = None;
    let mut activity: Option<Report> = None;
    let mut title: Option<Report> = None;
    loop {
        let due = [&mut activity, &mut title]
            .into_iter()
            .flatten()
            .filter_map(|report| Some((report.retry?, report)))
            .min_by_key(|(at, _)| *at);
        let registering = binding.as_ref().and_then(|b| b.retry);
        let next = registering.or_else(|| due.as_ref().map(|r| r.0));
        let receive = async {
            tokio::select! {
                biased;
                // Apply queued changes, including a move or exit, before restoring state.
                message = messages.recv() => message,
                _ = client.daemon_restarted().notified() => Some(ToDaemon::Restart),
            }
        };
        let message = match next {
            None => receive.await,
            Some(at) => match timeout_at(at, receive).await {
                Ok(message) => message,
                Err(_) => {
                    if registering.is_some()
                        && let Some(waits) = binding.take()
                    {
                        binding = register(&client, waits.registration, waits.pause).await;
                    } else if let Some((_, report)) = due {
                        report.send(&client).await;
                    }
                    continue;
                }
            },
        };
        match message {
            None => return,
            Some(ToDaemon::Register(newer)) => binding = register(&client, newer, AGAIN).await,
            Some(ToDaemon::Restart) => {
                if let Some(last) = binding.take() {
                    binding = register(&client, last.registration, AGAIN).await;
                }
                let now = Instant::now();
                for report in [&mut activity, &mut title].into_iter().flatten() {
                    // The persistent log can remember an ID even if the session
                    // table lost that change. This is a fresh report of current state.
                    report.id = None;
                    report.retry = Some(now);
                }
            }
            Some(ToDaemon::Event(event, settled)) => {
                match *event {
                    PoolEvent::SessionStatus { .. } => {
                        Report::update(&mut activity, event, &client, registering.is_some()).await;
                    }
                    PoolEvent::SessionTitle { .. } => {
                        Report::update(&mut title, event, &client, registering.is_some()).await;
                    }
                    _ => {
                        // A move or exit retires any pending state of the previous client.
                        if matches!(
                            *event,
                            PoolEvent::SessionEnded { .. } | PoolEvent::HandoffCommitted(_)
                        ) {
                            activity = None;
                            title = None;
                            binding = None;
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
        let result = if status == 200 && path == "POST /v1/sessions/adopt " {
            serde_json::json!({"id":"task","prompt":"","title":"Session","provider":"claude",
                "cwd":"/w","project":"w","rex_session":"r","state":"working","headline":"",
                "created_at_secs":1,"updated_at_secs":2})
            .to_string()
        } else {
            String::new()
        };
        let reply = format!(
            "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",
            result.len()
        );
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
    fn wrapper() -> (
        TcpSocket,
        UnboundedSender<ToDaemon>,
        JoinHandle<()>,
        VaporClient,
    ) {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let daemon = format!("http://{}", socket.local_addr().unwrap());
        let client = VaporClient::new(&daemon, None).unwrap();
        let (says, messages) = tokio::sync::mpsc::unbounded_channel();
        let telling = tokio::spawn(tell(client.clone(), "s".into(), messages, Arc::default()));
        (socket, says, telling, client)
    }

    #[tokio::test]
    async fn a_turn_that_ends_while_the_daemon_is_away_reports_idle_on_return() {
        let (socket, says, telling, _) = wrapper();
        let idle = activity(SessionActivity::Idle);
        offer(&says, idle.clone()).await;
        let title = |text: &str| PoolEvent::SessionTitle {
            session_id: SessionId("s".into()),
            title: text.into(),
        };
        offer(&says, title("First")).await;
        offer(&says, title("Last")).await;
        let listener = socket.listen(8).unwrap();
        advance_retry().await;
        answer(&listener, "GET /v2/meta ", 404).await;
        assert_eq!(reported(&listener, 204).await, idle);
        assert_eq!(reported(&listener, 204).await, title("Last"));
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_newer_status_replaces_a_failed_one_and_keeps_the_question() {
        let (socket, says, telling, _) = wrapper();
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
    async fn a_restart_gets_the_latest_registration_then_the_acknowledged_activity_and_title() {
        let (socket, says, telling, client) = wrapper();
        let listener = socket.listen(8).unwrap();
        let path = "POST /v1/sessions/adopt ";
        for (account, native) in [("claude:a", "first"), ("claude:b", "second")] {
            let request = serde_json::json!({"pid": 11, "session_id": "s", "cwd": "/w",
                "account_id": account, "provider": "claude", "native_session_id": native});
            let registration = Registration::Adopt(serde_json::from_value(request).unwrap());
            assert!(says.send(ToDaemon::Register(registration)).is_ok());
            assert_eq!(
                answer(&listener, path, 200).await["native_session_id"],
                native
            );
        }
        let idle = activity(SessionActivity::Idle);
        let title = PoolEvent::SessionTitle {
            session_id: SessionId("s".into()),
            title: "Review tests".into(),
        };
        tokio::join!(offer(&says, idle.clone()), async {
            answer(&listener, "GET /v2/meta ", 404).await;
            assert_eq!(reported(&listener, 204).await, idle);
        });
        tokio::join!(offer(&says, title.clone()), async {
            assert_eq!(reported(&listener, 204).await, title);
        });

        // The watch notices the restart. The client is idle and says nothing more.
        client.daemon_restarted().notify_one();
        let registration = answer(&listener, path, 503).await;
        assert_eq!(registration["account_id"], "claude:b");
        assert_eq!(registration["native_session_id"], "second");
        assert_eq!(answer(&listener, path, 200).await, registration);
        assert_eq!(reported(&listener, 204).await, idle);
        assert_eq!(reported(&listener, 204).await, title);
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_pending_status_does_not_keep_the_wrapper_alive() {
        let (_socket, says, telling, _) = wrapper();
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
        let (socket, says, telling, _) = wrapper();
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
