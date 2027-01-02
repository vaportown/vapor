// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Connects the screen in `vapor-home` to the daemon. `vapor` starts here.
//!
//! The requests are HTTP/1.0, so the daemon ends each body by closing and nothing needs
//! to decode chunks. The feed sends the latest look. Other requests have their own threads,
//! so the screen never waits.

use crate::client::{DEFAULT_DAEMON_URL, DaemonEndpoint};
use crate::rex::typed::Place;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc::Sender};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use vapor_home::link::{FromDaemon, Link};
use vapor_home::run::{FeedLimit, FeedReader, Options};
use vapor_home::saved::Saved;
use vapor_proto::HealthResponse;
use vapor_proto::home::{self as wire, Client, HomeEvent, HomeReply, HomeRequest, Refusal};
use vapor_telemetry::{Event, Feature, ResultCode};
use vapor_update::layout::Layout;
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
const LOST: &str = "Lost the daemon. Trying again.";
const REPLY_WITHIN: Duration = Duration::from_secs(30);
/// The first frame doesn't wait longer than this for a daemon that hangs.
const SOON: Duration = Duration::from_secs(1);
/// An old daemon may take twenty seconds to end, and a new one reads what it left behind.
const STARTS_WITHIN: Duration = Duration::from_secs(60);
/// A daemon that hangs keeps nobody waiting for longer who typed a command in another terminal.
const ANSWERS_WITHIN: Duration = Duration::from_secs(3);
const LINE_LIMIT: u64 = 64 * 1024 * 1024;
/// How long Rex may take until the daemon can open a tab in it.
const REX_STARTS_WITHIN: Duration = Duration::from_secs(20);
const OTHER_VERSION: &str = "The daemon runs another version of Vapor. Run `vapor daemon restart`.";
const OTHER_ANSWER: &str = "The daemon answered something else. Run `vapor daemon restart`.";

/// Rex has one screen, in a group of its own, and `vapor` goes there from any terminal. The screen
/// runs in this terminal with `here`, and when Rex or the daemon can't be reached.
pub(crate) async fn run(here: bool) -> Result<(), String> {
    // Keep the desktop's pipe out of the service and other child commands.
    vapor_os::terminal::desktop_reduces_motion();
    let mut daemon = Daemon::local()?;
    // After an update the screen starts itself again, and nobody typed `vapor`.
    let typed = !daemon.restarted;
    let place = crate::rex::typed::screen(here || !typed)?;
    daemon.renew().await?;
    let folder = std::env::current_dir().ok().filter(|_| typed);
    let folder = folder.and_then(|f| work_folder(f, vapor_os::paths::local_client_home()));
    let block = crate::rex::RexEnv::detect().block;
    if let Some(pane) = block.clone().filter(|_| typed && !here)
        && let Ok((_, say)) = daemon.show(Some(pane), folder.clone()).await
    {
        say.iter().for_each(|say| println!("{say}"));
        return Ok(());
    }
    if place == Place::Rex {
        let show = HomeRequest::Show {
            from: None,
            folder: folder.clone(),
            front: true,
        };
        // Without Rex or a daemon the screen opens here, and says what is missing.
        if let Ok(say) = daemon.open_elsewhere(&show).await {
            println!("{say}");
            return Ok(());
        }
    }
    let release = crate::update_cli::hold_release();
    let installed = daemon.start.as_ref().and_then(|_| match release.as_ref() {
        Some(marker) => Installation::discover(Some(marker)).map(ScreenInstall::Release),
        None => AppScreen::at(&vapor_os::update::running_program().ok()?).map(ScreenInstall::App),
    });
    daemon.installation = installed.clone();
    let options = Options {
        saved: vapor_os::paths::state_dir().map(|dir| dir.join("home-screen.json")),
        restart: std::env::var(RESTARTED).ok(),
        setup: crate::onboarding::computer::this_computer(daemon.start.is_some()),
        feed: Some(daemon.feed_limit.clone()),
        openrouter: Some(|| runtime()?.block_on(crate::command::openrouter_models())),
        openrouter_launch: Some(|selection, check| {
            runtime()?.block_on(crate::command::openrouter_launch::prepare(selection, check))
        }),
        usage_history: Some(|| {
            let daemon = Daemon::local().ok()?;
            runtime()
                .ok()?
                .block_on(daemon.read_json("GET /v1/harnesses/resets"))
        }),
        folder,
        block,
        ..Options::from_env()
    };
    let exit = vapor_home::run::run(Box::new(daemon), options).map_err(|e| e.to_string())?;
    if let Some(marker) = exit.restart_marker() {
        drop(release);
        return Err(start_again(&marker, installed).await);
    }
    Ok(())
}

