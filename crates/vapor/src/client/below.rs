// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Brings what one session asks from the daemon to the rows below its client, and the person's
//! answers back.

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth};
use crate::below::{Rows, Told};
use std::time::Duration;
use tokio::time::{Instant, sleep};
use vapor_proto::below::{ACT, Act, Asks, HOLD_SECS, READ, Read};
use vapor_proto::home::{FORMAT, HomeReply, Refusal};

/// Without the daemon for this long, a question goes away. Its answer would reach nobody.
const GONE: Duration = Duration::from_secs(20);
const AGAIN: Duration = Duration::from_secs(1);
const LOST: &str = "Vapor didn't reply. Your answer may be lost.";

/// Why there is no reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum No {
    /// The daemon is away, or doesn't know this wrapper yet.
    Yet,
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
    tokio::join!(wrapper.read(&rows, &daemon), wrapper.act(&rows, &daemon));
}

/// The wrapper that asks.
#[derive(Clone, Copy)]
struct Wrapper<'a> {
    session: &'a str,
    instance: &'a str,
}

impl Wrapper<'_> {
    /// Asks when the daemon has hinted at something. While a question stands, a request is held
    /// there all the time, so the question goes away with its answer.
    async fn read(self, rows: &Rows, daemon: &impl Daemon) {
        let mut told = rows.told();
        let (mut have, mut seen) = (None, None);
        // Since when the daemon hasn't replied. It holds a request for a long time while nothing
        // changes, so its last reply says little.
        let mut away: Option<Instant> = None;
        loop {
            let Told { hint, shows } = told.borrow_and_update().clone();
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
                Err(No::Yet) => away.or_else(|| Some(Instant::now())),
                _ => None,
            };
            match reply {
                Ok(asks) => {
                    have = (!asks.needs.is_empty()).then_some(asks.version);
                    rows.set(asks);
                }
                Err(No::Yet | No::Stuck)
                    if have.is_some() && away.is_none_or(|since| since.elapsed() < GONE) =>
                {
                    sleep(AGAIN).await;
                }
                Err(_) => {
                    have = None;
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
                    Err(No::Yet | No::Stuck) if since.elapsed() < GONE => sleep(AGAIN).await,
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
        let token = token.ok_or(No::Yet)?;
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
            401 | 403 | 408 | 429 | 500.. => Err(No::Yet),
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
        assert_eq!(ask("tidy").await, Err(No::Yet));
        let carry = json!({
            "wrapper": ["wrapper-credential", "tidy"], "session_token": null, "enrollment": null
        });
        let carry: ReportCarry = serde_json::from_value(carry).unwrap();
        client.reports.adopt(carry, None);
        assert_eq!(ask("another").await, Err(No::Yet));
        for (status, reply) in [
            (200, Ok(b"yes".to_vec())),
            (401, Err(No::Yet)),
            (403, Err(No::Yet)),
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
