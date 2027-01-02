// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Brings what one session asks from the daemon to the rows below its client, and the person's
//! answers back.

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth};
use crate::below::{Rows, Told};
use std::time::Duration;
use tokio::time::{Instant, sleep, sleep_until};
use vapor_proto::below::{ACT, Act, Asks, DETAILS, HOLD_SECS, Pane, PaneRead, READ, Read};
use vapor_proto::home::{FORMAT, HomeReply, Refusal};

/// After this long without the daemon, retire questions and stale session details.
const GONE: Duration = Duration::from_secs(20);
const AGAIN: Duration = Duration::from_secs(1);
const LOST: &str = "Vapor didn't reply. Your answer may be lost.";

/// Why there is no reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum No {
    /// The daemon is away or asks for a retry.
    Yet,
    /// The wrapper lacks a credential or the daemon refused it.
    Unbound,
    /// It is there, but can't read its store.
    Stuck,
    /// It has nothing for this wrapper, or it is another version of Vapor.
    Ever,
}

type Reply = Result<Vec<u8>, No>;

/// What answers the link. In a test, that is the test.
trait Daemon: Sync {
    fn post(&self, path: &'static str, body: Vec<u8>) -> impl Future<Output = Reply> + Send;
}

impl VaporClient {
    /// OpenCode has its own approval channel. It has no subscription
    /// settings poll to hint at new questions, so check while the pane
    /// has room. The broker drops this future when the client exits.
    pub(crate) async fn watch_opencode_pane(&self, session: String, rows: Option<Rows>) {
        let (Some(endpoint), Some(rows)) = (self.session_access_endpoint(), rows) else {
            return;
        };
        let mut random = [0_u8; 16];
        if vapor_os::secrets::fill_random(&mut random).is_err() {
            return;
        }
        let instance = random.iter().map(|byte| format!("{byte:02x}")).collect();
        tokio::join!(
            opencode_hints(&rows),
            watch(
                self.clone(),
                endpoint.clone(),
                session,
                instance,
                rows.clone()
            )
        );
    }
}

async fn opencode_hints(rows: &Rows) {
    let mut told = rows.told();
    while told.wait_for(|t| t.questions_fit).await.is_ok() {
        sleep(Duration::from_secs(3)).await;
        let check = {
            let state = told.borrow();
            state.questions_fit && state.shows.is_empty()
        };
        if check {
            rows.hint();
        }
    }
}

pub(super) async fn watch(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    session: String,
    instance: String,
    rows: Rows,
) {
    let wrapper = Wrapper {
        session: &session,
        instance: &instance,
    };
    let daemon = Vapord {
        client: &client,
        endpoint: &endpoint,
        session: &session,
    };
    let details = async {
        if crate::rex::is_inside_rex() && crate::host_tty::stdio_is_interactive() {
            wrapper.details(&rows, &daemon).await;
        }
    };
    tokio::join!(
        wrapper.read(&rows, &daemon),
        wrapper.act(&rows, &daemon),
        details
    );
}

/// The wrapper that asks.
#[derive(Clone, Copy)]
struct Wrapper<'a> {
    session: &'a str,
    instance: &'a str,
}