/// Open the normal first-run screen from a desktop app without passing the
/// app's working directory or creating a terminal session for its prompts.
pub(crate) async fn setup_for_app() -> Result<(), String> {
    let home = crate::client::local_history_home("App setup")?;
    crate::onboarding::computer::setup_service(home).await?;
    let request = HomeRequest::Show {
        from: None,
        folder: None,
        front: true,
    };
    Daemon::local()?.open_elsewhere(&request).await.map(|_| ())
}

/// `vapor rex open`, for a key in Rex: makes sure that the screen is open in Rex, and prints
/// the ID of its group. The key itself goes there.
pub(crate) async fn open_in_rex() -> Result<(), String> {
    let (group, _) = Daemon::local()?.show(None, None).await?;
    println!("{group}");
    Ok(())
}

/// Opens a session in Rex with the words that the person typed in another terminal, and says so
/// in one line.
pub(crate) async fn run_in_rex(client: Client, args: Vec<String>) -> Result<(), String> {
    let opened = async {
        let folder = std::env::current_dir()
            .map_err(|error| format!("Vapor can't read this folder: {error}."))?;
        let folder = (folder.into_os_string().into_string())
            .map_err(|_| "Rex can't open a folder with this name.")?;
        let request = HomeRequest::Run {
            client,
            args,
            folder,
        };
        Daemon::local()?.open_elsewhere(&request).await
    };
    // Whatever went wrong, there is a way around Rex.
    let or_here = |say: String| format!("{say} Or add `--here` to run in this terminal.");
    println!("{}", opened.await.map_err(or_here)?);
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
            installation: None,
            restarted: std::env::var_os(RESTARTED).is_some(),
            reply_within: REPLY_WITHIN,
            line_limit: LINE_LIMIT,
            tries: TRIES,
            feed_limit: FeedLimit::default(),
            looks: Mutex::default(),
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
            let (status, _, _) = self.send(&feed_request(), &token, None, None).await?;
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

    /// Waits for a daemon that can serve this program, and starts it when none runs.
    async fn wake(&self) -> Result<(), String> {
        let version = tokio::time::timeout(ANSWERS_WITHIN, self.version()).await;
        let hangs = |_| "The daemon doesn't answer. Run `vapor daemon restart`.";
        if version.map_err(hangs)?.is_none() {
            let start = self.start.as_ref();
            start.ok_or("The daemon isn't running. Run `vapor daemon start`.")?()
                .map_err(|why| format!("The daemon didn't start: {why}"))?;
            let until = Instant::now() + STARTS_WITHIN;
            while self.version().await.is_none() {
                if Instant::now() > until {
                    return Err(crate::onboarding::computer::SILENT.into());
                }
                tokio::time::sleep(FIRST_WAIT).await;
            }
        }
        self.renew().await
    }

    /// Opens something in Rex for a person who typed a command in another terminal, and brings
    /// Rex to the front. Returns the line for that terminal.
    async fn open_elsewhere(&self, request: &HomeRequest) -> Result<String, String> {
        self.wake().await?;
        let (start, front) = (crate::rex::start, crate::rex::come_forward);
        self.open_in(request, start, front).await
    }

    /// Has the daemon open something in Rex. The first time that Rex is the trouble, `start_rex`
    /// starts it, and the daemon gets a while to find it. `come_forward` tells whether Rex's app
    /// is in front.
    async fn open_in(
        &self,
        request: &HomeRequest,
        start_rex: impl AsyncFnOnce() -> Result<(), String>,
        come_forward: impl AsyncFnOnce() -> bool,
    ) -> Result<String, String> {
        let mut start_rex = Some(start_rex);
        let mut until = Instant::now();
        loop {
            match self.act(request).await? {
                HomeReply::Shown { say, .. } => {
                    let in_front = come_forward().await;
                    return Ok(match say {
                        None => "Opened in Rex.".into(),
                        Some(say) if in_front => say,
                        // An app that opens in the next ten seconds goes there.
                        Some(say) => format!("{say} Open Rex to see it."),
                    });
                }
                // Nothing is open yet, so it can be asked again.
                HomeReply::Refused {
                    why: Refusal::Rex,
                    say,
                } => {
                    if let Some(start) = start_rex.take() {
                        start().await?;
                        until = Instant::now() + REX_STARTS_WITHIN;
                    } else if Instant::now() > until {
                        return Err(say);
                    }
                    tokio::time::sleep(FIRST_WAIT).await;
                }
                HomeReply::Refused { say, .. } => return Err(say),
                _ => return Err(OTHER_ANSWER.into()),
            }
        }
    }

    async fn version(&self) -> Option<Version> {
        let health: HealthResponse = self.read_json("GET /v1/health").await?;
        Version::parse(&health.version)
    }

    async fn read_json<T: serde::de::DeserializeOwned>(&self, request: &str) -> Option<T> {
        let token = (self.token)().ok()?;
        let asked = async {
            let (200, body, _) = self.send(request, &token, None, None).await.ok()? else {
                return None;
            };
            let (mut body, mut json) = (body.take(self.line_limit), Vec::new());
            body.read_to_end(&mut json).await.ok()?;
            serde_json::from_slice(&json).ok()
        };
        tokio::time::timeout(self.reply_within, asked).await.ok()?
    }

    /// Makes sure that the screen is open in Rex, and goes there from the pane `from`, where the
    /// person typed `vapor` in `folder`. Returns the ID of its group, and words when Rex still
    /// shows another one.
    async fn show(
        &self,
        from: Option<String>,
        folder: Option<String>,
    ) -> Result<(String, Option<String>), String> {
        let show = HomeRequest::Show {
            from,
            folder,
            front: false,
        };
        match self.act(&show).await? {
            HomeReply::Shown { group, say } => Ok((group, say)),
            HomeReply::Refused { say, .. } => Err(say),
            _ => Err(OTHER_ANSWER.into()),
        }
    }
}

