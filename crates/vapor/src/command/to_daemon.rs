// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a running session tells the daemon. It all goes out from one task, in the order it
//! happened, so a slow or absent daemon never holds up terminal output, and a registration
//! after an account switch arrives after the switch.

use std::sync::{Arc, Mutex, mpsc::SyncSender};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{Instant, timeout_at};
use vapor_proto::home::Sight;
use vapor_proto::{AdoptSessionRequest, LimitProgress, PoolEvent, dispatch::Attachment};
use vapor_providers::mission_receipts;
use vapor_providers::session_options::WithOptions;

use super::{InputPoll, START_PAUSE, START_WAIT};
use crate::client::{Sent, VaporClient};

/// Registrations back off from one second to the same interval as reports.
const AGAIN: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });
const REPORT_AGAIN: Duration = Duration::from_secs(3);

pub(super) enum ToDaemon {
    Event(
        Box<PoolEvent>,
        Option<SyncSender<()>>,
        Option<LimitProgress>,
    ),
    End(Exit),
    /// Which session this process runs.
    Register(Registration),
    /// The daemon no longer knows this wrapper.
    Restart,
    /// What became of the inbox message with this id.
    InboxSettled(String, &'static str),
    /// What the client's terminal shows of its work.
    Sight(Sight),
    /// Review items bound to the local wrapper that saw the answer.
    Followups(vapor_proto::SessionId, vapor_proto::work::Answer),
    Finished(vapor_proto::SessionId, vapor_proto::work::Finish),
}

impl ToDaemon {
    pub(super) fn finished(
        id: vapor_proto::SessionId,
        answer: vapor_proto::work::Completion,
    ) -> Self {
        use sha2::{Digest, Sha256};
        let observed_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        Self::Finished(
            id,
            vapor_proto::work::Finish {
                asked: Sha256::digest(answer.request.trim().as_bytes()).into(),
                digest: Sha256::digest(answer.reply.trim().as_bytes()).into(),
                observed_ms,
                reviewed: answer.reviewed,
            },
        )
    }

    pub(super) fn event(event: PoolEvent) -> Self {
        Self::report(event, None)
    }

    pub(super) fn report(event: PoolEvent, progress: Option<LimitProgress>) -> Self {
        if matches!(event, PoolEvent::SessionEnded { .. }) {
            Self::End(Exit {
                event: Box::new(event),
                progress,
                home: vapor_os::paths::local_client_home(),
            })
        } else {
            Self::Event(Box::new(event), None, progress)
        }
    }
}

/// Keep the fallback with the queued message. Shutdown can cancel the
/// sender before it even reaches this report, or while it awaits a reply.
pub(super) struct Exit {
    progress: Option<LimitProgress>,
    event: Box<PoolEvent>,
    home: Option<std::path::PathBuf>,
}

impl Drop for Exit {
    fn drop(&mut self) {
        if let Some(home) = &self.home
            && let PoolEvent::SessionEnded {
                session_id,
                exit_code,
                ..
            } = &*self.event
        {
            let _ = mission_receipts::record_exit(home, session_id, std::process::id(), *exit_code);
        }
    }
}

/// Give the local daemon one short chance to confirm the exit. Cancel a
/// stalled send and release its pending messages before the wrapper exits.
pub(super) async fn finish(mut sender: tokio::task::JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_millis(250), &mut sender)
        .await
        .is_err()
    {
        sender.abort();
        let _ = sender.await;
    }
}

pub(super) enum Registration {
    /// The dispatched task with this id.
    Attach(String, WithOptions<Attachment>),
    /// A session that a person started by hand.
    Adopt(WithOptions<AdoptSessionRequest>),
}

