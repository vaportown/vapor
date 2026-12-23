// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Connects the screen in `vapor-home` to the daemon. `vapor` starts here.
//!
//! The requests are HTTP/1.0, so the daemon ends each body by closing and nothing needs
//! to decode chunks. The feed and each request have their own thread and runtime, so the
//! screen's thread never waits.

use crate::client::{DEFAULT_DAEMON_URL, DaemonEndpoint};
use std::path::PathBuf;
use std::sync::{Arc, mpsc::Sender};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use vapor_home::link::{FromDaemon, Link};
use vapor_home::run::{Exit, FeedLimit, FeedReader, Options};
use vapor_proto::HealthResponse;
use vapor_proto::home::{self as wire, HomeEvent, HomeReply, HomeRequest, Refusal};
use vapor_update::version::Version;

/// Set on the copy that replaced an earlier one, so a daemon that is older than this
/// program can't make it start itself forever.
const RESTARTED: &str = "VAPOR_HOME_RESTARTED";
const INSIDE: &str = "This screen is only for you. Run `vapor` outside an agent session.";
const FIRST_WAIT: Duration = Duration::from_millis(50);
const LONGEST_WAIT: Duration = Duration::from_secs(2);
/// How often to look for a daemon that was just started or lost, before the person has to do
/// something about it. With the waits between them, this takes about nine seconds.
const TRIES: u8 = 9;
const WAITING: &str = "Waiting for Vapor's daemon.";
const REPLY_WITHIN: Duration = Duration::from_secs(30);
/// The first frame doesn't wait longer than this for a daemon that hangs.
const SOON: Duration = Duration::from_secs(1);
/// An old daemon may take twenty seconds to end, and a new one reads what it left behind.
const STARTS_WITHIN: Duration = Duration::from_secs(60);
const LINE_LIMIT: u64 = 64 * 1024 * 1024;

/// Rex has one screen, in a group of its own, and `vapor` goes there from any pane. The screen
/// runs in this terminal outside Rex, with `here`, and when Rex or the daemon can't be reached.
pub(crate) async fn run(here: bool) -> Result<(), String> {
    let daemon = Daemon::local()?;
    daemon.renew().await?;
    // After an update the screen starts itself again, and nobody typed `vapor`.
    let typed = !daemon.restarted;
    let folder = std::env::current_dir().ok().filter(|_| typed);
    let folder = folder.and_then(|f| work_folder(f, vapor_os::paths::local_client_home()));
    let pane = rex_pane(|name| std::env::var(name).ok());
    if let Some(pane) = pane.filter(|_| typed && !here)
        && let Ok((_, say)) = daemon.show(Some(pane), folder.clone()).await
    {
        say.iter().for_each(|say| println!("{say}"));
        return Ok(());
    }
    let release = crate::update_cli::hold_release();
    let options = Options {
        saved: vapor_os::paths::state_dir().map(|dir| dir.join("home-screen.json")),
        setup: crate::onboarding::computer::this_computer(daemon.start.is_some()),
        feed: Some(daemon.feed_limit.clone()),
        folder,
        ..Options::from_env()
    };
    match vapor_home::run::run(Box::new(daemon), options).map_err(|e| e.to_string())? {
        Exit::Quit => Ok(()),
        Exit::Restart => {
            drop(release);
            Err(start_again())
        }
    }
}

/// `vapor rex open`, for a key in Rex: makes sure that the screen is open in Rex, and prints
/// the ID of its group. The key itself goes there.
pub(crate) async fn open_in_rex() -> Result<(), String> {
    let (group, _) = Daemon::local()?.show(None, None).await?;
    println!("{group}");
    Ok(())
}

/// The folder in which the person typed `vapor`, for the next prompt. Their whole home folder
/// is none, because every new shell starts there.
fn work_folder(folder: PathBuf, home: Option<PathBuf>) -> Option<String> {
    let is_home = |home: PathBuf| home.canonicalize().ok() == folder.canonicalize().ok();
    if home.is_some_and(is_home) {
        return None;
    }
    folder.into_os_string().into_string().ok()
}

/// The Rex pane that this program runs in. A program that was started from a pane, such as an
/// editor, may hand Rex's variables to a terminal of its own.
fn rex_pane(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let in_rex = var("TERM_PROGRAM").is_some_and(|program| program == "rex");
    let pane = var("REX_BLOCK").filter(|block| !block.is_empty());
    pane.filter(|_| in_rex)
}