#[derive(Clone)]
enum ScreenInstall {
    Release(Installation),
    App(AppScreen),
}

/// Sparkle replaces the whole bundle in place. Never switch a bundled
/// screen to a separate installer release in the person's home directory.
#[derive(Clone)]
struct AppScreen {
    program: PathBuf,
    stamp: vapor_os::process::ProgramVersion,
}

impl AppScreen {
    fn at(path: &Path) -> Option<Self> {
        let program = path.canonicalize().ok()?;
        vapor_os::paths::app_helpers(&program)?;
        if !program.ends_with("vapor") {
            return None;
        }
        let stamp = vapor_os::process::program_version(&program.metadata().ok()?)?;
        Some(Self { program, stamp })
    }

    fn current(&self) -> Option<Self> {
        Self::at(&self.program).filter(|next| next.program == self.program)
    }

    fn replaced(&self) -> bool {
        self.current().is_some_and(|next| next.stamp != self.stamp)
    }
}

/// The installer gives each build its own folder, even on a reinstall of the
/// same version. The marker belongs to this process, while `current` can move.
#[derive(Clone)]
struct Installation {
    layout: Layout,
    running: Version,
    folder: Option<String>,
}

impl Installation {
    fn discover(marker: Option<&Path>) -> Option<Self> {
        let ctx = vapor_update::Context::discover(env!("CARGO_PKG_VERSION")).ok()?;
        Some(Self {
            layout: ctx.layout,
            running: ctx.running,
            folder: marker
                .and_then(|path| path.parent()?.file_name()?.to_str())
                .map(str::to_owned),
        })
    }

    // [screen.restart] Recheck before exec in case the installation changed
    // while the screen was finishing a paste or saving the draft.
    fn replacement(&self) -> Option<(Version, PathBuf)> {
        let release = self.layout.current()?;
        let already_running = match &self.folder {
            Some(name) => *name == release.name,
            None => release.version == self.running,
        };
        if already_running {
            return None;
        }
        // An alias for the running folder would trigger a restart on every connection.
        let program = vapor_os::update::release_program(
            &self.layout.versions_dir(),
            &self.layout.current_link().join("vapor"),
        )?;
        if program.parent()?.file_name()? != release.name.as_str()
            || program.file_name()? != "vapor"
        {
            return None;
        }
        vapor_os::process::program_version(&program.metadata().ok()?)?;
        Some((release.version, program))
    }
}