/// Confirm the wrapper and its conversation together. If the daemon goes
/// away after this reply, recovery must resume without repeating a prompt.
/// The daemon may have accepted the first request and lost only the reply.
pub(super) async fn confirm_attachment(
    client: &VaporClient,
    id: &str,
    mut request: vapor_proto::AttachTaskRequest,
    native: &str,
) -> Result<(), String> {
    request.native_session_id = Some(native.to_owned());
    let confirm = async {
        loop {
            match client.attach_task(id, &request).await {
                Ok(_) => return Ok(()),
                Err(no) if no.later => tokio::time::sleep(START_PAUSE).await,
                Err(no) => return Err(String::from(no)),
            }
        }
    };
    tokio::time::timeout(START_WAIT, confirm)
        .await
        .map_err(|_| {
            format!(
                "Vapor didn't confirm the session within {} seconds.",
                START_WAIT.as_secs()
            )
        })?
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
    progress: Option<LimitProgress>,
    event: Box<PoolEvent>,
    id: Option<String>,
    retry: Option<Instant>,
}

impl Report {
    async fn send(&mut self, client: &VaporClient) {
        self.retry = match client
            .report_progress(&self.event, &mut self.id, self.progress.as_ref())
            .await
        {
            Ok(Sent::Accepted | Sent::Unsupported) => None,
            _ => Some(Instant::now() + REPORT_AGAIN),
        };
    }

    async fn update(
        slot: &mut Option<Self>,
        event: Box<PoolEvent>,
        client: &VaporClient,
        defer: bool,
        progress: Option<LimitProgress>,
    ) {
        // During an outage keep the deadline and replace just the value.
        let retry = slot.as_ref().and_then(|last| last.retry);
        // An answer is still owed if activity changes during a daemon restart.
        let progress = progress.or_else(|| {
            slot.as_mut()
                .filter(|r| r.retry.is_some())
                .and_then(|r| r.progress.take())
        });
        let report = slot.insert(Self {
            progress,
            event,
            id: None,
            retry,
        });
        if defer {
            // Send as soon as the registration or previous approval is settled.
            report.retry = Some(Instant::now());
        } else if retry.is_none() {
            report.send(client).await;
        }
    }
}

/// Unlike a sight, one answer cannot replace another. Hold a bounded queue
/// across registration delays. The daemon deduplicates after a lost reply.
#[derive(Default)]
struct Answers {
    pending: std::collections::VecDeque<vapor_proto::work::Answer>,
    retry: Option<Instant>,
}

impl Answers {
    fn push(&mut self, mut answer: vapor_proto::work::Answer) {
        use vapor_search::history::scrub;
        for item in &mut answer.items {
            item.action = scrub(&item.action);
            item.wait = item.wait.as_deref().map(scrub);
        }
        if self.pending.len() < 12
            && vapor_core::obligations::valid(&answer)
            && !self.pending.contains(&answer)
        {
            self.pending.push_back(answer);
            self.retry.get_or_insert_with(Instant::now);
        }
    }

    fn sent(&mut self, accepted: bool) {
        if accepted {
            self.pending.pop_front();
        }
        self.retry = (!self.pending.is_empty()).then(|| {
            if accepted {
                Instant::now()
            } else {
                Instant::now() + REPORT_AGAIN
            }
        });
    }

    async fn send(&mut self, client: &VaporClient, session: &str) {
        if let Some(answer) = self.pending.front() {
            self.sent(client.tell_followups(session, answer).await);
        }
    }
}

/// The daemon keeps the last sight and nothing else, so only the newest one matters, and a daemon
/// that started anew has none.
#[derive(Default)]
struct Seen {
    sight: Sight,
    retry: Option<Instant>,
}

impl Seen {
    async fn send(&mut self, client: &VaporClient, session: &str) {
        let sent = client.tell_sight(session, &self.sight).await;
        self.retry = sent.is_err().then(|| Instant::now() + REPORT_AGAIN);
    }

    fn is_empty(&self) -> bool {
        self.sight == Sight::default()
    }
}

/// The client closes one request before opening another. The daemon tracks
/// them by ID, so a new request cannot close the one it already knows about.
#[derive(Default)]
struct Approvals {
    closing: Option<Report>,
    current: Option<Report>,
}