impl Daemon {
    /// The person's daemon on this computer.
    fn local() -> Result<Self, String> {
        crate::client::require_person_context("This screen").map_err(|_| INSIDE.to_owned())?;
        let at = crate::client::local_endpoint()?;
        // Only the managed service is ours to start.
        let managed = DaemonEndpoint::parse(DEFAULT_DAEMON_URL).is_ok_and(|default| default == at);
        Ok(Self {
            at,
            token: Arc::new(|| crate::client::local_actor_token(Some(INSIDE))),
            start: managed.then(|| Arc::new(crate::daemon::start_for_setup) as Start),
            restarted: std::env::var_os(RESTARTED).is_some(),
            reply_within: REPLY_WITHIN,
            line_limit: LINE_LIMIT,
            tries: TRIES,
            feed_limit: FeedLimit::default(),
        })
    }

    /// After an update, replaces the old daemon, which can't serve this screen, and waits for
    /// the new one. A daemon with the version of this program answers one question, and that is
    /// all.
    async fn renew(&self) -> Result<(), String> {
        // A screen that had to start again has probably met an old one.
        let limit = if self.restarted {
            self.reply_within
        } else {
            SOON
        };
        let Ok(Some(old)) = tokio::time::timeout(limit, self.older()).await else {
            return Ok(());
        };
        if let Err(why) = crate::daemon::replace(&self.at, &old).await
            // Another window may be doing it at this moment.
            && self.version().await.as_ref() == Some(&old)
        {
            return Err(why);
        }
        let until = Instant::now() + STARTS_WITHIN;
        while self.version().await.is_none_or(|version| version <= old) {
            if Instant::now() > until {
                return Err(crate::onboarding::computer::SILENT.into());
            }
            tokio::time::sleep(FIRST_WAIT).await;
        }
        Ok(())
    }

    /// The daemon's version, if it is older than this program and has no feed for this screen.
    async fn older(&self) -> Option<Version> {
        let this = Version::parse(env!("CARGO_PKG_VERSION"))?;
        let probe = || async {
            let version = self.version().await.ok_or(Failed::Lost)?;
            if version >= this {
                return Ok(None);
            }
            let token = (self.token)().map_err(|_| Failed::Connect)?;
            let (status, _) = self.send(&feed_request(), &token, None).await?;
            Ok::<_, Failed>(matches!(status, 404 | 426).then_some(version))
        };
        // A feed 404 can restart the screen only once. Give its replacement
        // another try even if the first connection stays open without a reply.
        if self.restarted
            && let Ok(Ok(old)) = tokio::time::timeout(SOON, probe()).await
        {
            return old;
        }
        probe().await.ok().flatten()
    }

    async fn version(&self) -> Option<Version> {
        let token = (self.token)().ok()?;
        let asked = async {
            let (_, body) = self.send("GET /v1/health", &token, None).await.ok()?;
            let (mut body, mut json) = (body.take(self.line_limit), Vec::new());
            body.read_to_end(&mut json).await.ok()?;
            serde_json::from_slice::<HealthResponse>(&json).ok()
        };
        let health = tokio::time::timeout(self.reply_within, asked)
            .await
            .ok()??;
        Version::parse(&health.version)
    }

    /// Makes sure that the screen is open in Rex, and goes there from the pane `from`, where the
    /// person typed `vapor` in `folder`. Returns the ID of its group, and words when Rex still
    /// shows another one.
    async fn show(
        &self,
        from: Option<String>,
        folder: Option<String>,
    ) -> Result<(String, Option<String>), String> {
        match self.act(&HomeRequest::Show { from, folder }).await? {
            HomeReply::Shown { group, say } => Ok((group, say)),
            HomeReply::Refused { say, .. } => Err(say),
            _ => Err("The daemon answered something else. Run `vapor daemon restart`.".into()),
        }
    }
}

/// Replaces this process with the installed release. Returns only when that fails.
fn start_again() -> String {
    let newer = vapor_update::Context::discover(env!("CARGO_PKG_VERSION"))
        .ok()
        .and_then(|ctx| {
            let release = ctx.layout.current()?;
            (release.version > ctx.running).then(|| ctx.layout.release_dir(&release).join("vapor"))
        });
    let error = match newer.map_or_else(vapor_os::update::running_program, Ok) {
        Ok(program) => {
            let mut command = std::process::Command::new(program);
            command
                .args(std::env::args_os().skip(1))
                .env(RESTARTED, "1");
            vapor_os::update::exec(&mut command)
        }
        Err(error) => error,
    };
    format!("Vapor was updated. Run `vapor` again. ({error})")
}

type Start = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
struct Daemon {
    at: DaemonEndpoint,
    /// The daemon replaces the person's token at every start.
    token: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    start: Option<Start>,
    restarted: bool,
    reply_within: Duration,
    line_limit: u64,
    tries: u8,
    feed_limit: FeedLimit,
}

/// Why the feed ended.
enum Ended {
    /// The screen stopped listening.
    Closed,
    /// The daemon has no feed that this program can read.
    OtherFormat,
    NotRunning,
    /// The next try may work.
    Lost(String),
    /// Nobody but the person can change this.
    Refused(String),
}