impl Wrapper<'_> {
    /// A separate wait, even when the queue is empty. A resize that
    /// hides the reader cancels the request. On return, ask for fresh data.
    async fn details(self, rows: &Rows, daemon: &impl Daemon) {
        let mut told = rows.told();
        let mut have = None;
        let mut retry: Option<(Instant, Duration)> = None;
        let mut expires = None;
        loop {
            if told.wait_for(|t| t.details_fit).await.is_err() {
                return;
            }
            let Told {
                expanded,
                log_through,
                ..
            } = *told.borrow();
            let read = json(&PaneRead {
                format: FORMAT,
                session_id: self.session.into(),
                instance: self.instance.into(),
                have,
                expanded,
                log_through,
            });
            let request = async {
                if let Some((at, _)) = retry {
                    sleep_until(at).await;
                }
                daemon.post(DETAILS, read).await
            };
            let reply = tokio::select! {
                biased;
                change = async {
                    told.wait_for(|t| !t.details_fit || t.expanded != expanded || t.log_through != log_through).await.map(|t| t.details_fit)
                } => {
                    if !matches!(change, Ok(true)) {
                        rows.details(None);
                        expires = None;
                    }
                    have = None;
                    continue;
                }
                // Take a ready reply before expiring the old summary.
                reply = request => reply,
                _ = sleep_until(expires.unwrap_or_else(Instant::now)), if expires.is_some() => {
                    rows.details(None);
                    expires = None;
                    continue;
                }
            };
            match reply.and_then(|body| parse::<Pane>(&body)) {
                Ok(pane) => {
                    if have != Some(pane.version) {
                        rows.details(pane.details);
                    }
                    have = Some(pane.version);
                    retry = None;
                    expires = None;
                }
                Err(no) => {
                    // A missed refresh says nothing about the height of the
                    // pane. Ask for a fresh snapshot on the first retry.
                    have = None;
                    let now = Instant::now();
                    if matches!(no, No::Unbound | No::Ever) {
                        rows.details(None);
                        expires = None;
                    } else if retry.is_none() {
                        expires = Some(now + GONE);
                    }
                    let limit = Duration::from_secs(60);
                    let delay = match (no, retry) {
                        (No::Ever, _) => limit,
                        (_, Some((_, last))) => (last * 2).min(limit),
                        (_, None) => AGAIN,
                    };
                    retry = Some((now + delay, delay));
                }
            }
        }
    }

    /// Asks when the daemon has hinted at something. While a question stands, a request is held
    /// there all the time, so the question goes away with its answer.
    async fn read(self, rows: &Rows, daemon: &impl Daemon) {
        let mut told = rows.told();
        let (mut have, mut seen) = (None, None);
        let mut after_field = false;
        // Since when the daemon hasn't replied. It holds a request for a long time while nothing
        // changes, so its last reply says little.
        let mut away: Option<Instant> = None;
        loop {
            let Told { hint, shows, .. } = told.borrow_and_update().clone();
            if have.is_none() && seen == Some(hint) {
                if told.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let read = json(&Read {
                format: FORMAT,
                session_id: self.session.into(),
                instance: self.instance.into(),
                have,
                shows: shows.clone(),
            });
            let reply = tokio::select! {
                biased;
                // The person's own screen has to know at once what stands here.
                _ = told.wait_for(move |told| told.shows != shows) => continue,
                reply = daemon.post(READ, read) => reply,
            };
            seen = Some(hint);
            let reply = reply.and_then(|body| parse::<Asks>(&body));
            away = match reply {
                Err(No::Yet | No::Unbound) => away.or_else(|| Some(Instant::now())),
                _ => None,
            };
            match reply {
                Ok(asks) => {
                    // [queue.person-answers] A form can disappear between
                    // fields. Keep one read open across that gap instead
                    // of waiting for the next hint after the keys move on.
                    have = (!asks.needs.is_empty() || after_field).then_some(asks.version);
                    after_field = asks.needs.iter().any(vapor_proto::below::is_part_of_form);
                    rows.set(asks);
                }
                Err(No::Yet | No::Unbound | No::Stuck)
                    if have.is_some() && away.is_none_or(|since| since.elapsed() < GONE) =>
                {
                    sleep(AGAIN).await;
                }
                Err(_) => {
                    have = None;
                    after_field = false;
                    rows.set(Asks::default());
                }
            }
        }
    }

    /// [queue.answer-once] Brings each answer to the daemon, also while that starts again. It
    /// takes one only while the question is open, so a second try can't give it twice.
    async fn act(self, rows: &Rows, daemon: &impl Daemon) {
        let Some(mut requests) = rows.requests() else {
            return;
        };
        while let Some(request) = requests.recv().await {
            let act = Act {
                format: FORMAT,
                session_id: self.session.into(),
                instance: self.instance.into(),
                request,
            };
            let since = Instant::now();
            let reply = loop {
                let reply = daemon.post(ACT, json(&act)).await;
                match reply.and_then(|body| parse(&body)) {
                    Err(No::Yet | No::Unbound | No::Stuck) if since.elapsed() < GONE => {
                        sleep(AGAIN).await
                    }
                    reply => break reply,
                }
            };
            let lost = |_| HomeReply::Refused {
                why: Refusal::Failed,
                say: LOST.into(),
            };
            rows.reply(&act.request, reply.unwrap_or_else(lost));
        }
    }
}