/// A newer screen can replace an older service. For a rollback or another
/// build of the same version, wait for the service to report that version.
fn takes_over(installed: &Version, running: &Version, service: Option<&Version>) -> bool {
    installed > running || service == Some(installed)
}

/// Replaces this process with the installed release. Returns only when that fails.
async fn start_again(marker: &str, installation: Option<ScreenInstall>) -> String {
    let program = match installation {
        Some(ScreenInstall::App(app)) => app
            .current()
            .map(|current| current.program)
            .ok_or_else(|| std::io::Error::other("The app did not finish updating")),
        Some(ScreenInstall::Release(release)) => release_program(Some(release)).await,
        None => release_program(Installation::discover(None)).await,
    };
    let error = match program {
        Ok(program) => {
            let mut command = std::process::Command::new(program);
            command
                .args(std::env::args_os().skip(1))
                .env(RESTARTED, marker);
            vapor_os::terminal::pass_desktop_pipes(&mut command);
            vapor_os::update::exec(&mut command)
        }
        Err(error) => error,
    };
    // Only a failed exec returns here. No replacement will take the file.
    if let Some(dir) = vapor_os::paths::state_dir() {
        let _ = std::fs::remove_file(dir.join(Saved::restart_name()));
    }
    format!("Vapor was updated. Run `vapor` again. ({error})")
}

async fn release_program(installation: Option<Installation>) -> std::io::Result<PathBuf> {
    let service = async { Daemon::local().ok()?.version().await };
    let service = tokio::time::timeout(ANSWERS_WITHIN, service).await;
    let installed = installation.and_then(|install| {
        let (version, program) = install.replacement()?;
        let service = service.ok().flatten();
        takes_over(&version, &install.running, service.as_ref()).then_some(program)
    });
    installed.map_or_else(vapor_os::update::running_program, Ok)
}

type Start = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

struct Daemon {
    at: DaemonEndpoint,
    /// The daemon replaces the person's token at every start.
    token: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    start: Option<Start>,
    /// Only for an installed screen following the local service.
    installation: Option<ScreenInstall>,
    restarted: bool,
    reply_within: Duration,
    line_limit: u64,
    tries: u8,
    feed_limit: FeedLimit,
    looks: Mutex<Option<watch::Sender<Option<Look>>>>,
}

#[derive(Clone)]
struct Look {
    number: u64,
    request: HomeRequest,
    into: Sender<FromDaemon>,
}

impl Daemon {
    /// Only the screen owns the sender. Dropping it closes even a quiet feed.
    fn worker(&self) -> Self {
        Self {
            at: self.at.clone(),
            token: self.token.clone(),
            start: self.start.clone(),
            installation: self.installation.clone(),
            restarted: self.restarted,
            reply_within: self.reply_within,
            line_limit: self.line_limit,
            tries: self.tries,
            feed_limit: self.feed_limit.clone(),
            looks: Mutex::default(),
        }
    }
}

/// Why the feed ended.
enum Ended {
    /// The screen stopped listening.
    Closed,
    /// The daemon has no feed that this program can read.
    OtherFormat,
    /// The installed release and the service agree on a replacement.
    Installed,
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

/// A response's status, body, and optional feed ID.
type Response = (u16, BufReader<Box<dyn crate::http1::Stream>>, Option<u128>);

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
        let daemon = self.worker();
        let (send, mut looks) = watch::channel(None);
        *self.looks.lock().unwrap() = Some(send);
        let mut updates = Updates {
            reader: self.feed_limit.reader(),
            into,
        };
        std::thread::spawn(move || daemon.follow(&mut updates, &mut looks));
    }

    fn ask(&self, number: u64, request: HomeRequest, into: Sender<FromDaemon>) {
        if matches!(request, HomeRequest::Look { .. }) {
            if let Some(looks) = self.looks.lock().unwrap().as_ref() {
                looks.send_if_modified(|latest| {
                    if latest.as_ref().is_some_and(|look| look.number >= number) {
                        return false;
                    }
                    *latest = Some(Look {
                        number,
                        request,
                        into,
                    });
                    true
                });
            }
            return;
        }
        let daemon = self.worker();
        std::thread::spawn(move || {
            // [queue.first] Read Rex's current session from the screen's own
            // process. A LaunchAgent need not have Automation access to Rex.
            if let HomeRequest::ShowNeed { group, .. } = &request
                && vapor_os::host::idle_rex(Some(group), Duration::from_millis(wire::IDLE_MS))
                    .is_none()
            {
                let _ = into.send(FromDaemon::Reply(number, HomeReply::Done));
                return;
            }
            let reply = runtime()
                .and_then(|runtime| runtime.block_on(daemon.act(&request)))
                .unwrap_or_else(|say| HomeReply::Refused {
                    why: Refusal::Failed,
                    say,
                });
            let action = home_observation(&request, &reply);
            let _ = into.send(FromDaemon::Reply(number, reply));
            if let Some(event) = action
                && let Some(r) = vapor_telemetry::global()
            {
                r.record(event);
            }
        });
    }
}