enum Failed {
    /// Nothing was sent.
    Connect,
    /// Something may have been sent.
    Lost,
}

/// A response's status, and a reader that holds its body.
type Response = (u16, BufReader<Box<dyn crate::http1::Stream>>);

struct Updates {
    reader: FeedReader,
    into: Sender<FromDaemon>,
}

impl Updates {
    fn send(&mut self, message: FromDaemon) -> bool {
        self.reader.admit() && self.into.send(message).is_ok()
    }
}

impl Link for Daemon {
    fn listen(&self, into: Sender<FromDaemon>) {
        let daemon = self.clone();
        let mut updates = Updates {
            reader: self.feed_limit.reader(),
            into,
        };
        std::thread::spawn(move || daemon.follow(&mut updates));
    }

    fn ask(&self, number: u64, request: HomeRequest, into: Sender<FromDaemon>) {
        let daemon = self.clone();
        std::thread::spawn(move || {
            let reply = runtime()
                .and_then(|runtime| runtime.block_on(daemon.act(&request)))
                .unwrap_or_else(|say| HomeReply::Refused {
                    why: Refusal::Failed,
                    say,
                });
            let _ = into.send(FromDaemon::Reply(number, reply));
        });
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Vapor couldn't start a connection: {e}"))
}

fn feed_request() -> String {
    format!("GET {}?format={}", wire::FEED, wire::FORMAT)
}

fn next_wait(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST_WAIT)
}

impl Daemon {
    /// Reads the feed, and opens it again for as long as the screen listens.
    fn follow(&self, into: &mut Updates) {
        let runtime = match runtime() {
            Ok(runtime) => runtime,
            Err(words) => {
                let _ = into.send(FromDaemon::Offline { words, stuck: true });
                return;
            }
        };
        let (mut wait, mut tries, mut said) = (FIRST_WAIT, 0, None);
        let (mut started, mut read_before) = (false, false);
        loop {
            let mut read = false;
            let ended = runtime.block_on(self.feed(into, &mut read));
            if read {
                (wait, tries, said, read_before) = (FIRST_WAIT, self.tries, None, true);
            }
            let (words, stuck) = match ended {
                Ended::Closed => return,
                Ended::OtherFormat if read_before || !self.restarted => {
                    let _ = into.send(FromDaemon::Restart);
                    return;
                }
                Ended::OtherFormat => (
                    "The daemon runs another version of Vapor. Run `vapor daemon restart`.".into(),
                    true,
                ),
                Ended::NotRunning => {
                    // Once, so that a person who stops the daemon keeps it stopped.
                    let start = self.start.as_ref().filter(|_| !started);
                    started = true;
                    match start.map(|start| start()) {
                        Some(Ok(())) => {
                            tries = self.tries;
                            (WAITING.into(), false)
                        }
                        Some(Err(why)) => (format!("The daemon didn't start: {why}"), true),
                        None if tries > 0 => {
                            tries -= 1;
                            (WAITING.into(), false)
                        }
                        None => (
                            "The daemon isn't running. Run `vapor daemon start`.".into(),
                            true,
                        ),
                    }
                }
                Ended::Lost(words) => (words, false),
                Ended::Refused(words) => (words, true),
            };
            let words = FromDaemon::Offline { words, stuck };
            if said.as_ref() != Some(&words) {
                if !into.send(words.clone()) {
                    return;
                }
                said = Some(words);
            }
            std::thread::sleep(wait);
            wait = next_wait(wait);
        }
    }

    /// One connection to the feed. Sets `read` once an event arrives.
    async fn feed(&self, into: &mut Updates, read: &mut bool) -> Ended {
        let lost = || Ended::Lost("Lost the daemon. Trying again.".into());
        let token = match (self.token)() {
            Ok(token) => token,
            // A daemon that never ran has not written the token yet.
            Err(why) => {
                return match crate::client::local_stream(&self.at).await {
                    Ok(_) => Ended::Refused(why),
                    Err(_) => Ended::NotRunning,
                };
            }
        };
        let request = feed_request();
        let opened = tokio::time::timeout(self.reply_within, self.send(&request, &token, None));
        let (status, mut body) = match opened.await {
            Ok(Ok(response)) => response,
            Ok(Err(Failed::Connect)) => return Ended::NotRunning,
            Ok(Err(Failed::Lost)) | Err(_) => return lost(),
        };
        match status {
            200 => {}
            // A daemon from before this screen has no feed at all.
            404 | 426 => return Ended::OtherFormat,
            401 | 403 => {
                let say = "The daemon refused this screen. Run it in your own terminal.";
                return Ended::Refused(say.into());
            }
            status => {
                return Ended::Lost(format!("The daemon answered with error {status}."));
            }
        }
        let mut line = Vec::new();
        loop {
            line.clear();
            let mut bounded = (&mut body).take(self.line_limit + 1);
            // A quiet feed sends nothing, so there is no time limit here.
            if bounded.read_until(b'\n', &mut line).await.is_err()
                || line.last() != Some(&b'\n')
                || line.len() as u64 > self.line_limit
            {
                return lost();
            }
            let Ok(event) = serde_json::from_slice::<HomeEvent>(&line) else {
                return lost();
            };
            *read = true;
            if !into.send(FromDaemon::Event(event)) {
                return Ended::Closed;
            }
        }
    }