impl Approvals {
    fn next(&mut self) -> Option<&mut Report> {
        if self.closing.as_ref().is_some_and(|r| r.retry.is_none()) {
            self.closing = None;
        }
        // While a close waits, only the latest update behind it matters.
        // The daemon hasn't seen any of the intervening requests.
        if self.closing.is_none()
            && let Some(report) = &self.current
            && matches!(&*report.event, PoolEvent::ApprovalUpdated(r) if r.state.is_final())
        {
            self.closing = self.current.take().filter(|r| r.retry.is_some());
        }
        self.closing.as_mut().or(self.current.as_mut())
    }
}

/// An idle OpenCode or legacy session has no enrolled approval watch to
/// notice a restart. Check one local entry without opening it or sending
/// traffic. A fast restart can replace it between two checks.
#[derive(PartialEq)]
struct DaemonStart {
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
}

fn daemon_start(client: &VaporClient) -> Option<DaemonStart> {
    let entry = std::fs::symlink_metadata(client.daemon_marker()?).ok()?;
    if entry.is_symlink() {
        return None;
    }
    Some(DaemonStart {
        modified: entry.modified().ok()?,
        #[cfg(unix)]
        inode: std::os::unix::fs::MetadataExt::ino(&entry),
    })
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
    let mut approvals = Approvals::default();
    let mut seen = Seen::default();
    let mut answers = Answers::default();
    let mut start = daemon_start(&client);
    let mut check = tokio::time::interval_at(Instant::now() + REPORT_AGAIN, REPORT_AGAIN);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        // Answers go first. After a restart, a hook that waited is about to get its review.
        let due = [approvals.next(), activity.as_mut(), title.as_mut()]
            .into_iter()
            .flatten()
            .filter_map(|report| Some((report.retry?, report)))
            .min_by_key(|(at, _)| *at);
        let registering = binding.as_ref().and_then(|b| b.retry);
        let reporting = due
            .as_ref()
            .map(|r| r.0)
            .into_iter()
            .chain(seen.retry)
            .chain(answers.retry);
        let next = registering.or_else(|| reporting.min());
        let receive = async {
            loop {
                tokio::select! {
                    biased;
                    // Apply queued changes, including a move or exit, before restoring state.
                    message = messages.recv() => break message,
                    _ = client.daemon_restarted().notified() => {
                        start = daemon_start(&client);
                        break Some(ToDaemon::Restart);
                    },
                    _ = check.tick(), if client.daemon_marker().is_some() => {
                        // An absent entry alone doesn't mean a new daemon is ready.
                        if let Some(now) = daemon_start(&client)
                            && start.as_ref() != Some(&now)
                        {
                            start = Some(now);
                            break Some(ToDaemon::Restart);
                        }
                    }
                }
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
                    } else if seen.retry == next {
                        seen.send(&client, &session).await;
                    } else if answers.retry == next {
                        answers.send(&client, &session).await;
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
                for report in [
                    &mut activity,
                    &mut title,
                    &mut approvals.closing,
                    &mut approvals.current,
                ]
                .into_iter()
                .flatten()
                {
                    // The persistent log can remember an ID even if the session
                    // table lost that change. This is a fresh report of current state.
                    report.id = None;
                    report.retry = Some(now);
                }
                seen.retry = (!seen.is_empty()).then_some(now);
                answers.retry = (!answers.pending.is_empty()).then_some(now);
            }
            Some(ToDaemon::Finished(source, finish)) => {
                if source.0 == session
                    && answers.pending.is_empty()
                    && registering.is_none()
                    && binding.is_some()
                {
                    client.tell_finished(&session, &finish).await;
                }
            }
            Some(ToDaemon::Followups(source, answer)) => {
                if source.0 == session {
                    let ready = answers.pending.is_empty() && registering.is_none();
                    answers.push(answer);
                    if ready {
                        answers.send(&client, &session).await;
                    }
                }
            }
            Some(ToDaemon::End(mut end)) => {
                answers.send(&client, &session).await;
                answers = Answers::default();
                if end.progress.is_none()
                    && let Some(last) = &mut activity
                {
                    end.progress = last.progress.take();
                }
                activity = None;
                title = None;
                binding = None;
                approvals = Approvals::default();
                let seen = std::mem::take(&mut seen);
                if matches!(
                    client
                        .report_progress(&end.event, &mut None, end.progress.as_ref())
                        .await,
                    Ok(Sent::Accepted)
                ) {
                    end.home = None;
                }
                if !seen.is_empty() {
                    // Nobody would take it back later.
                    let _ = client.tell_sight(&session, &Sight::default()).await;
                }
            }
            Some(ToDaemon::Event(event, settled, progress)) => {
                match *event {
                    PoolEvent::SessionStatus { .. } => {
                        Report::update(
                            &mut activity,
                            event,
                            &client,
                            registering.is_some(),
                            progress,
                        )
                        .await;
                    }
                    PoolEvent::SessionTitle { .. } => {
                        Report::update(&mut title, event, &client, registering.is_some(), None)
                            .await;
                    }
                    PoolEvent::ApprovalUpdated(_) => {
                        let defer = registering.is_some() || approvals.closing.is_some();
                        Report::update(&mut approvals.current, event, &client, defer, None).await;
                    }
                    _ => {
                        // A move retires pending state of the previous client.
                        if matches!(*event, PoolEvent::HandoffCommitted(_)) {
                            activity = None;
                            title = None;
                            binding = None;
                            approvals.current = None;
                        }
                        let _ = client.emit_progress(&event, progress.as_ref()).await;
                    }
                }
                if let Some(settled) = settled {
                    let _ = settled.send(());
                }
            }
            Some(ToDaemon::Sight(sight)) => {
                seen.sight = sight;
                if registering.is_some() {
                    // The daemon can only place it once it knows this wrapper.
                    seen.retry = Some(Instant::now());
                } else {
                    seen.send(&client, &session).await;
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
        AccountId, ApprovalActionKind, ApprovalRecord, ApprovalState, AttentionKind, ProviderKind,
        SessionActivity, SessionId, TaskAttention,
    };

    #[test]
    fn private_values_stay_out_of_the_queue_without_losing_other_items() {
        let answer = vapor_core::obligations::extract(
            "Finish",
            "Next steps:\n- Check https://example.test/preview\n- Publish the guide.",
        )
        .unwrap();
        let mut answers = Answers::default();
        answers.push(answer);
        let report = answers.pending.front().unwrap();
        assert_eq!(report.items.len(), 2);
        assert!(!report.items[0].action.contains("example.test"));
        assert_eq!(report.items[1].action, "Publish the guide.");
    }

    #[test]
    fn a_retry_preserves_independent_followups_in_order() {
        let one = vapor_core::obligations::extract("Finish", "Next step: publish docs").unwrap();
        let two = vapor_core::obligations::extract("Finish", "Next step: check links").unwrap();
        let mut answers = Answers::default();
        answers.push(one.clone());
        answers.push(one.clone());
        answers.push(two.clone());
        answers.sent(false);
        assert_eq!(answers.pending.front(), Some(&one));
        assert!(answers.retry.is_some());
        answers.sent(true);
        assert_eq!(answers.pending.front(), Some(&two));
        assert!(answers.retry.is_some());
        answers.sent(true);
        assert_eq!(answers.retry, None);
    }

    async fn connection(listener: &TcpListener) -> tokio::net::TcpStream {
        let asked = timeout(Duration::from_secs(10), listener.accept()).await;
        asked.unwrap().unwrap().0
    }

    async fn answer(listener: &TcpListener, path: &str, status: u16) -> serde_json::Value {
        reply(connection(listener).await, path, status).await
    }

    async fn reply(
        socket: impl crate::http1::Stream,
        path: &str,
        status: u16,
    ) -> serde_json::Value {
        let mut stream = BufReader::new(socket);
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
        let result = if status == 200
            && matches!(
                path,
                "POST /v1/sessions/adopt " | "POST /v1/tasks/task/attach "
            ) {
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

    fn approval(n: u64, state: ApprovalState) -> PoolEvent {
        PoolEvent::ApprovalUpdated(ApprovalRecord {
            approval_id: format!("s/{n}"),
            session_id: SessionId("s".into()),
            provider: ProviderKind::Claude,
            account_id: AccountId("claude:work".into()),
            kind: ApprovalActionKind::Command,
            summary: "make test".into(),
            client_reason: None,
            cwd: "/w".into(),
            state,
            judge: None,
            rationale: None,
            withdrawn_on: None,
            requested_at_secs: n,
            decided_at_secs: state.is_final().then_some(n + 1),
        })
    }

    // Wait until the sender has handled a message, including any first attempt.
    async fn offer(says: &UnboundedSender<ToDaemon>, event: PoolEvent) {
        let (sent, received) = std::sync::mpsc::sync_channel(1);
        assert!(
            says.send(ToDaemon::Event(Box::new(event), Some(sent), None))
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

    fn wrapper() -> (
        TcpListener,
        UnboundedSender<ToDaemon>,
        JoinHandle<()>,
        VaporClient,
    ) {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(8).unwrap();
        let daemon = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&daemon, None).unwrap();
        let (says, messages) = tokio::sync::mpsc::unbounded_channel();
        let telling = tokio::spawn(tell(client.clone(), "s".into(), messages, Arc::default()));
        (listener, says, telling, client)
    }

    // On macOS a connection before listen() can time out, suppressing the next
    // /v2/meta probe. Drop each connection immediately during the outage.
    async fn while_daemon_is_away(listener: &TcpListener, work: impl Future<Output = ()>) {
        tokio::pin!(work);
        loop {
            tokio::select! {
                () = &mut work => break,
                socket = connection(listener) => drop(socket),
            }
        }
    }

    #[tokio::test]
    async fn a_turn_that_ends_while_the_daemon_is_away_reports_idle_on_return() {
        let (listener, says, telling, _) = wrapper();
        let idle = activity(SessionActivity::Idle);
        let title = |text: &str| PoolEvent::SessionTitle {
            session_id: SessionId("s".into()),
            title: text.into(),
        };
        while_daemon_is_away(&listener, async {
            offer(&says, idle.clone()).await;
            offer(&says, title("First")).await;
            offer(&says, title("Last")).await;
        })
        .await;
        advance_retry().await;
        answer(&listener, "GET /v2/meta ", 404).await;
        assert_eq!(reported(&listener, 204).await, idle);
        assert_eq!(reported(&listener, 204).await, title("Last"));
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_newer_status_replaces_a_failed_one_and_keeps_the_question() {
        let (listener, says, telling, _) = wrapper();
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
    async fn an_open_approval_survives_an_outage_and_a_restart() {
        let (listener, says, telling, client) = wrapper();
        let waiting = approval(1, ApprovalState::Escalated);
        while_daemon_is_away(&listener, async {
            offer(&says, approval(1, ApprovalState::Reviewing)).await;
            offer(&says, waiting.clone()).await;
        })
        .await;
        advance_retry().await;
        answer(&listener, "GET /v2/meta ", 404).await;
        assert_eq!(reported(&listener, 204).await, waiting);
        client.daemon_restarted().notify_one();
        assert_eq!(reported(&listener, 204).await, waiting);
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn an_answer_given_during_an_outage_arrives_first_after_a_restart() {
        let (listener, says, telling, client) = wrapper();
        let (idle, answered) = (
            activity(SessionActivity::Idle),
            approval(1, ApprovalState::Answered),
        );
        let began = Instant::now();
        while_daemon_is_away(&listener, async {
            offer(&says, approval(1, ApprovalState::Escalated)).await;
            offer(&says, answered.clone()).await;
            offer(&says, idle.clone()).await;
        })
        .await;
        client.daemon_restarted().notify_one();
        answer(&listener, "GET /v2/meta ", 404).await;
        assert_eq!(reported(&listener, 204).await, answered);
        assert!(began.elapsed() < REPORT_AGAIN, "it waited for the next try");
        assert_eq!(reported(&listener, 204).await, idle);
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_answer_closes_the_old_approval_before_the_next_one_arrives() {
        let (listener, says, telling, _) = wrapper();
        let first = approval(1, ApprovalState::Escalated);
        tokio::join!(offer(&says, first.clone()), async {
            answer(&listener, "GET /v2/meta ", 404).await;
            assert_eq!(reported(&listener, 204).await, first);
        });
        let answered = approval(1, ApprovalState::Answered);
        tokio::join!(offer(&says, answered.clone()), async {
            assert_eq!(reported(&listener, 503).await, answered);
        });
        offer(&says, approval(2, ApprovalState::Reviewing)).await;
        let waiting = approval(2, ApprovalState::Escalated);
        offer(&says, waiting.clone()).await;
        advance_retry().await;
        assert_eq!(reported(&listener, 204).await, answered);
        assert_eq!(reported(&listener, 204).await, waiting);
        drop(says);
        telling.await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_idle_wrapper_without_an_approval_watch_notices_a_replaced_socket() {
        use tokio::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon");
        let first = UnixListener::bind(&path).unwrap();
        let client = VaporClient::new(&format!("unix://{}", path.display()), None).unwrap();
        let (says, messages) = tokio::sync::mpsc::unbounded_channel();
        let telling = tokio::spawn(tell(client, "s".into(), messages, Arc::default()));
        let idle = activity(SessionActivity::Idle);
        let answer = async |listener: &UnixListener, path: &str, status: u16| {
            let asked = timeout(Duration::from_secs(10), listener.accept()).await;
            reply(asked.unwrap().unwrap().0, path, status).await
        };
        let emit = "POST /v1/events/emit ";
        let (_, original) = tokio::join!(offer(&says, idle), async {
            answer(&first, "GET /v2/meta ", 404).await;
            answer(&first, emit, 204).await
        });
        // Both starts can fall within one timer tick. No report or watch fails.
        std::fs::rename(&path, dir.path().join("old")).unwrap();
        let second = UnixListener::bind(&path).unwrap();
        advance_retry().await;
        assert_eq!(answer(&second, emit, 204).await, original);
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn a_restart_gets_the_latest_registration_then_the_acknowledged_activity_and_title() {
        let (listener, says, telling, client) = wrapper();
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

    fn ended(home: &std::path::Path) -> ToDaemon {
        let event = PoolEvent::SessionEnded {
            session_id: SessionId("s".into()),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 10,
        };
        let ToDaemon::End(mut end) = ToDaemon::event(event) else {
            panic!("expected the final report");
        };
        end.home = Some(home.to_owned());
        ToDaemon::End(end)
    }

    fn saved(home: &std::path::Path) -> Option<i32> {
        mission_receipts::exit_code(home, &SessionId("s".into()), std::process::id())
    }

    #[tokio::test]
    async fn a_pending_status_does_not_keep_the_wrapper_alive() {
        let home = tempfile::tempdir().unwrap();
        let (listener, says, telling, _) = wrapper();
        while_daemon_is_away(&listener, async {
            offer(&says, activity(SessionActivity::Working)).await;
            assert!(says.send(ended(home.path())).is_ok());
            drop(says);
            timeout(REPORT_AGAIN / 2, telling).await.unwrap().unwrap();
        })
        .await;
        assert_eq!(saved(home.path()), Some(0));
    }

    #[tokio::test]
    async fn an_acknowledged_exit_needs_no_local_receipt() {
        let home = tempfile::tempdir().unwrap();
        let (listener, says, telling, _) = wrapper();
        assert!(says.send(ended(home.path())).is_ok());
        drop(says);
        answer(&listener, "GET /v2/meta ", 404).await;
        assert!(matches!(
            reported(&listener, 204).await,
            PoolEvent::SessionEnded { .. }
        ));
        telling.await.unwrap();
        assert_eq!(saved(home.path()), None);
    }

    #[tokio::test]
    async fn the_newest_sight_reaches_the_daemon_and_the_one_after_it() {
        let home = tempfile::tempdir().unwrap();
        let (listener, says, telling, client) = wrapper();
        let sight = async |status| {
            let body = answer(&listener, "PUT /v1/sessions/s/sight ", status).await;
            serde_json::from_value::<Sight>(body).unwrap()
        };
        let sees = |beside, runs: Option<&str>| Sight {
            beside,
            runs: runs.map(str::to_owned),
        };
        let last = sees(9, None);
        for (seen, status) in [
            (sees(3, Some("cargo test")), 204),
            (sees(12, Some("git push")), 503),
            (last.clone(), 503),
        ] {
            assert!(says.send(ToDaemon::Sight(seen.clone())).is_ok());
            assert_eq!(sight(status).await, seen);
        }
        // The sender takes this after it has heard that the last one didn't arrive.
        let idle = activity(SessionActivity::Idle);
        tokio::join!(offer(&says, idle.clone()), async {
            answer(&listener, "GET /v2/meta ", 404).await;
            assert_eq!(reported(&listener, 204).await, idle);
        });
        advance_retry().await;
        assert_eq!(sight(204).await, last);
        client.daemon_restarted().notify_one();
        assert_eq!(sight(204).await, last);
        assert_eq!(reported(&listener, 204).await, idle);

        // It ends with the wrapper, and nobody else takes the sight back.
        assert!(says.send(ended(home.path())).is_ok());
        drop(says);
        let end = reported(&listener, 204).await;
        assert!(matches!(end, PoolEvent::SessionEnded { .. }));
        assert_eq!(sight(204).await, Sight::default());
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn an_older_daemon_hears_a_sight_once() {
        let (listener, says, telling, _) = wrapper();
        let sight = Sight {
            beside: 3,
            runs: None,
        };
        assert!(says.send(ToDaemon::Sight(sight)).is_ok());
        answer(&listener, "PUT /v1/sessions/s/sight ", 404).await;
        let idle = activity(SessionActivity::Idle);
        advance_retry().await;
        tokio::join!(offer(&says, idle.clone()), async {
            answer(&listener, "GET /v2/meta ", 404).await;
            assert_eq!(reported(&listener, 204).await, idle);
        });
        drop(says);
        telling.await.unwrap();
    }

    #[tokio::test]
    async fn an_exit_queued_behind_a_stalled_report_survives_shutdown() {
        let home = tempfile::tempdir().unwrap();
        let (listener, says, telling, _) = wrapper();
        assert!(
            says.send(ToDaemon::event(activity(SessionActivity::Idle)))
                .is_ok()
        );
        let _stalled = connection(&listener).await;
        assert!(says.send(ended(home.path())).is_ok());
        drop(says);
        tokio::time::pause();
        timeout(REPORT_AGAIN / 2, finish(telling)).await.unwrap();
        assert_eq!(saved(home.path()), Some(0));
    }

    #[tokio::test]
    async fn a_resume_retries_the_same_registration_until_confirmed_or_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let daemon = format!("http://{}", listener.local_addr().unwrap());
        let client = VaporClient::new(&daemon, None).unwrap();
        let request = vapor_proto::AttachTaskRequest {
            pid: 11,
            host_id: None,
            session_id: SessionId("s".into()),
            account_id: AccountId("claude:a".into()),
            rex_block: Some("pane".into()),
            native_session_id: None,
        };
        let path = "POST /v1/tasks/task/attach ";
        let register = || confirm_attachment(&client, "task", request.clone(), "conversation");
        let (result, ()) = tokio::join!(register(), async {
            drop(connection(&listener).await);
            let first = answer(&listener, path, 503).await;
            assert_eq!(first["native_session_id"], "conversation");
            assert_eq!(answer(&listener, path, 409).await, first);
            assert_eq!(answer(&listener, path, 200).await, first);
        });
        result.unwrap();
        let (result, _) = tokio::join!(register(), answer(&listener, path, 403));
        assert!(result.unwrap_err().contains("403"));

        // The deadline includes the time spent waiting for an answer.
        let (result, ()) = tokio::join!(register(), async {
            let _stalled = connection(&listener).await;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(30)).await;
        });
        assert!(result.unwrap_err().contains("30 seconds"));
    }

    #[tokio::test]
    async fn a_registration_goes_out_until_the_daemon_takes_or_refuses_it() {
        let (listener, says, telling, _) = wrapper();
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