fn json(body: &impl serde::Serialize) -> Vec<u8> {
    // Neither request has a map whose keys aren't text, or a number that JSON lacks.
    serde_json::to_vec(body).unwrap_or_default()
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, No> {
    serde_json::from_slice(body).map_err(|_| No::Ever)
}

/// The daemon on this computer. Only the wrapper's own credential opens these routes. An agent in
/// the session has another.
struct Vapord<'a> {
    client: &'a VaporClient,
    endpoint: &'a DaemonEndpoint,
    session: &'a str,
}

impl Daemon for Vapord<'_> {
    async fn post(&self, path: &'static str, body: Vec<u8>) -> Reply {
        let reports = &self.client.reports;
        let token = reports.session_approval_token(self.session).await;
        let token = token.ok_or(No::Unbound)?;
        let response = http_request_async_with_auth(
            self.endpoint,
            "POST",
            path,
            Some(&body),
            Some(&token),
            Duration::from_secs(1),
            Duration::from_secs(HOLD_SECS + 5),
        );
        let response = response.await.map_err(|_| No::Yet)?;
        match response.status {
            200 => Ok(response.body),
            503 => Err(No::Stuck),
            // A daemon that has started again knows no wrapper before that wrapper has called it.
            401 | 403 => Err(No::Unbound),
            408 | 429 | 500.. => Err(No::Yet),
            _ => Err(No::Ever),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::below::tests::{PAUSE, asking, question};
    use crate::client::{report::ReportCarry, tests::accept_tcp_bounded};
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::{mpsc, oneshot};
    use tokio::time::timeout;
    use vapor_proto::home::{Given, HomeRequest, Need};

    /// What the link asks, for the test to answer.
    struct Requests(mpsc::UnboundedReceiver<Asked>);

    struct Asked {
        path: &'static str,
        body: Value,
        reply: oneshot::Sender<Reply>,
    }

    impl Asked {
        fn say(self, reply: &impl serde::Serialize) {
            self.reply.send(Ok(super::json(reply))).unwrap();
        }

        fn fail(self, no: No) {
            self.reply.send(Err(no)).unwrap();
        }

        /// The link asks something newer instead.
        async fn dropped(&mut self) {
            let gone = timeout(Duration::from_secs(5), self.reply.closed()).await;
            gone.expect("the link drops this request");
        }
    }

    impl Daemon for mpsc::UnboundedSender<Asked> {
        async fn post(&self, path: &'static str, body: Vec<u8>) -> Reply {
            let (reply, said) = oneshot::channel();
            let body = serde_json::from_slice(&body).unwrap();
            self.send(Asked { path, body, reply }).ok().unwrap();
            said.await.unwrap()
        }
    }

    impl Requests {
        /// The time is virtual, so this waits for nothing real.
        async fn next(&mut self) -> Asked {
            let asked = timeout(Duration::from_secs(5), self.0.recv()).await;
            asked.expect("the link asks").unwrap()
        }

        /// An answer takes the question off the terminal. So two requests come, in any order:
        /// the answer, and the one that is held from here on.
        async fn answer(&mut self, rows: &Rows) -> (Asked, Asked) {
            draw(rows).await;
            let (one, two) = (self.next().await, self.next().await);
            let (answer, held) = if one.path == ACT {
                (one, two)
            } else {
                (two, one)
            };
            assert_eq!((answer.path, held.path), (ACT, READ));
            assert_eq!(held.body["shows"], Value::Null);
            (answer, held)
        }

        async fn hears_nothing(&mut self) {
            let asked = timeout(Duration::from_secs(600), self.0.recv()).await;
            assert!(asked.is_err(), "{:?}", asked.unwrap().map(|a| a.body));
        }
    }

    // [queue.person-answers] At 20 columns a question still fits even
    // though a session reader does not. A later question needs a hint.
    #[tokio::test(start_paused = true)]
    async fn opencode_checks_for_new_questions_in_a_narrow_split() {
        let rows = Rows::default();
        let mut told = rows.told();
        let own = rows.clone();
        let task = tokio::spawn(async move { opencode_hints(&own).await });
        let mut changed = async |n| {
            timeout(Duration::from_secs(5), told.wait_for(|t| t.hint > n))
                .await
                .is_ok()
        };
        assert!(!changed(0).await);
        rows.resize(20, 8);
        assert!(changed(0).await);
        rows.resize(20, 7);
        assert!(!changed(1).await);
        assert!(!told.borrow().details_fit);
        task.abort();
    }

    fn details_link() -> (Rows, Requests, tokio::task::JoinHandle<()>) {
        let rows = Rows::default();
        let (test, asked) = mpsc::unbounded_channel();
        let own = rows.clone();
        let task = tokio::spawn(async move {
            Wrapper {
                session: "own",
                instance: "wrapper",
            }
            .details(&own, &test)
            .await;
        });
        (rows, Requests(asked), task)
    }

    // [sessions.live] A missed update must not resize the client or
    // close the reader while the person is using its keys.
    #[tokio::test(start_paused = true)]
    async fn a_short_interruption_keeps_the_same_session_rows() {
        for cols in [40, 60, 80, 160] {
            let (rows, mut asks, task) = details_link();
            rows.resize(cols, 32);
            let mut data = crate::below::tests::details();
            data.session.state = vapor_proto::home::SessionState::Done;
            data.answered = true;
            data.session.summary = "Finished testing the build.".into();
            let mut pane = Pane {
                version: 42,
                details: Some(data),
            };
            asks.next().await.say(&pane);
            let mut held = asks.next().await;
            for expanded in [false, true] {
                rows.draw();
                if expanded {
                    assert!(rows.sort(b"\x1b[17~", false).is_empty());
                    rows.draw();
                    held.dropped().await;
                    held = asks.next().await;
                }
                let before = rows.latest();
                assert!(!before.lines.is_empty());
                assert_eq!(before.keys, expanded);
                for error in [No::Stuck, No::Yet] {
                    held.fail(error);
                    held = asks.next().await;
                    assert_eq!(held.body["have"], Value::Null);
                    assert_eq!(held.body["expanded"], expanded);
                    assert_eq!(rows.latest(), before, "{cols} columns, {error:?}");
                }
                held.say(&pane);
                held = asks.next().await;
                assert_eq!(held.body["have"], 42);
                assert_eq!(rows.latest(), before);
            }
            pane.version += 1;
            pane.details.as_mut().unwrap().session.summary = "More work".into();
            held.say(&pane);
            let held = asks.next().await;
            assert!(rows.latest().lines.join("\n").contains("More work"));
            held.say(&Pane {
                version: 44,
                details: None,
            });
            let _held = asks.next().await;
            assert!(rows.latest().lines.is_empty());
            task.abort();
        }
    }

    // [sessions.live] Further failures and a slow response cannot
    // extend the lifetime of an old summary.
    #[tokio::test(start_paused = true)]
    async fn stale_rows_expire_even_while_a_retry_is_pending() {
        let (rows, mut asks, task) = details_link();
        rows.resize(80, 24);
        let pane = Pane {
            version: 1,
            details: Some(crate::below::tests::details()),
        };
        asks.next().await.say(&pane);
        let held = asks.next().await;
        let before = rows.latest();
        assert!(!before.lines.is_empty());
        let start = Instant::now();
        held.fail(No::Yet);
        asks.next().await.fail(No::Stuck);
        let mut slow = asks.next().await;
        sleep_until(start + GONE - AGAIN).await;
        assert_eq!(rows.latest(), before);
        slow.dropped().await;
        assert_eq!(start.elapsed(), GONE);
        assert!(rows.latest().lines.is_empty());
        let fresh = asks.next().await;
        assert_eq!(fresh.body["have"], Value::Null);
        fresh.say(&pane);
        let held = asks.next().await;
        assert_eq!(rows.latest().lines, before.lines);
        held.reply.send(Ok(b"{".to_vec())).unwrap();
        tokio::task::yield_now().await;
        assert!(rows.latest().lines.is_empty());
        task.abort();
    }

    // [sessions.live] Size gates the long poll. A refused wrapper
    // forgets private rows and asks again without a version.
    #[tokio::test(start_paused = true)]
    async fn a_small_or_refused_terminal_keeps_no_details() {
        let (rows, mut asks, task) = details_link();
        asks.hears_nothing().await;
        rows.resize(60, 24);
        let first = asks.next().await;
        assert_eq!(first.path, DETAILS);
        assert_eq!(first.body["session_id"], "own");
        assert_eq!(first.body["shows"], Value::Null);
        let mut data = crate::below::tests::details();
        let mut mission = vapor_home::sample::busy().missions.remove(0);
        mission.waiting.clear();
        mission.log = vec![vapor_proto::home::LogLine {
            at: 1,
            kind: vapor_proto::home::LogKind::Message,
            by: "Manager".into(),
            text: "Entry five".into(),
        }];
        data.session.role = Some(vapor_proto::home::Role::Worker);
        data.session.mission = Some(mission.id.clone());
        data.mission = Some(mission);
        let pane = Pane {
            version: 42,
            details: Some(data),
        };
        first.say(&pane);
        let mut held = asks.next().await;
        assert_eq!(held.body["have"], 42);
        assert!(!rows.latest().lines.is_empty());
        rows.draw();
        assert!(rows.sort(b"\x1b[17~", false).is_empty());
        rows.draw();
        held.dropped().await;
        let open = asks.next().await;
        assert_eq!(open.body["expanded"], true);
        assert_eq!(open.body["have"], Value::Null);
        let mut full = pane.clone();
        full.version = 43;
        full.details.as_mut().unwrap().session.summary = "Full answer".into();
        open.say(&full);
        let mut held = asks.next().await;
        assert_eq!(held.body["have"], 43);
        assert!(rows.latest().lines.join("\n").contains("Full answer"));
        assert_eq!(held.body["log_through"], Value::Null);
        assert!(rows.sort(b"\x1b[C\x1b[C", false).is_empty());
        rows.draw();
        held.dropped().await;
        let latest = asks.next().await;
        assert_eq!(latest.body["log_through"], 0);
        full.version = 44;
        full.details.as_mut().unwrap().log = Some(vapor_proto::below::LogPage {
            through: 0,
            older: Some(4),
            newer: None,
        });
        latest.say(&full);
        let mut held = asks.next().await;
        rows.draw();
        assert!(rows.sort(b"\x1b[6~", false).is_empty());
        rows.draw();
        held.dropped().await;
        let mut held = asks.next().await;
        assert_eq!(held.body["log_through"], 4);
        assert_eq!(held.body["have"], Value::Null);
        assert!(rows.sort(b"\x1b[17~", false).is_empty());
        rows.draw();
        held.dropped().await;
        let closed = asks.next().await;
        assert_ne!(closed.body["expanded"], true);
        assert_eq!(closed.body["log_through"], Value::Null);
        assert_eq!(closed.body["have"], Value::Null);
        closed.say(&pane);
        let mut held = asks.next().await;
        rows.resize(60, 7);
        held.dropped().await;
        assert!(rows.latest().lines.is_empty());
        asks.hears_nothing().await;
        rows.resize(60, 24);
        let fresh = asks.next().await;
        assert_eq!(fresh.body["have"], Value::Null);
        fresh.say(&pane);
        // A resize during backoff must forget the old pane too.
        asks.next().await.fail(No::Yet);
        sleep(AGAIN / 2).await;
        assert!(!rows.latest().lines.is_empty());
        rows.resize(60, 7);
        tokio::task::yield_now().await;
        rows.resize(60, 24);
        assert!(rows.latest().lines.is_empty());
        let fresh = asks.next().await;
        assert_eq!(fresh.body["have"], Value::Null);
        fresh.say(&pane);
        asks.next().await.fail(No::Unbound);
        let retry = asks.next().await;
        assert_eq!(retry.body["have"], Value::Null);
        assert!(rows.latest().lines.is_empty());
        retry.say(&pane);
        asks.next().await.fail(No::Ever);
        tokio::task::yield_now().await;
        assert!(rows.latest().lines.is_empty());
        task.abort();
    }

    /// The link of a session that asks nothing yet.
    fn link() -> (Rows, Requests) {
        let rows = asking(Vec::new());
        let (test, asked) = mpsc::unbounded_channel();
        let own = rows.clone();
        tokio::spawn(async move {
            let wrapper = Wrapper {
                session: "tidy",
                instance: "wrapper",
            };
            tokio::join!(wrapper.read(&own, &test), wrapper.act(&own, &test));
        });
        (rows, Requests(asked))
    }

    fn asks(version: u64, needs: Vec<Need>) -> Asks {
        Asks {
            version,
            needs,
            opened: None,
        }
    }

    fn folders() -> Vec<Need> {
        vec![question("q", &["The old builds", "The archive"])]
    }

    /// The session's loop comes around, after the link has done all that it can.
    async fn draw(rows: &Rows) {
        sleep(Duration::from_millis(20)).await;
        rows.draw();
    }

    /// Brings one question all the way to the terminal. What it returns is the held request.
    async fn ask(rows: &Rows, daemon: &mut Requests) -> Asked {
        let first = daemon.next().await;
        assert_eq!((first.path, &first.body["have"]), (READ, &Value::Null));
        first.say(&asks(7, folders()));
        let mut held = daemon.next().await;
        assert_eq!((held.path, &held.body["have"]), (READ, &json!(7)));
        assert_eq!(held.body["shows"], Value::Null);
        rows.draw();
        held.dropped().await;
        let held = daemon.next().await;
        assert_eq!(held.body["have"], 7);
        assert_eq!(held.body["shows"], json!(["q"]));
        held
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_reaches_the_daemon_and_the_question_goes_away_with_it() {
        let (rows, mut daemon) = link();
        let _held = ask(&rows, &mut daemon).await;
        rows.wait(PAUSE);
        rows.sort(b"\x11", false);
        rows.wait(PAUSE);
        rows.sort(b"\x1b[C\r", false);
        let (answer, held) = daemon.answer(&rows).await;
        let act: Act = serde_json::from_value(answer.body.clone()).unwrap();
        assert_eq!((&*act.session_id, &*act.instance), ("tidy", "wrapper"));
        let HomeRequest::Answer { need, given, .. } = act.request else {
            panic!("{:?}", act.request);
        };
        assert_eq!((&*need, given), ("q", Given::One("1".into())));
        answer.say(&HomeReply::Done);
        held.say(&asks(8, Vec::new()));
        daemon.hears_nothing().await;
        assert!(rows.latest().lines.is_empty());
        // The daemon hints at the next question.
        rows.hint();
        assert_eq!(daemon.next().await.body["have"], Value::Null);
    }

    // [queue.person-answers] The first field can be gone before the broker
    // offers the next. Its three-second hint would arrive after the
    // two seconds the pane keeps the keys. No hint is needed here.
    #[tokio::test(start_paused = true)]
    async fn a_gap_between_fields_keeps_one_read_open() {
        use vapor_proto::below::native_version;
        use vapor_proto::home::Client;
        for client in [Client::Claude, Client::Antigravity, Client::OpenCode] {
            for review in [false, true] {
                let (rows, mut daemon) = link();
                let opencode = client == Client::OpenCode;
                let header = if opencode {
                    "Drink · 1 of 2"
                } else {
                    "Question 1 of 2"
                };
                let first = Need {
                    client: Some(client),
                    text: format!("{header}\nWhich drink?"),
                    seen: native_version(1, opencode),
                    ..question("first", &["Tea", "Coffee"])
                };
                daemon.next().await.say(&asks(7, vec![first]));
                let held = daemon.next().await;
                assert_eq!(held.body["have"], 7);
                // Someone answered in Home. The daemon reports the
                // empty interval before the next field or the review.
                held.say(&asks(8, Vec::new()));
                let next = daemon.next().await;
                assert_eq!((next.path, &next.body["have"]), (READ, &json!(8)));
                if review {
                    let last = Need {
                        client: Some(client),
                        text: "Send these answers together?\n\nDrink\nTea".into(),
                        seen: native_version(2, false),
                        ..question("confirm", &["Send answers"])
                    };
                    next.say(&asks(9, vec![last]));
                    let held = daemon.next().await;
                    assert_eq!(held.body["have"], 9);
                    assert!(!rows.latest().lines.is_empty());
                    assert!(!rows.here());
                    held.say(&asks(10, Vec::new()));
                } else {
                    // The form was cancelled. The held read times out.
                    next.say(&asks(8, Vec::new()));
                }
                daemon.hears_nothing().await;
                assert!(rows.latest().lines.is_empty());
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_outlasts_a_restart_of_the_daemon_but_not_its_end() {
        let (rows, mut daemon) = link();
        let mut held = ask(&rows, &mut daemon).await;
        // Nothing was new for as long as the daemon holds a request. Then it goes away.
        sleep(Duration::from_secs(HOLD_SECS)).await;
        for _ in 0..19 {
            held.fail(No::Yet);
            held = daemon.next().await;
            assert_eq!(held.body["have"], 7);
        }
        held.say(&asks(7, folders()));
        let since = Instant::now();
        while let Ok(held) = timeout(Duration::from_secs(5), daemon.next()).await {
            assert!(!rows.latest().lines.is_empty());
            held.fail(No::Yet);
            if since.elapsed() >= GONE {
                break;
            }
        }
        daemon.hears_nothing().await;
        assert!(rows.latest().lines.is_empty());
    }

    /// [queue.changed] No question is gone because the store can't be read.
    #[tokio::test(start_paused = true)]
    async fn a_question_stays_while_the_daemon_cannot_read_its_store() {
        let (rows, mut daemon) = link();
        let mut held = ask(&rows, &mut daemon).await;
        for _ in 0..5 {
            sleep(Duration::from_secs(HOLD_SECS)).await;
            held.fail(No::Stuck);
            held = daemon.next().await;
            assert_eq!(held.body["have"], 7);
        }
        assert!(!rows.latest().lines.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn another_version_of_vapor_leaves_no_question_here() {
        let (rows, mut daemon) = link();
        ask(&rows, &mut daemon).await.fail(No::Ever);
        daemon.hears_nothing().await;
        assert!(rows.latest().lines.is_empty());
    }

    /// [queue.answer-once] A daemon that has started again doesn't know the wrapper for a moment.
    #[tokio::test(start_paused = true)]
    async fn an_answer_waits_for_a_daemon_that_starts_again() {
        let (rows, mut daemon) = link();
        let _held = ask(&rows, &mut daemon).await;
        rows.wait(PAUSE);
        rows.sort(b"\x11", false);
        rows.wait(PAUSE);
        rows.sort(b"\r", false);
        let (mut answer, _read) = daemon.answer(&rows).await;
        let first = answer.body.clone();
        for _ in 0..5 {
            answer.fail(No::Yet);
            answer = daemon.next().await;
            assert_eq!((answer.path, &answer.body), (ACT, &first));
            // Nobody has to do anything about it.
            assert!(rows.latest().lines.is_empty());
        }
        answer.say(&HomeReply::Done);
        daemon.hears_nothing().await;
        assert!(rows.latest().lines.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_got_lost_can_be_given_again() {
        let (rows, mut daemon) = link();
        let mut held = vec![ask(&rows, &mut daemon).await];
        for _ in 0..2 {
            rows.wait(PAUSE);
            rows.sort(b"\x11", false);
            rows.wait(PAUSE);
            rows.sort(b"\r", false);
            let (mut answer, read) = daemon.answer(&rows).await;
            let since = Instant::now();
            while since.elapsed() < GONE {
                answer.fail(No::Yet);
                answer = daemon.next().await;
                assert_eq!(answer.path, ACT);
            }
            answer.fail(No::Yet);
            // It stands there again, with the reason.
            draw(&rows).await;
            rows.find("Vapor didn't reply. Your answer may be lost.");
            let again = daemon.next().await;
            assert_eq!((again.path, &again.body["shows"]), (READ, &json!(["q"])));
            held.extend([read, again]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_of_another_version_is_asked_only_once() {
        let (rows, mut daemon) = link();
        let _held = ask(&rows, &mut daemon).await;
        rows.wait(PAUSE);
        rows.sort(b"\x11", false);
        rows.wait(PAUSE);
        rows.sort(b"\r", false);
        let (answer, _read) = daemon.answer(&rows).await;
        answer.fail(No::Ever);
        draw(&rows).await;
        rows.find("Vapor didn't reply. Your answer may be lost.");
        assert_eq!(daemon.next().await.path, READ);
    }

    #[tokio::test]
    async fn only_the_wrapper_asks_and_each_status_has_its_meaning() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let endpoint = DaemonEndpoint::parse(&url).unwrap();
        let client = VaporClient::new(&url, None).unwrap();
        let ask = async |session| {
            let (client, endpoint) = (&client, &endpoint);
            let daemon = Vapord {
                client,
                endpoint,
                session,
            };
            daemon.post(READ, b"{}".to_vec()).await
        };
        // Without a credential of its own it says nothing at all.
        assert_eq!(ask("tidy").await, Err(No::Unbound));
        let carry = json!({
            "wrapper": ["wrapper-credential", "tidy"], "session_token": null, "enrollment": null
        });
        let carry: ReportCarry = serde_json::from_value(carry).unwrap();
        client.reports.adopt(carry, None);
        assert_eq!(ask("another").await, Err(No::Unbound));
        for (status, reply) in [
            (200, Ok(b"yes".to_vec())),
            (401, Err(No::Unbound)),
            (403, Err(No::Unbound)),
            (408, Err(No::Yet)),
            (429, Err(No::Yet)),
            (500, Err(No::Yet)),
            (503, Err(No::Stuck)),
            (404, Err(No::Ever)),
            (426, Err(No::Ever)),
        ] {
            let serve = async {
                let mut stream = accept_tcp_bounded(&listener).await;
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n{}") {
                    head.push(stream.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                assert!(head.starts_with("POST /v2/question/below HTTP/1.1\r\n"));
                assert!(head.contains("Authorization: Bearer wrapper-credential\r\n"));
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 3\r\n\r\nyes");
                stream.write_all(reply.as_bytes()).await.unwrap();
            };
            let (got, ()) = tokio::join!(ask("tidy"), serve);
            assert_eq!(got, reply, "{status}");
        }
    }
}