    /// Sends one request to the daemon. An error is the words of a refusal.
    async fn act(&self, request: &HomeRequest) -> Result<HomeReply, String> {
        const UNSURE: &str =
            "Vapor didn't answer. It may still have happened, so look before you try again.";
        let json = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        let target = format!("POST {}", wire::ACT);
        // Only starts carry a key the daemon remembers across a restart.
        let exchange = async {
            let retries = if matches!(request, HomeRequest::Start { .. }) {
                self.tries
            } else {
                0
            };
            let mut wait = FIRST_WAIT;
            let mut why = "The daemon isn't running, so nothing was sent.";
            for attempt in 0..=retries {
                // The first retry is immediate. Later ones give the daemon time to start.
                if attempt > 1 {
                    tokio::time::sleep(wait).await;
                    wait = next_wait(wait);
                }
                let token = (self.token)()?;
                match self.post(&target, &token, &json).await {
                    Ok(reply) => return Ok(reply),
                    Err(Failed::Lost) => why = UNSURE,
                    Err(Failed::Connect) => {}
                }
            }
            Err(why.to_owned())
        };
        tokio::time::timeout(self.reply_within, exchange)
            .await
            .map_err(|_| UNSURE)?
    }

    /// Once authenticated, a refusal is an answer.
    async fn post(&self, target: &str, token: &str, json: &[u8]) -> Result<HomeReply, Failed> {
        let (status, body) = self.send(target, token, Some(json)).await?;
        if status != 200 {
            return Ok(HomeReply::Refused {
                why: Refusal::Failed,
                say: format!("The daemon refused this with error {status}."),
            });
        }
        let mut reply = Vec::new();
        body.take(self.line_limit)
            .read_to_end(&mut reply)
            .await
            .map_err(|_| Failed::Lost)?;
        serde_json::from_slice(&reply).map_err(|_| Failed::Lost)
    }

    /// A restarting daemon can accept a connection before it replaces the local token.
    /// It checks the token before acting, so a 401 is safe to retry once.
    async fn send(
        &self,
        target: &str,
        token: &str,
        json: Option<&[u8]>,
    ) -> Result<Response, Failed> {
        let response = self.send_once(target, token, json).await?;
        if response.0 == 401
            && let Ok(fresh) = (self.token)()
        {
            drop(response);
            return self.send_once(target, &fresh, json).await;
        }
        Ok(response)
    }

    /// Sends one request and reads the response's head.
    async fn send_once(
        &self,
        target: &str,
        token: &str,
        json: Option<&[u8]>,
    ) -> Result<Response, Failed> {
        // Checks that the peer is on this computer before the token goes to it.
        let mut socket = crate::client::local_stream(&self.at)
            .await
            .map_err(|_| Failed::Connect)?;
        if token.chars().any(char::is_control) {
            return Err(Failed::Connect);
        }
        let mut head = format!(
            "{target} HTTP/1.0\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n{}: {}\r\n",
            self.at.host_header(),
            wire::PROCESS,
            std::process::id()
        );
        if let Some(json) = json {
            head.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                json.len()
            ));
        }
        head.push_str("\r\n");
        let mut bytes = vapor_os::secrets::Zeroizing::new(head.into_bytes());
        bytes.extend_from_slice(json.unwrap_or_default());
        socket.write_all(&bytes).await.map_err(|_| Failed::Lost)?;

        let mut socket = BufReader::new(socket);
        let mut head = (&mut socket).take(32 * 1024);
        let mut line = String::new();
        head.read_line(&mut line).await.map_err(|_| Failed::Lost)?;
        // Only an HTTP status can authorize another attempt at a key action.
        let mut parts = line.split_ascii_whitespace();
        if !matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")) {
            return Err(Failed::Lost);
        }
        let status = parts
            .next()
            .and_then(|code| hyper::StatusCode::from_bytes(code.as_bytes()).ok())
            .ok_or(Failed::Lost)?;
        loop {
            line.clear();
            if head.read_line(&mut line).await.map_err(|_| Failed::Lost)? == 0 {
                return Err(Failed::Lost);
            }
            if matches!(line.as_str(), "\r\n" | "\n") {
                return Ok((status.as_u16(), socket));
            }
        }
    }
}

#[cfg(test)]
mod tests;