// spec[impl telemetry.event.never-content]
// Only deliberate actions. Ignore automatic refresh, look, and search-as-you-type.
// An accepted request does not imply a session started or a message arrived.
fn home_observation(request: &HomeRequest, reply: &HomeReply) -> Option<Event> {
    let feature = match request {
        HomeRequest::Start { choice, .. } if matches!(choice.target, wire::Target::Mission) => {
            Feature::HomeMission
        }
        HomeRequest::Start { .. }
        | HomeRequest::StartOpenRouter { .. }
        | HomeRequest::StartInProject { .. }
        | HomeRequest::Run { .. } => Feature::HomeLaunch,
        HomeRequest::Answer {
            seen,
            given: wire::Given::One(id),
            ..
        } if wire::question_control(seen, id) => return None,
        HomeRequest::Answer { .. } => Feature::HomeAnswer,
        HomeRequest::Mission { .. } => Feature::HomeMission,
        HomeRequest::AddLogin { .. } => Feature::HomeLogin,
        HomeRequest::Login {
            act: wire::LoginAct::MakeActive,
            ..
        } => Feature::HomeSwitch,
        HomeRequest::Login { .. } => Feature::HomeLogin,
        HomeRequest::SetWake { .. }
        | HomeRequest::SetDefault { .. }
        | HomeRequest::ChangeDefault { .. }
        | HomeRequest::Set { .. }
        | HomeRequest::DiskWatch {
            action: wire::DiskAction::Watch { .. } | wire::DiskAction::Pause,
        } => Feature::HomeSettings,
        HomeRequest::Open { .. } => Feature::HomeOpen,
        HomeRequest::ArchivePane { .. }
        | HomeRequest::Compare { .. }
        | HomeRequest::RequestInfo { .. }
        | HomeRequest::Replies { .. }
        | HomeRequest::ReadAnswer { .. }
        | HomeRequest::Input { .. }
        | HomeRequest::Reclaim { .. }
        | HomeRequest::FindClosed { .. }
        | HomeRequest::ArchiveSession { .. }
        | HomeRequest::Look { .. }
        | HomeRequest::ShowNeed { .. }
        | HomeRequest::Show { .. }
        | HomeRequest::Later { .. }
        | HomeRequest::DiskWatch {
            action: wire::DiskAction::Status,
        } => return None,
    };
    let code = match reply {
        HomeReply::Refused {
            why: Refusal::Failed | Refusal::Unsaved,
            ..
        } => ResultCode::Error,
        HomeReply::Refused { .. } | HomeReply::Draft { .. } => ResultCode::Blocked,
        _ => ResultCode::Ok,
    };
    Some(Event::FeatureUsed(feature, code, None))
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
    fn follow(&self, into: &mut Updates, looks: &mut watch::Receiver<Option<Look>>) {
        let runtime = match runtime() {
            Ok(runtime) => runtime,
            Err(words) => {
                let _ = into.send(FromDaemon::Offline { words, stuck: true });
                return;
            }
        };
        let (mut wait, mut tries, mut said) = (FIRST_WAIT, 0, None);
        let (mut started, mut read_before) = (false, false);
        while looks.has_changed().is_ok() {
            let mut read = false;
            let ended = runtime.block_on(self.feed(into, &mut read, looks));
            if read {
                (wait, tries, said, read_before) = (FIRST_WAIT, self.tries, None, true);
            }
            let (words, stuck) = match ended {
                Ended::Closed => return,
                Ended::OtherFormat if !read_before && self.restarted => {
                    (OTHER_VERSION.into(), true)
                }
                Ended::OtherFormat | Ended::Installed => {
                    let _ = into.send(FromDaemon::Restart);
                    return;
                }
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
    async fn feed(
        &self,
        into: &mut Updates,
        read: &mut bool,
        looks: &mut watch::Receiver<Option<Look>>,
    ) -> Ended {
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
        let opened =
            tokio::time::timeout(self.reply_within, self.send(&request, &token, None, None));
        let closed = async { while looks.changed().await.is_ok() {} };
        let response = tokio::select! {
            () = closed => return Ended::Closed,
            response = opened => response,
        };
        let (status, body, feed) = match response {
            Ok(Ok(response)) => response,
            Ok(Err(Failed::Connect)) => return Ended::NotRunning,
            Ok(Err(Failed::Lost)) | Err(_) => return Ended::Lost(LOST.into()),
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
        // The service can restart into a release with the same feed format.
        // Wait for that service before moving the screen and its draft.
        if let Some(ScreenInstall::App(app)) = &self.installation
            && app.replaced()
        {
            return Ended::Installed;
        }
        if let Some(ScreenInstall::Release(release)) = &self.installation
            && let Some((installed, _)) = release.replacement()
        {
            let service = || async {
                tokio::time::timeout(SOON, self.version())
                    .await
                    .ok()
                    .flatten()
            };
            match service().await {
                Some(version) if version == installed => return Ended::Installed,
                Some(_) => {}
                None => {
                    // Keep the screen usable while a busy service starts. The
                    // feed can stay quiet forever after its first snapshot.
                    let retry = async {
                        let mut wait = FIRST_WAIT;
                        loop {
                            tokio::time::sleep(wait).await;
                            if let Some(version) = service().await {
                                if version == installed {
                                    return Ended::Installed;
                                }
                                return std::future::pending().await;
                            }
                            wait = next_wait(wait);
                        }
                    };
                    return tokio::select! {
                        ended = retry => ended,
                        ended = self.stream(into, read, looks, body, feed) => ended,
                    };
                }
            }
        }
        self.stream(into, read, looks, body, feed).await
    }

    async fn stream(
        &self,
        into: &mut Updates,
        read: &mut bool,
        looks: &mut watch::Receiver<Option<Look>>,
        mut body: impl tokio::io::AsyncBufRead + Unpin,
        feed: Option<u128>,
    ) -> Ended {
        let mut line = Vec::new();
        let mut next = async || {
            line.clear();
            let mut bounded = (&mut body).take(self.line_limit + 1);
            // A quiet feed sends nothing, so there is no time limit here.
            bounded.read_until(b'\n', &mut line).await.ok()?;
            if line.last() != Some(&b'\n') || line.len() as u64 > self.line_limit {
                return None;
            }
            serde_json::from_slice::<HomeEvent>(&line).ok()
        };

        // Until the first snapshot arrives, looks still describe the old screen.
        let mut event = tokio::select! {
            () = async { while looks.changed().await.is_ok() {} } => return Ended::Closed,
            first = next() => first,
        };
        looks.mark_unchanged();
        let events = async {
            while let Some(update) = event {
                *read = true;
                if !into.send(FromDaemon::Event(update)) {
                    return Ended::Closed;
                }
                event = next().await;
            }
            Ended::Lost(LOST.into())
        };
        tokio::select! {
            ended = events => ended,
            () = self.send_looks(looks, feed) => Ended::Closed,
        }
    }

    async fn send_looks(&self, looks: &mut watch::Receiver<Option<Look>>, feed: Option<u128>) {
        while looks.changed().await.is_ok() {
            let Some(look) = looks.borrow_and_update().clone() else {
                continue;
            };
            let mut newer = looks.clone();
            let superseded = async {
                // An earlier daemon has to finish one request before we send another.
                while newer.changed().await.is_ok() && feed.is_none() {}
            };
            let send = async {
                let mut wait = FIRST_WAIT;
                let order = feed.map(|id| (id, look.number));
                while matches!(looks.has_changed(), Ok(false)) {
                    if let Ok(reply) = self.exchange(&look.request, order).await {
                        let _ = look.into.send(FromDaemon::Reply(look.number, reply));
                        break;
                    }
                    if looks.has_changed().unwrap_or(true) {
                        break;
                    }
                    tokio::time::sleep(wait).await;
                    wait = next_wait(wait);
                }
            };
            tokio::select! {
                biased;
                () = superseded => {}
                () = send => {}
            }
        }
    }

    /// Sends one request to the daemon. An error is the words of a refusal.
    async fn act(&self, request: &HomeRequest) -> Result<HomeReply, String> {
        if let HomeRequest::StartOpenRouter {
            choice,
            review: Some(review),
            ..
        } = request
        {
            let folder = choice
                .folder
                .as_deref()
                .ok_or("Choose a folder before starting.")?;
            crate::command::openrouter_launch::recheck(folder, review).await?;
        }
        self.exchange(request, None).await
    }

    async fn exchange(
        &self,
        request: &HomeRequest,
        order: Option<(u128, u64)>,
    ) -> Result<HomeReply, String> {
        const UNSURE: &str =
            "Vapor didn't answer. It may still have happened, so look before you try again.";
        let json = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        let target = format!("POST {}", wire::ACT);
        // Only starts carry a key the daemon remembers across a restart.
        let look = matches!(request, HomeRequest::Look { .. });
        let exchange = async {
            let retries = if matches!(
                request,
                HomeRequest::Start { .. }
                    | HomeRequest::StartInProject { .. }
                    | HomeRequest::StartOpenRouter { .. }
            ) {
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
                match self.post(&target, &token, &json, order, look).await {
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

    /// Only a look can be repeated after the daemon reports a failure.
    async fn post(
        &self,
        target: &str,
        token: &str,
        json: &[u8],
        order: Option<(u128, u64)>,
        look: bool,
    ) -> Result<HomeReply, Failed> {
        let (status, body, _) = self.send(target, token, Some(json), order).await?;
        if look && matches!(status, 408 | 429 | 500..=599) {
            return Err(Failed::Lost);
        }
        if status != 200 {
            return Ok(HomeReply::Refused {
                why: Refusal::Failed,
                say: match status {
                    // An earlier daemon doesn't know every request.
                    422 => OTHER_VERSION.into(),
                    _ => format!("The daemon refused this with error {status}."),
                },
            });
        }
        let mut reply = Vec::new();
        body.take(self.line_limit)
            .read_to_end(&mut reply)
            .await
            .map_err(|_| Failed::Lost)?;
        match serde_json::from_slice(&reply).map_err(|_| Failed::Lost)? {
            HomeReply::Refused {
                why: Refusal::Failed,
                ..
            } if look => Err(Failed::Lost),
            reply => Ok(reply),
        }
    }

    /// A restarting daemon can accept a connection before it replaces the local token.
    /// It checks the token before acting, so a 401 is safe to retry once.
    async fn send(
        &self,
        target: &str,
        token: &str,
        json: Option<&[u8]>,
        order: Option<(u128, u64)>,
    ) -> Result<Response, Failed> {
        let response = self.send_once(target, token, json, order).await?;
        if response.0 == 401
            && let Ok(fresh) = (self.token)()
        {
            drop(response);
            return self.send_once(target, &fresh, json, order).await;
        }
        Ok(response)
    }

    /// Sends one request and reads the response's head.
    async fn send_once(
        &self,
        target: &str,
        token: &str,
        json: Option<&[u8]>,
        order: Option<(u128, u64)>,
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
        if let Some((feed, number)) = order {
            head.push_str(&format!("x-vapor-look: {feed:032x}.{number}\r\n"));
        }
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
        let mut feed = None;
        loop {
            line.clear();
            if head.read_line(&mut line).await.map_err(|_| Failed::Lost)? == 0 {
                return Err(Failed::Lost);
            }
            if matches!(line.as_str(), "\r\n" | "\n") {
                return Ok((status.as_u16(), socket, feed));
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("x-vapor-feed")
            {
                feed = u128::from_str_radix(value.trim(), 16).ok();
            }
        }
    }
}

#[cfg(test)]
mod tests;
