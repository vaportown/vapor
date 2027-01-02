// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The loop: keys, taps, and daemon events in, frames out.
//!
//! One thread waits on one channel and draws. It never waits for anything else: input, the
//! feed, requests, and the disk each have a thread of their own. With nothing to do it sleeps
//! until the next minute, when the ages on screen change, or until a part has something new.

use crate::files::Files;
use crate::first_run::{Computer, FirstRun};
use crate::guard::Tty;
use crate::keys::{Input, Parser};
use crate::link::{FromDaemon, Link};
use crate::paint::Painter;
use crate::pictures;
use crate::prompt::Prompt;
use crate::queue::Queue;
use crate::saved::{Saved, SavedLook};
use crate::screen::{self, Effect, Screen};
use crate::theme::{Colors, Depth, Rgb, Theme};
use crate::view::Which;
use crate::voice::Voice;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_os::process::raise_priority;
use vapor_os::terminal::{self, Size};
use vapor_proto::HarnessQuotaHistory;
use vapor_proto::home::{HomeReply, HomeRequest, Refusal, Secs, TypedIn};

pub(crate) mod needs;

/// How the screen ended. The terminal is as it was before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Quit,
    /// Vapor was updated. Start the same command again.
    Restart,
    /// Start again and tell the person that this screen couldn't save their draft.
    RestartWithoutDraft,
}

impl Exit {
    /// The replacement alone gets the file name or the reason there is no file.
    pub fn restart_marker(self) -> Option<String> {
        match self {
            Self::Quit => None,
            Self::Restart => Some(Saved::restart_name()),
            Self::RestartWithoutDraft => Some(format!("draft-lost-{}", std::process::id())),
        }
    }
}

/// Zero denotes a terminal-only source build. A desktop can inspect this
/// without starting a service or opening a window.
pub const DESKTOP_PROTOCOL: u8 = if cfg!(feature = "desktop") { 1 } else { 0 };

#[derive(Debug, Clone)]
pub struct Options {
    /// The file that keeps the last screen and the unsent prompt. Without one, nothing is kept.
    pub saved: Option<PathBuf>,
    /// Only the process replacing this screen gets its restart marker.
    pub restart: Option<String>,
    /// The Rex block that shows this screen.
    pub block: Option<String>,
    pub depth: Depth,
    /// Names the terminal. What another one said about itself doesn't count here.
    pub terminal: String,
    /// The terminal may be asked whether it shows pictures.
    pub pictures: bool,
    /// Things may move by themselves.
    pub motion: bool,
    /// Finds out what is left to set up here, and does it.
    pub setup: Option<Arc<dyn Computer>>,
    /// The folder where the person typed `vapor`, for the next prompt.
    pub folder: Option<String>,
    /// Local checkout names for session badges.
    pub projects: Option<PathBuf>,
    /// Shared with the socket reader so a stopped terminal also stops the feed.
    pub feed: Option<FeedLimit>,
    /// Read the last 30 days only when someone opens usage details.
    pub usage_history: Option<fn() -> Option<HarnessQuotaHistory>>,
    /// Fetch only when the person opens Search OpenRouter.
    pub openrouter: Option<crate::openrouter::Load>,
    /// Fetch terms after the person chooses a paid model.
    pub openrouter_launch: Option<crate::openrouter::launch::Prepare>,
    /// Somebody may speak where they can type. The microphone opens only at their key.
    pub voice: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            saved: None,
            restart: None,
            block: None,
            depth: Depth::Full,
            terminal: String::new(),
            pictures: true,
            motion: false,
            setup: None,
            folder: None,
            projects: None,
            feed: None,
            usage_history: None,
            openrouter: None,
            openrouter_launch: None,
            voice: false,
        }
    }
}

impl Options {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let (term, program) = (var("TERM"), var("TERM_PROGRAM"));
        let depth = Depth::from_env();
        // A program between this one and the terminal shows the question as a title, and the
        // Mac's own terminal prints it.
        let deaf = ["TMUX", "STY"].iter().any(|name| !var(name).is_empty());
        Self {
            saved: None,
            restart: None,
            block: None,
            depth,
            pictures: depth == Depth::Full && !deaf && program != "Apple_Terminal",
            motion: var("VAPOR_REDUCE_MOTION").is_empty(),
            terminal: format!("{program} {term}"),
            setup: None,
            folder: None,
            projects: vapor_os::paths::local_client_home().map(|home| home.join("src")),
            feed: None,
            usage_history: None,
            openrouter: None,
            openrouter_launch: None,
            voice: true,
        }
    }
}

/// What reaches the loop.
#[derive(Debug)]
pub enum Event {
    #[cfg(feature = "desktop")]
    Desktop(Box<screen::desktop::Message>),
    /// What the person typed, and what the terminal answered.
    Bytes(Instant, Vec<u8>),
    Resized,
    /// The desktop changed its accessibility setting while the window was open.
    ReduceMotion(bool),
    /// The terminal is gone, or this signal asks the program to end.
    End(Option<i32>),
    /// From the daemon. The number says which opening of the feed it belongs to.
    Daemon(u64, FromDaemon),
    /// A background reader finished, so the screen can show its answer.
    Learned,
    /// The system couldn't open GitHub. Offer the terminal command instead.
    BugFailed,
    /// The result of an explicit Open in the link preview.
    LinkOpened(u64, bool),
}

/// One reader, started on the first Tab in a path. A slow mount must never
/// hold up a frame or keep the screen from closing.
#[derive(Debug, Clone)]
pub(crate) struct FolderReader {
    wake: Sender<Event>,
    check: Option<SyncSender<()>>,
    next: Arc<Mutex<Option<Lookup>>>,
}

#[derive(Debug)]
struct Lookup {
    path: String,
    answer: Weak<OnceLock<String>>,
}

impl FolderReader {
    pub(crate) fn new(wake: Sender<Event>) -> Self {
        Self {
            wake,
            check: None,
            next: Arc::default(),
        }
    }

    /// The names of the files in this folder, read on a thread of their own.
    pub(crate) fn files(&self, folder: &str) -> Files {
        Files::with_wake(folder, self.wake.clone())
    }

    pub(crate) fn lookup(&mut self, path: String) -> Arc<OnceLock<String>> {
        let check = self.check.get_or_insert_with(|| {
            let (send, jobs) = sync_channel(1);
            let wake = self.wake.clone();
            let next = self.next.clone();
            thread::spawn(move || {
                for () in jobs {
                    let job = next.lock().unwrap().take();
                    let Some(job) = job else { continue };
                    let rest = folder_suffix(&job.path).unwrap_or_default();
                    if let Some(answer) = job.answer.upgrade() {
                        let _ = answer.set(rest);
                        let _ = wake.send(Event::Learned);
                    }
                }
            });
            send
        });
        // A single wake is enough. Only the last path still matters.
        let answer = Arc::new(OnceLock::new());
        *self.next.lock().unwrap() = Some(Lookup {
            path,
            answer: Arc::downgrade(&answer),
        });
        let _ = check.try_send(());
        answer
    }
}

/// The rest of the name up to the first differing letter. A final slash
/// means there was only one match and the next Tab can look inside it.
fn folder_suffix(path: &str) -> Option<String> {
    let (parent, typed) = path.split_at(path.rfind('/')? + 1);
    let mut common: Option<String> = None;
    for entry in std::fs::read_dir(parent).ok()? {
        let entry = entry.ok()?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(typed) else {
            continue;
        };
        if (typed.is_empty() && name.starts_with('.')) || rest.chars().any(char::is_control) {
            continue;
        }
        let kind = entry.file_type().ok()?;
        if !(kind.is_dir() || kind.is_symlink() && entry.path().is_dir()) {
            continue;
        }
        if let Some(prefix) = &mut common {
            let shared = prefix
                .bytes()
                .zip(rest.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            prefix.truncate(prefix.floor_char_boundary(shared));
            if prefix.is_empty() {
                break;
            }
        } else {
            common = Some(format!("{rest}/"));
        }
    }
    common
}

impl Event {
    /// Stamp the read before copying it into the loop's channel.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self::Bytes(Instant::now(), bytes.into())
    }
}

/// What shows the screen: a terminal, a Rex block, or a test.
pub trait Host {
    /// An ordinary terminal and a Rex block have no desktop channel.
    #[cfg(feature = "desktop")]
    fn desktop(&self) -> Option<(std::fs::File, std::fs::File)> {
        None
    }

    /// Starts to send input and sizes to the loop, on another thread.
    fn listen(&mut self, into: Sender<Event>);
    fn size(&self) -> io::Result<Size>;
    /// Writes one whole frame.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Hands a text for the clipboard to the window around the terminal. False without one that
    /// takes it.
    fn copy_to_window(&mut self, _text: &str) -> io::Result<bool> {
        Ok(false)
    }
    /// Gives the screen to the person's editor, and returns the text that it saved, or words
    /// that say why there is none.
    fn edit(&mut self, text: &str) -> Result<String, String>;
}

/// Shows the screen until the person quits. It blocks, and it needs no async runtime.
pub fn run(link: Box<dyn Link>, options: Options) -> io::Result<Exit> {
    let mut tty = Tty::open()?;
    let ended = drive(&mut tty, &*link, &options);
    // A cancelled write can end the loop before it hears the signal from the listener.
    let ended = tty
        .signal()
        .map_or(ended, |signal| Ok(Ended::Signal(signal)));
    drop(tty);
    match ended? {
        Ended::Exit(exit) => Ok(exit),
        Ended::Signal(signal) => {
            terminal::end_with(signal)?;
            Ok(Exit::Quit)
        }
        Ended::HungUp => Ok(Exit::Quit),
    }
}

/// How the loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    Exit(Exit),
    Signal(i32),
    HungUp,
}

/// The terminal's text color and background, in case the person changes them.
const ASK_COLORS: &str = "\x1b]10;?\x1b\\\x1b]11;?\x1b\\";
/// A lone Esc after this long is the Esc key.
const ESC: u64 = 30;
/// Recover the text if the end of a paste hasn't arrived after this much silence.
const PASTE: u64 = 10_000;
/// Input that arrives together is drawn together, but never later than this.
const TOGETHER: u64 = 8;
/// How long the screen may differ from what is kept on disk.
const KEEP: u64 = 2_000;

/// Runs the screen on any host.
pub fn drive(host: &mut dyn Host, link: &dyn Link, options: &Options) -> io::Result<Ended> {
    drive_by(&Real(Instant::now()), host, link, options)
}

fn drive_by(
    clock: &dyn Clock,
    host: &mut dyn Host,
    link: &dyn Link,
    options: &Options,
) -> io::Result<Ended> {
    thread::scope(|scope| drive_loop(scope, clock, host, link, options))
}

struct Save {
    screen: Saved,
    active: bool,
    start: Option<(u64, HomeRequest)>,
}

/// Compare one read of the terminal at a time. A quit key, a moving cursor,
/// or a daemon update must not make an older draft the newest one.
struct Edits {
    at: u64,
    active: bool,
}

impl Edits {
    /// A thread has something new. What somebody says is an edit, like what they type. True when
    /// there is something to save.
    fn learned(&mut self, screen: &mut Screen, ms: u64) -> bool {
        let before = screen.is_busy().then(|| screen.saved_parts());
        screen.learned(ms);
        before.is_some_and(|before| self.note(before, screen, Instant::now()))
    }

    /// The screen closes. The words that somebody read there stay in the text, although the voice
    /// hasn't confirmed them yet.
    fn hush(&mut self, screen: &mut Screen) {
        let before = screen.is_busy().then(|| screen.saved_parts());
        screen.close_voice();
        if let Some(before) = before {
            self.note(before, screen, Instant::now());
        }
    }

    /// True when something has changed.
    fn note(
        &mut self,
        before: serde_json::Map<String, serde_json::Value>,
        screen: &Screen,
        at: Instant,
    ) -> bool {
        let after = screen.saved_parts();
        if before == after {
            return false;
        }
        self.active = true;
        let (Some(old), Some(new)) = (before.get("prompt"), after.get("prompt")) else {
            return true;
        };
        if old["field"]["text"] != new["field"]["text"]
            || old["pick"] != new["pick"]
            || old["pending"] != new["pending"]
            || old["openrouter_queue"] != new["openrouter_queue"]
        {
            // The two processes have different start times. Count from the read,
            // even when the drawing thread was still waiting for the terminal.
            let time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let nanos = time.saturating_sub(at.elapsed()).as_nanos();
            self.at = self
                .at
                .saturating_add(1)
                .max(u64::try_from(nanos).unwrap_or(u64::MAX));
        }
        true
    }

    fn save(&self, mut screen: Saved, start: Option<(u64, HomeRequest)>) -> Save {
        screen.edited = self.at;
        if !self.active {
            // The first picture can be useful even before anyone types.
            screen.parts.clear();
        }
        Save {
            screen,
            active: self.active,
            start,
        }
    }
}

/// One writer orders regular saves, starts, and the last save on exit. A newer draft
/// can replace an older one, but a start must reach disk before it reaches the daemon.
fn keep(path: PathBuf, saves: Receiver<Save>, link: &dyn Link, replies: Sender<FromDaemon>) {
    Saved::remove_stale_restarts(&path);
    while let Ok(mut save) = saves.recv() {
        while save.start.is_none()
            && let Ok(newer) = saves.try_recv()
        {
            save = newer;
        }
        let written = save.screen.store(&path, save.active);
        if let Some((number, request)) = save.start {
            if written.is_ok() {
                link.ask(number, request, replies.clone());
            } else {
                let reply = HomeReply::Refused {
                    why: Refusal::Failed,
                    say: "Vapor couldn't save the prompt, so it didn't send it.".into(),
                };
                let _ = replies.send(FromDaemon::Reply(number, reply));
            }
        }
    }
}

fn drive_loop<'a>(
    scope: &'a thread::Scope<'a, '_>,
    clock: &dyn Clock,
    host: &mut dyn Host,
    link: &'a dyn Link,
    options: &Options,
) -> io::Result<Ended> {
    raise_priority();
    let tell_time = |screen: &mut Screen| {
        let (now, utc_offset) = clock.wall();
        screen.clock(now, utc_offset);
    };
    let saved = options.saved.as_deref().and_then(|path| {
        options
            .restart
            .as_deref()
            .and_then(|name| Saved::take_restart(path, name))
            .or_else(|| Saved::read(path))
    });
    let mut edits = Edits {
        at: saved.as_ref().map_or(0, |s| s.edited),
        active: false,
    };
    let look = saved.as_ref().and_then(|s| s.look.clone());
    let look = look.filter(|l| l.terminal == options.terminal);
    let mut own = Own {
        ink: look.as_ref().and_then(|l| l.colors).map(|c| c.ink),
        paper: look.as_ref().and_then(|l| l.colors).map(|c| c.paper),
        pictures: options.pictures && look.is_some_and(|l| l.pictures),
    };
    let mut motion = options.motion && !vapor_os::terminal::desktop_reduces_motion();
    let mut painter = Painter::new(own.theme(options));
    painter.theme.motion = motion;
    let (into, events) = channel();
    let mut prompt = match options.folder.clone() {
        Some(folder) => Prompt::opened_in(TypedIn {
            folder,
            at: clock.wall().0,
        }),
        None => Prompt::default(),
    };
    prompt.reader = Some(FolderReader::new(into.clone()));
    prompt.projects = crate::projects::Catalog::new(into.clone());
    prompt.openrouter.source = options.openrouter.map(|load| (load, into.clone()));
    prompt.paid.source = options.openrouter_launch.map(|load| (load, into.clone()));
    // Each field has a voice of its own, because a voice gives every word only once.
    let voice = || {
        let into = into.clone();
        Voice::new(move || drop(into.send(Event::Learned)))
    };
    if options.voice {
        prompt = prompt.with_voice(voice(), motion);
    }
    let mut parts = screen::with_prompt(prompt);
    if let Some(src) = &options.projects {
        parts[Which::Sessions as usize] = Box::new(crate::sessions::Sessions::reading(
            src.clone(),
            into.clone(),
        ));
    }
    if options.voice {
        let queue = Queue::default().with_voice(voice(), motion);
        parts[Which::Queue as usize] = Box::new(queue);
    }
    if let Some(read) = options.usage_history {
        parts[Which::Usage as usize] =
            Box::new(crate::usage::Usage::with_history(read, into.clone()));
    }
    if let Some(computer) = options.setup.clone() {
        let into = into.clone();
        let wake = move || drop(into.send(Event::Learned));
        parts[Which::Setup as usize] = Box::new(FirstRun::new(computer, wake));
    }
    let mut screen = Screen::new(parts, saved, options.block.clone());
    if options.voice {
        screen.reply_voice(voice(), motion);
    }
    screen.show_pictures(painter.theme.draws());
    if options.restart.is_some() && options.restart == Exit::RestartWithoutDraft.restart_marker() {
        screen.draft_lost();
    }
    let mut rows = resize(host, &mut screen, &mut painter)?;
    tell_time(&mut screen);
    // Input can arrive while even the first write waits for the terminal.
    #[cfg(feature = "desktop")]
    let mut desktop = screen::desktop::Desktop::new(host.desktop(), into.clone());
    host.listen(into.clone());
    // The first frame comes from the last run, before anything can answer.
    if let Err(e) = host.write(painter.draw(screen.prepare(), rows, 0).as_bytes()) {
        return gone(e);
    }
    #[cfg(feature = "desktop")]
    desktop.update(&mut screen);
    #[cfg(feature = "desktop")]
    let shown = desktop.shown();
    #[cfg(not(feature = "desktop"))]
    let shown = true;
    if shown {
        screen.shown(clock.ms());
    }

    host.write(ASK_COLORS.as_bytes())?;
    if options.pictures {
        host.write(pictures::ASK.as_bytes())?;
    }
    let mut feed = Feed::new(into.clone(), options.feed.clone().unwrap_or_default());
    feed.open(link);
    let (replies, answered) = channel();
    forward(answered, into.clone(), None);
    let keeper = options.saved.clone().map(|path| {
        let (into, saves) = channel();
        let replies = replies.clone();
        scope.spawn(move || keep(path, saves, link, replies));
        into
    });
    let mut starting = None;

    let mut restart = false;
    let mut restart_due = None;
    let mut parser = Parser::default();
    let mut parser_due = None;
    let mut waiting_for_paste = false;
    let mut arrived = 0;
    let mut read_at = Instant::now();
    let mut keep_due: Option<u64> = None;
    // One driver on the original Home thread. Only the current operation
    // can consume an event or perform an effect. Blood has no callback into
    // this host, no competing queue, and no borrowed data across steps.
    use vapor_core::turn::Step;
    let mut step = Step::Schedule;
    let (mut due, mut drawn_by, mut ms) = (0, 0, 0);
    let mut event = None;
    let mut inputs = Vec::new();
    let mut effects = Vec::<Effect>::new().into_iter();
    let (mut started, mut flash, mut copied) = (false, None, None::<String>);
    let mut ended = 'ended: loop {
        step = match step {
            Step::Schedule => {
                let changes = clock.begins(screen.changes_at());
                let timers = [
                    screen.wake_at(),
                    #[cfg(feature = "desktop")]
                    desktop.wake_at(clock.ms()),
                    screen.reply_due(),
                    parser_due,
                    keep_due,
                    restart_due,
                ]
                .into_iter();
                due = timers.flatten().fold(changes, u64::min);
                step.done()
            }
            Step::Wait => {
                let wake = painter.wake_at().map_or(due, |step| step.min(due));
                #[cfg(feature = "desktop")]
                let wake = if desktop.shown() { wake } else { due };
                let Ok(heard) = clock.wait(&events, wake) else {
                    break Ended::HungUp;
                };
                event = heard;
                ms = clock.ms();
                step.timed(event.is_some(), ms, due)
            }
            Step::Animate => {
                if let Err(e) = host.write(painter.step(ms).as_bytes()) {
                    break gone(e)?;
                }
                step.done()
            }
            Step::Begin => {
                tell_time(&mut screen);
                drawn_by = clock.ms().saturating_add(TOGETHER);
                step.observed(event.is_some())
            }
            Step::Gather => {
                event = events.try_recv().ok();
                step.observed(event.is_some())
            }
            Step::Dispatch => {
                let Some(heard) = event.take() else {
                    break Ended::HungUp;
                };
                let ms = clock.ms();
                let mut first = None;
                match heard {
                    #[cfg(feature = "desktop")]
                    Event::Desktop(message) => {
                        let before = keeper.as_ref().map(|_| screen.saved_parts());
                        let at = desktop.handle(&mut screen, *message, ms);
                        if let Some(before) = before
                            && edits.note(before, &screen, at)
                        {
                            keep_due = keep_due.or(Some(ms + KEEP));
                        }
                    }
                    Event::Bytes(at, bytes) => {
                        read_at = at;
                        arrived = clock.arrived(at);
                        // A split arrow can finish just before a new paste in the same read.
                        screen.track_paste(parser.continues_paste(&bytes));
                        first = Some(parser.feed_at(&bytes, &mut inputs, arrived));
                        waiting_for_paste = parser.wait_for_paste(&bytes);
                        parser_due = parser
                            .waiting()
                            .then_some(ms + if waiting_for_paste { PASTE } else { ESC });
                        screen.more_comes(parser.waiting());
                    }
                    Event::ReduceMotion(reduced) => {
                        motion = options.motion && !reduced;
                        screen.set_motion(motion);
                    }
                    Event::Resized => {
                        rows = resize(host, &mut screen, &mut painter)?;
                        // In Rex this may be another device that took over, with other colors.
                        host.write(ASK_COLORS.as_bytes())?;
                    }
                    Event::Daemon(opened, _) if !feed.accept(opened) => {}
                    Event::Daemon(_, from) => {
                        if matches!(&from, FromDaemon::Reply(number, _) if starting == Some(*number))
                        {
                            starting = None;
                            keep_due = Some(ms);
                        }
                        let transient =
                            matches!(&from, FromDaemon::Reply(n, _) if screen.ephemeral(*n));
                        screen.daemon(from, ms);
                        if !transient {
                            keep_due = keep_due.or(Some(ms + KEEP));
                        }
                    }
                    Event::BugFailed => screen.bug_failed(),
                    Event::LinkOpened(id, ok) => screen.link_opened(id, ok),
                    Event::Learned => {
                        if edits.learned(&mut screen, ms) {
                            keep_due = keep_due.or(Some(ms + KEEP));
                        }
                    }
                    Event::End(signal) => {
                        break 'ended signal.map_or(Ended::HungUp, Ended::Signal);
                    }
                }
                let mut before = None;
                let mut batch = inputs.drain(..).peekable();
                while let Some(input) = batch.next() {
                    let arrived = first.take().unwrap_or(arrived);
                    match input {
                        Input::Ink(color) => own.ink = Some(color),
                        Input::Paper(color) => own.paper = Some(color),
                        Input::NewColors => host.write(ASK_COLORS.as_bytes())?,
                        Input::Pictures => own.pictures = options.pictures,
                        #[cfg(feature = "desktop")]
                        _ if !desktop.shown() => {}
                        input => {
                            // Where the pointer or the person is doesn't matter for the next start.
                            if !matches!(
                                input,
                                Input::Point { .. } | Input::Drag { .. } | Input::Focus(_)
                            ) {
                                keep_due = keep_due.or(Some(ms + KEEP));
                                if keeper.is_some() && !matches!(input, Input::Wheel { .. }) {
                                    before.get_or_insert_with(|| screen.saved_parts());
                                }
                            }
                            screen.input_with(input, ms, arrived, &mut batch);
                        }
                    }
                }
                // A key earlier in this same read may have opened the editor.
                screen.track_paste(parser.continues_paste(&[]));
                if let Some(before) = before {
                    edits.note(before, &screen, read_at);
                }
                painter.theme = own.theme(options);
                screen.show_pictures(painter.theme.draws());
                step.timed(false, ms, drawn_by)
            }
            Step::Settle => {
                ms = clock.ms();
                if parser_due.is_some_and(|due| ms >= due) {
                    parser_due = None;
                    parser.settle_after_pause(&mut inputs, screen.paste_stopped());
                    screen.more_comes(parser.waiting());
                    let before = keeper.as_ref().map(|_| screen.saved_parts());
                    for input in inputs.drain(..) {
                        #[cfg(feature = "desktop")]
                        if !desktop.shown() {
                            continue;
                        }
                        keep_due = keep_due.or(Some(ms + KEEP));
                        // A separate Escape has already cancelled the paste. After silence
                        // alone, its next line could still arrive as a key.
                        let input = match input {
                            Input::Paste(text) if waiting_for_paste => Input::PasteStopped(text),
                            other => other,
                        };
                        screen.input_at(input, ms, arrived);
                    }
                    if let Some(before) = before {
                        edits.note(before, &screen, read_at);
                    }
                }
                screen.settle(ms);
                started = false;
                flash = None;
                step.done()
            }
            Step::Prepare => {
                // Only the active presentation can choose what to watch.
                #[cfg(feature = "desktop")]
                desktop.prepare(&mut screen);
                #[cfg(not(feature = "desktop"))]
                screen.prepare();
                effects = screen.effects().into_iter();
                step.observed(effects.len() > 0)
            }
            Step::Effect => {
                let Some(effect) = effects.next() else {
                    break Ended::HungUp;
                };
                match effect {
                    Effect::Ask(number, request) => {
                        if let Some(into) = &keeper
                            && matches!(
                                request,
                                HomeRequest::Start { .. }
                                    | HomeRequest::StartInProject { .. }
                                    | HomeRequest::StartOpenRouter { .. }
                            )
                        {
                            starting = Some(number);
                            keep_due = None;
                            edits.active = true;
                            let _ = into.send(
                                edits.save(screen.save(own.look(options)), Some((number, request))),
                            );
                        } else {
                            link.ask(number, request, replies.clone());
                        }
                    }
                    Effect::Reopen => feed.open(link),
                    Effect::Bug => {
                        let computer = options.setup.clone();
                        let into = into.clone();
                        std::thread::spawn(move || {
                            let page = crate::first_run::Program::BugReport;
                            if !computer.is_some_and(|host| host.show_page(page).is_ok()) {
                                let _ = into.send(Event::BugFailed);
                            }
                        });
                    }
                    Effect::OpenLink(id, address) => {
                        let computer = options.setup.clone();
                        let into = into.clone();
                        let started = thread::Builder::new().spawn(move || {
                            let ok = computer.is_some_and(|host| host.show_link(&address).is_ok());
                            let _ = into.send(Event::LinkOpened(id, ok));
                        });
                        if started.is_err() {
                            screen.link_opened(id, false);
                        }
                    }
                    Effect::Edit(part, text) => {
                        let text = host.edit(&text);
                        tell_time(&mut screen);
                        rows = resize(host, &mut screen, &mut painter)?;
                        let before = keeper.as_ref().map(|_| screen.saved_parts());
                        screen.edited(part, text);
                        if let Some(before) = before {
                            edits.note(before, &screen, Instant::now());
                        }
                    }
                    Effect::Started => started = true,
                    Effect::Flash(from, cells) => flash = Some((from, cells)),
                    Effect::Copy(text) => copied = Some(text),
                    Effect::End(Exit::Restart) => restart = true,
                    Effect::End(exit) => {
                        // Somebody can copy and quit before the next frame.
                        if let Some(text) = copied {
                            let _ = copy(host, &text);
                        }
                        break 'ended Ended::Exit(exit);
                    }
                }
                step.observed(effects.len() > 0)
            }
            Step::Reconcile => {
                // The parser owns the start of a paste. The field can hold
                // a stopped paste while its closing marker is still coming.
                restart_due = None;
                Step::restart(
                    restart,
                    parser.waiting(),
                    screen.paste_stopped(),
                    ms,
                    if restart { screen.restart_at() } else { 0 },
                )
            }
            Step::Defer => {
                restart_due = Some(screen.restart_at());
                step.done()
            }
            Step::Restart => {
                if let Some(text) = &copied {
                    let _ = copy(host, text);
                }
                break Ended::Exit(Exit::Restart);
            }
            Step::Checkpoint => step.timed(keep_due.is_some(), ms, keep_due.unwrap_or(0)),
            Step::Save => {
                keep_due = None;
                if let Some(into) = &keeper {
                    let _ = into.send(edits.save(screen.save(own.look(options)), None));
                }
                step.done()
            }
            Step::Project => {
                #[cfg(feature = "desktop")]
                desktop.update(&mut screen);
                #[cfg(feature = "desktop")]
                let paint = desktop.terminal();
                #[cfg(not(feature = "desktop"))]
                let paint = true;
                step.observed(paint)
            }
            Step::Paint => {
                painter.elsewhere = screen.elsewhere();
                painter.theme.motion = motion && screen.connected();
                let mut bytes = screen.paint(&mut painter, rows, ms);
                if started {
                    bytes += &painter.ripple(ms);
                } else if let Some((from, cells)) = flash {
                    bytes += &painter.flash(from, cells, ms);
                }
                if !bytes.is_empty()
                    && let Err(e) = host.write(bytes.as_bytes())
                {
                    break gone(e)?;
                }
                #[cfg(feature = "desktop")]
                let shown = desktop.shown();
                step.observed(shown)
            }
            Step::Receipt => {
                screen.shown(clock.ms());
                step.done()
            }
            Step::Publish => {
                feed.drawn(link, &mut screen);
                // Keep the frame terminator last in its write so Tty can recover an interrupted frame.
                if let Some(text) = copied.take()
                    && let Err(e) = copy(host, &text)
                {
                    break gone(e)?;
                }
                // A request can change even when no cells did.
                if let Some(report) = screen.rex_report(clock.ms())
                    && let Err(e) = host.write(report.as_bytes())
                {
                    break gone(e)?;
                }
                step.done()
            }
            // An invalid transition may never dispatch a request. Follow
            // the same cleanup and last-draft path as a closed host.
            Step::Stop => break Ended::HungUp,
        };
    };
    let mut last = painter.close();
    if let Some(clear) = screen.rex_needs.update(&[], clock.ms()) {
        last.push_str(&clear);
    }
    if ended == Ended::Exit(Exit::Restart) {
        // A terminal without an alternate screen would leave the old setup buttons
        // under the new program's question about restarting the service.
        last.push_str("\x1b[2J\x1b[H");
    }
    let _ = host.write(last.as_bytes());
    if let Some(into) = keeper {
        edits.hush(&mut screen);
        let mut last = screen.save(own.look(options));
        if ended == Ended::Exit(Exit::Restart)
            && let Some(path) = &options.saved
        {
            // The shared prompt may already belong to another screen. Hand
            // off our own state even when the person only moved the cursor.
            last.edited = edits.at;
            // Returning the write error here would close the pane in Rex.
            if last.write_restart(path).is_err() && last.has_draft() {
                ended = Ended::Exit(Exit::RestartWithoutDraft);
            }
        }
        let _ = into.send(edits.save(last, None));
    }
    Ok(ended)
}

/// Asks the terminal to put this on the clipboard of the computer that it runs on, which is the
/// person's own, also over SSH. The Linux window does it itself.
fn copy(host: &mut dyn Host, text: &str) -> io::Result<()> {
    if host.copy_to_window(text)? {
        return Ok(());
    }
    let request = format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(text));
    host.write(request.as_bytes())
}

/// A terminal that closed is a normal end. Any other failure is an error.
fn gone(error: io::Error) -> io::Result<Ended> {
    match error.kind() {
        io::ErrorKind::BrokenPipe | io::ErrorKind::NotConnected => Ok(Ended::HungUp),
        // What a terminal without its window answers.
        _ if error.raw_os_error() == Some(5) => Ok(Ended::HungUp),
        _ => Err(error),
    }
}

/// Tells the screen its size, and returns the number of rows.
fn resize(host: &dyn Host, screen: &mut Screen, painter: &mut Painter) -> io::Result<u16> {
    let size = host.size()?;
    painter.resize(size);
    // Some terminals report nothing until they have drawn their window.
    let (cols, rows) = match (size.cols, size.rows) {
        (0, _) | (_, 0) => (80, 24),
        size => size,
    };
    screen.resize(cols, rows);
    Ok(rows)
}

/// What the terminal said about itself. It answers one question after the other.
struct Own {
    ink: Option<Rgb>,
    paper: Option<Rgb>,
    pictures: bool,
}

impl Own {
    fn colors(&self) -> Option<Colors> {
        let (ink, paper) = (self.ink?, self.paper?);
        Some(Colors { ink, paper })
    }

    fn theme(&self, options: &Options) -> Theme {
        Theme {
            colors: self.colors(),
            depth: options.depth,
            pictures: self.pictures,
            motion: options.motion,
        }
    }

    fn look(&self, options: &Options) -> Option<SavedLook> {
        Some(SavedLook {
            terminal: options.terminal.clone(),
            colors: Some(self.colors()?),
            pictures: self.pictures,
        })
    }
}

/// Where the loop gets the time, and where it sleeps. A test lets the time pass itself.
trait Clock {
    /// Milliseconds since the start.
    fn ms(&self) -> u64;
    /// When the listener read the input, on the same clock.
    fn arrived(&self, at: Instant) -> u64;
    /// The time on the wall, and what to add to it for the hour here.
    fn wall(&self) -> (Secs, i32);
    /// When this second of the time on the wall begins, on the same clock as [`Clock::ms`].
    fn begins(&self, second: Secs) -> u64;
    /// Sleeps until an event comes, or until this time.
    fn wait(&self, events: &Receiver<Event>, until: u64) -> Result<Option<Event>, ()>;
}

struct Real(Instant);

impl Clock for Real {
    fn ms(&self) -> u64 {
        self.arrived(Instant::now())
    }

    fn arrived(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.0).as_millis()).unwrap_or(u64::MAX)
    }

    fn wall(&self) -> (Secs, i32) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        (now, terminal::utc_offset(now).unwrap_or(0))
    }

    fn begins(&self, second: Secs) -> u64 {
        let begins = UNIX_EPOCH + Duration::from_secs(second);
        let wait = begins.duration_since(SystemTime::now()).unwrap_or_default();
        // A wait of whole milliseconds ends in the second before.
        let wait = u64::try_from(wait.as_millis() + 1).unwrap_or(u64::MAX);
        self.ms().saturating_add(wait)
    }

    fn wait(&self, events: &Receiver<Event>, until: u64) -> Result<Option<Event>, ()> {
        let long = Duration::from_millis(until.saturating_sub(self.ms()));
        match events.recv_timeout(long) {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

/// At twenty updates per second this also covers the pause after a key.
const BACKLOG: u64 = 12;

#[derive(Debug, Default)]
struct Progress {
    opened: u64,
    drawn: u64,
    full: bool,
}

/// The socket and the forwarding thread count the same messages. Neither can get
/// more than one backlog ahead of the last frame, even if the other thread stops.
#[derive(Clone, Debug, Default)]
pub struct FeedLimit(Arc<Mutex<Progress>>);

impl FeedLimit {
    pub fn reader(&self) -> FeedReader {
        FeedReader {
            limit: self.clone(),
            opened: self.0.lock().unwrap().opened,
            sent: 0,
        }
    }
}

pub struct FeedReader {
    limit: FeedLimit,
    opened: u64,
    sent: u64,
}

impl FeedReader {
    /// Stop reading on overflow. The screen will ask for a new snapshot when it catches up.
    pub fn admit(&mut self) -> bool {
        let mut progress = self.limit.0.lock().unwrap();
        if progress.opened != self.opened {
            return false;
        }
        if self.sent >= progress.drawn + BACKLOG {
            progress.full = true;
            return false;
        }
        self.sent += 1;
        true
    }
}

struct Feed {
    limit: FeedLimit,
    opened: u64,
    seen: u64,
    into: Sender<Event>,
}

impl Feed {
    fn new(into: Sender<Event>, limit: FeedLimit) -> Self {
        Self {
            into,
            limit,
            opened: 0,
            seen: 0,
        }
    }

    fn open(&mut self, link: &dyn Link) {
        self.opened += 1;
        self.seen = 0;
        *self.limit.0.lock().unwrap() = Progress {
            opened: self.opened,
            ..Progress::default()
        };
        let (into, from) = channel();
        link.listen(into);
        forward(from, self.into.clone(), Some(self.limit.reader()));
    }

    fn accept(&mut self, opened: u64) -> bool {
        if opened == 0 {
            return true; // Replies are independent of the feed.
        }
        if opened != self.opened {
            return false;
        }
        self.seen += 1;
        true
    }

    fn drawn(&mut self, link: &dyn Link, screen: &mut Screen) {
        // [queue.first] Only unconsumed events use the backlog. A focus
        // check scheduled for later can outlast many complete frames.
        if screen.holds_feed_events() {
            return;
        }
        let mut progress = self.limit.0.lock().unwrap();
        if !progress.full {
            progress.drawn = self.seen;
        } else if self.seen == progress.drawn + BACKLOG {
            // Drain this opening before another one can fill the queue.
            drop(progress);
            screen.missed_feed();
            self.open(link);
        }
    }
}

/// Passes the daemon's messages into the loop's one channel. It ends with the loop, or when
/// a newer feed took its place.
fn forward(from: Receiver<FromDaemon>, into: Sender<Event>, mut reader: Option<FeedReader>) {
    thread::spawn(move || {
        raise_priority();
        let number = reader.as_ref().map_or(0, |r| r.opened);
        for message in from {
            if reader.as_mut().is_some_and(|r| !r.admit())
                || into.send(Event::Daemon(number, message)).is_err()
            {
                return;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt;
    use crate::sample;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use vapor_proto::home::{Home, HomeChange, HomeEvent, HomeReply, HomeRequest};
    use vapor_vt::VtScreen;

    mod needs;

    /// Shows the screen to a test.
    struct Paper<'a> {
        listening: Sender<Sender<Event>>,
        written: Sender<String>,
        gone: bool,
        blocked: Option<(&'a Cell<u64>, &'a [u64])>,
    }

    impl Host for Paper<'_> {
        fn listen(&mut self, into: Sender<Event>) {
            self.listening.send(into).unwrap();
        }

        fn size(&self) -> io::Result<Size> {
            Ok(Size {
                cols: 80,
                rows: 24,
                width: 0,
                height: 0,
            })
        }

        fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.gone {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            if let Some((ms, starts)) = self.blocked
                && starts.contains(&ms.get())
            {
                ms.set(ms.get() + 500);
            }
            let _ = self
                .written
                .send(String::from_utf8(bytes.to_vec()).unwrap());
            Ok(())
        }

        fn edit(&mut self, text: &str) -> Result<String, String> {
            Ok(text.to_owned())
        }
    }

    /// Hands every feed that is opened to a test.
    struct Feeds {
        opened: Sender<Sender<FromDaemon>>,
        requests: Mutex<Vec<HomeRequest>>,
        saved: Option<PathBuf>,
    }

    impl Feeds {
        fn new(opened: Sender<Sender<FromDaemon>>) -> Self {
            Self {
                opened,
                requests: Mutex::default(),
                saved: None,
            }
        }
    }

    impl Link for Feeds {
        fn listen(&self, into: Sender<FromDaemon>) {
            self.opened.send(into).unwrap();
        }

        fn ask(&self, _number: u64, request: HomeRequest, _into: Sender<FromDaemon>) {
            if let Some(path) = &self.saved
                && matches!(
                    request,
                    HomeRequest::Start { .. } | HomeRequest::StartInProject { .. }
                )
            {
                let saved = Saved::read(path).unwrap();
                assert_eq!(
                    prompt::resume(&saved.parts["prompt"]),
                    Some(request.clone())
                );
            }
            self.requests.lock().unwrap().push(request);
        }
    }

    struct Show {
        input: Sender<Event>,
        feeds: Receiver<Sender<FromDaemon>>,
        written: Receiver<String>,
        ended: thread::JoinHandle<io::Result<Ended>>,
    }

    fn show(options: Options) -> Show {
        let ((listening, input), (written, read), (feed, feeds)) =
            (channel(), channel(), channel());
        let ended = thread::spawn(move || {
            let mut paper = Paper {
                listening,
                written,
                gone: false,
                blocked: None,
            };
            drive(&mut paper, &Feeds::new(feed), &options)
        });
        Show {
            input: input.recv().unwrap(),
            feeds,
            written: read,
            ended,
        }
    }

    impl Show {
        fn end(self, by: Event) -> (Ended, String) {
            self.input.send(by).unwrap();
            let ended = self.ended.join().unwrap().unwrap();
            (ended, self.written.iter().collect())
        }
    }

    fn change(version: u64) -> FromDaemon {
        FromDaemon::Event(HomeEvent::Change(Box::new(HomeChange {
            version,
            ..HomeChange::default()
        })))
    }

    #[test]
    fn a_full_feed_keeps_replies_and_reopens_once_the_screen_can_draw() {
        let (into, events) = channel();
        let (opened, feeds) = channel();
        let link = Feeds::new(opened);
        let mut feed = Feed::new(into.clone(), FeedLimit::default());
        feed.open(&link);
        let first = feeds.try_recv().unwrap();
        let mut reader = feed.limit.reader();
        let mut screen = Screen::new(screen::parts(), None, None);
        screen.input(Input::Paste("typing".into()), 100);
        let mut home = sample::quiet();
        let mut question = a_question().needs.remove(0);
        question.text = "Which file?".into();
        question.seen = "question-1".into();
        question.session = None;
        home.needs.push(question);
        assert!(reader.admit());
        first
            .send(FromDaemon::Event(HomeEvent::All(Box::new(home))))
            .unwrap();
        for version in 2..=BACKLOG {
            assert!(reader.admit());
            first.send(change(version)).unwrap();
        }
        assert!(!reader.admit());
        drop(first);
        let (answers, from) = channel();
        forward(from, into, None);
        answers.send(FromDaemon::Reply(7, HomeReply::Done)).unwrap();
        let next = || events.recv_timeout(Duration::from_secs(20)).unwrap();
        let mut replied = false;
        for _ in 0..=BACKLOG {
            match next() {
                Event::Daemon(0, FromDaemon::Reply(7, HomeReply::Done)) => replied = feed.accept(0),
                Event::Daemon(1, event @ FromDaemon::Event(_)) if feed.accept(1) => {
                    screen.daemon(event, 101)
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(replied);
        assert_eq!(feed.seen, BACKLOG);
        feed.drawn(&link, &mut screen);
        assert!(feeds.try_recv().is_err(), "changes still wait behind a key");
        screen.settle(1_000);
        let shows_question = |screen: &mut Screen| {
            screen.frame().rows.iter().any(|row| row.spots.iter().any(|spot| {
                matches!(&spot.what, crate::layout::What::Words(words, _) if words.as_str().contains("Which file?"))
            }))
        };
        assert!(shows_question(&mut screen));
        feed.drawn(&link, &mut screen);
        let new = feeds.try_recv().unwrap();
        // [queue.changed] No new frame has arrived. The dropped updates could
        // have withdrawn the question, so the screen must already redraw it.
        assert!(screen.wake_at().is_some_and(|due| due <= 1_000));
        assert!(!shows_question(&mut screen));
        assert!(!reader.admit(), "the previous feed is closed");
        assert!(!feed.accept(1));
        // A terminal that keeps up can read past the limit without another opening.
        let mut reader = feed.limit.reader();
        for version in 1..=2 * BACKLOG {
            assert!(reader.admit());
            new.send(change(version)).unwrap();
            let Event::Daemon(opened, _) = next() else {
                panic!("expected a feed event")
            };
            assert!(feed.accept(opened));
            feed.drawn(&link, &mut screen);
        }
        assert!(feeds.try_recv().is_err());
    }

    // [queue.first] A focus timer runs for six seconds. A terminal that
    // draws every request during that interval must keep its feed.
    #[test]
    fn a_future_focus_check_does_not_interrupt_an_observed_burst() {
        let (into, _) = channel();
        let (opened, _feeds) = channel();
        let link = Feeds::new(opened);
        let mut feed = Feed::new(into, FeedLimit::default());
        feed.open(&link);
        let mut reader = feed.limit.reader();
        let mut screen = Screen::new(screen::parts(), None, Some("sample".into()));
        let mut home = a_question();
        let question = home.needs.remove(0);
        let version = home.version;
        screen.resize(80, 30);
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        screen.frame();
        assert!(screen.rex_report(0).is_none());
        let mut needs = Vec::new();
        for i in 0..24 {
            let ms = 100 + i / 4 * 1000 + i % 4 * 200;
            let mut next = question.clone();
            next.id = format!("item-{i}");
            next.since += i / 4;
            next.seen = (question.since * 1_000 + ms).to_string();
            needs.push(next);
            assert!(reader.admit(), "stopped on observed request {i}");
            assert!(feed.accept(1));
            let delta = HomeChange {
                version: version + 1 + i,
                needs: Some(needs.clone()),
                ..Default::default()
            };
            screen.daemon(FromDaemon::Event(HomeEvent::Change(Box::new(delta))), ms);
            screen.effects();
            screen.frame();
            assert!(screen.wake_at().is_some(), "missing the focus timer");
            feed.drawn(&link, &mut screen);
            assert_eq!(screen.rex_report(ms).is_some(), i % 2 == 0);
        }
        assert_eq!(screen.rex_needs.waits.summary(67_000), Some([(12, 12); 2]));
        assert_eq!(screen.rex_needs.waits.lost, [0, 0]);
    }

    // [sessions.open] Polling a pinned question has no bearing on how
    // many feed events the terminal has consumed.
    #[test]
    fn session_detail_keeps_up_with_the_feed_while_waiting_for_a_question() {
        let (into, _) = channel();
        let (opened, _feeds) = channel();
        let link = Feeds::new(opened);
        let mut feed = Feed::new(into, FeedLimit::default());
        feed.open(&link);
        let mut reader = feed.limit.reader();
        let mut screen = Screen::new(screen::parts(), None, None);
        let home = sample::busy();
        screen.daemon(FromDaemon::Event(HomeEvent::All(Box::new(home))), 0);
        screen.resize(80, 30);
        screen.frame();
        screen.read_session("s1".into());
        screen.frame();
        for n in 1..=2 * BACKLOG {
            assert!(reader.admit(), "stopped on event {n}");
            assert!(feed.accept(1));
            screen.settle(n * 1_000);
            screen.effects();
            screen.frame();
            feed.drawn(&link, &mut screen);
        }
    }

    // One simulated minute at the daemon's 50 ms pace. Every session changes every time.
    const UPDATES: u64 = 60 * 20;

    fn unread_minute(limited: bool) -> Receiver<FromDaemon> {
        let (into, unread) = channel();
        let mut reader = FeedLimit::default().reader();
        let mut session = sample::busy().sessions.remove(0);
        session.state = vapor_proto::home::SessionState::Working;
        session.summary = "x".repeat(1024);
        let mut change = HomeChange {
            sessions: (0..40)
                .map(|i| {
                    session.id = format!("session-{i}");
                    session.clone()
                })
                .collect(),
            ..HomeChange::default()
        };
        for version in 1..=UPDATES {
            change.version = version;
            for session in &mut change.sessions {
                session.updated = version;
            }
            if !limited || reader.admit() {
                let event = HomeEvent::Change(Box::new(change.clone()));
                into.send(FromDaemon::Event(event)).unwrap();
            }
        }
        unread
    }

    #[test]
    fn forty_busy_sessions_cannot_fill_a_minute_of_unread_updates() {
        let mut bytes = 0;
        for message in unread_minute(true) {
            let FromDaemon::Event(HomeEvent::Change(change)) = message else {
                panic!("expected a change");
            };
            bytes += change
                .sessions
                .iter()
                .map(|s| s.summary.len())
                .sum::<usize>();
        }
        assert_eq!(bytes, 12 * 40 * 1024);
    }

    #[test]
    #[ignore = "Measures process memory in the lane's release build"]
    fn memory_for_a_minute_of_unread_updates() {
        let memory = || vapor_os::process::footprint_bytes(std::process::id()).unwrap();
        for (name, limited, expected) in [("bounded", true, BACKLOG), ("original", false, UPDATES)]
        {
            let before = memory();
            let unread = unread_minute(limited);
            let after = memory();
            assert_eq!(unread.into_iter().count() as u64, expected);
            println!(
                "PERF_METRIC home_unread_{name}_bytes={}",
                after.saturating_sub(before)
            );
        }
    }

    #[test]
    fn a_restart_clears_the_old_screen_before_the_next_program_prints() {
        let show = show(Options::default());
        let mut terminal = VtScreen::new(24, 80, 0);
        terminal.feed(show.written.recv().unwrap().as_bytes());
        assert!(!terminal.visible_lines().concat().trim().is_empty());

        let (ended, last) = show.end(Event::Daemon(1, FromDaemon::Restart));
        assert_eq!(ended, Ended::Exit(Exit::Restart));
        terminal.feed(last.as_bytes());
        assert!(terminal.visible_lines().concat().trim().is_empty());
        terminal.feed(b"Waiting for the service");
        assert_eq!(
            terminal.visible_lines().join("\n").trim_end(),
            "Waiting for the service"
        );
    }

    #[test]
    fn a_missed_change_opens_another_feed_and_the_old_one_stops_counting() {
        let folder = tempfile::tempdir().unwrap();
        let saved = folder.path().join("screen.json");
        let show = show(Options {
            saved: Some(saved.clone()),
            ..Options::default()
        });
        let all = |version| {
            let home = Home {
                version,
                ..sample::busy()
            };
            FromDaemon::Event(HomeEvent::All(Box::new(home)))
        };
        let first = show.feeds.recv().unwrap();
        first.send(all(1)).unwrap();
        first.send(change(5)).unwrap();
        let second = show.feeds.recv().unwrap();
        second.send(all(7)).unwrap();
        // The first one is closed, or what it sends doesn't count.
        while first.send(all(3)).is_ok() {
            thread::yield_now();
        }
        second.send(change(8)).unwrap();
        second.send(FromDaemon::Restart).unwrap();
        let ended = show.ended.join().unwrap().unwrap();
        assert_eq!(ended, Ended::Exit(Exit::Restart));
        assert!(show.feeds.try_recv().is_err(), "nothing else was missed");
        let kept = Saved::read(&saved).unwrap().home.unwrap();
        assert_eq!(kept.version, 8);
    }

    // [screen.restart]
    #[test]
    fn the_last_edit_wins_even_when_an_older_screen_closes_last() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("screen.json");
        let options = Options {
            saved: Some(path.clone()),
            ..Options::default()
        };
        let open = || show(options.clone());
        let idle = open();
        let older = open();
        let newer = open();
        let last = open();
        // Give the reads distinct times even if the threads process them in reverse.
        let now = Instant::now();
        let type_at = |screen: &Show, ago, text: &str| {
            let at = now - Duration::from_secs(ago);
            screen
                .input
                .send(Event::Bytes(at, text.as_bytes().to_vec()))
                .unwrap();
        };
        type_at(&older, 2, "first");
        type_at(&newer, 1, "second");
        newer.end(Event::End(None));
        let kept = std::fs::read(&path).unwrap();
        assert_eq!(
            Saved::read(&path).unwrap().parts["prompt"]["field"]["text"],
            "second"
        );
        type_at(&older, 0, "\x1b[D");
        older.end(Event::End(Some(15)));
        assert_eq!(std::fs::read(&path).unwrap(), kept);
        idle.input
            .send(Event::Daemon(
                1,
                FromDaemon::Event(HomeEvent::All(Box::new(sample::busy()))),
            ))
            .unwrap();
        idle.end(Event::End(None));
        assert_eq!(std::fs::read(&path).unwrap(), kept);

        // A screen opened before those edits can still take over by typing.
        type_at(&last, 0, "last");
        last.end(Event::End(None));
        assert_eq!(
            Saved::read(&path).unwrap().parts["prompt"]["field"]["text"],
            "last"
        );
    }

    #[test]
    fn an_untouched_screen_has_nothing_to_write() {
        let folder = tempfile::tempdir().unwrap();
        let options = Options {
            saved: Some(folder.path().join("screen.json")),
            ..Options::default()
        };
        show(options).end(Event::End(None));
        assert_eq!(folder.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn it_starts_from_what_it_kept_and_learns_the_terminal_once() {
        let folder = tempfile::tempdir().unwrap();
        let options = Options {
            saved: Some(folder.path().join("screen.json")),
            terminal: "one".into(),
            ..Options::default()
        };
        let first = show(options.clone());
        first.feeds.recv().unwrap();
        let home = HomeEvent::All(Box::new(sample::busy()));
        let home = Event::Daemon(1, FromDaemon::Event(home));
        first.input.send(home).unwrap();
        let answers = "\x1b]10;rgb:11/22/33\x1b\\\x1b]11;rgb:f/f/f\x07\x1b_Gi=1;OK\x1b\\";
        first.input.send(Event::bytes(answers)).unwrap();
        assert_eq!(first.end(Event::End(Some(15))).0, Ended::Signal(15));

        let look = |options: &Options| {
            let kept = Saved::read(options.saved.as_ref().unwrap()).unwrap();
            assert!(kept.parts.is_empty(), "only the first picture was needed");
            // Some words never go to disk. Other tests are about those.
            assert_eq!(kept.home.unwrap().missions, sample::busy().missions);
            let look = kept.look.unwrap();
            let colors = Some(Colors {
                ink: Rgb([0x11, 0x22, 0x33]),
                paper: Rgb([255; 3]),
            });
            assert_eq!((look.colors, look.pictures), (colors, true));
        };
        look(&options);
        // The same terminal needs no answers to look the same, and they aren't forgotten.
        let second = show(options.clone());
        second.feeds.recv().unwrap();
        assert_eq!(second.end(Event::End(None)).0, Ended::HungUp);
        look(&options);
    }

    /// Time that passes from one event of a test to the next, and stops at its end.
    struct Script {
        ms: Cell<u64>,
        arrived: Cell<u64>,
        wakes: Cell<u32>,
        events: RefCell<VecDeque<(u64, Event)>>,
        end: u64,
    }

    impl Clock for Script {
        fn ms(&self) -> u64 {
            self.ms.get()
        }

        fn arrived(&self, _: Instant) -> u64 {
            self.arrived.get()
        }

        fn wall(&self) -> (Secs, i32) {
            (sample::NOW + self.ms.get() / 1_000, 0)
        }

        fn begins(&self, second: Secs) -> u64 {
            (second - sample::NOW) * 1_000
        }

        fn wait(&self, _: &Receiver<Event>, until: u64) -> Result<Option<Event>, ()> {
            let mut events = self.events.borrow_mut();
            let next = events.pop_front_if(|(at, _)| *at <= until);
            let at = next.as_ref().map_or(until, |(at, _)| *at);
            if at > self.end {
                return Err(());
            }
            self.wakes.update(|wakes| wakes + 1);
            assert!(self.wakes.get() < 1_000, "the loop never sleeps");
            self.arrived.set(at);
            self.ms.set(at.max(self.ms.get()));
            Ok(next.map(|(_, event)| event))
        }
    }

    struct Played {
        shown: String,
        written: Vec<String>,
        statuses: Vec<vapor_vt::StatusFrame>,
        wakes: u32,
        requests: Vec<HomeRequest>,
    }

    /// Runs the screen from a full minute until `end`.
    fn play(events: Vec<(u64, Event)>, end: u64) -> Played {
        play_with(&Options::default(), events, end)
    }

    fn play_with(options: &Options, events: Vec<(u64, Event)>, end: u64) -> Played {
        play_blocked(options, events, end, &[])
    }

    fn play_blocked(
        options: &Options,
        events: Vec<(u64, Event)>,
        end: u64,
        starts: &[u64],
    ) -> Played {
        let (ended, played) = play_until(options, events, end, starts);
        assert_eq!(ended, Ended::HungUp);
        played
    }

    fn play_until(
        options: &Options,
        events: Vec<(u64, Event)>,
        end: u64,
        starts: &[u64],
    ) -> (Ended, Played) {
        let ((listening, _input), (written, read), (feed, _feeds)) =
            (channel(), channel(), channel());
        let clock = Script {
            ms: Cell::default(),
            arrived: Cell::default(),
            wakes: Cell::default(),
            events: RefCell::new(events.into()),
            end,
        };
        let mut paper = Paper {
            listening,
            written,
            gone: false,
            blocked: Some((&clock.ms, starts)),
        };
        let mut feeds = Feeds::new(feed);
        feeds.saved = options.saved.clone();
        let ended = drive_by(&clock, &mut paper, &feeds, options).unwrap();
        drop(paper);
        let written: Vec<String> = read.iter().collect();
        let mut terminal = VtScreen::new(24, 80, 0);
        for bytes in &written {
            terminal.feed(bytes.as_bytes());
        }
        let played = Played {
            shown: terminal.visible_lines().join("\n"),
            statuses: terminal.take_status_frames(),
            written,
            wakes: clock.wakes.get(),
            requests: feeds.requests.into_inner().unwrap(),
        };
        (ended, played)
    }

    // [prompt.start]
    #[test]
    fn the_start_is_on_disk_before_dispatch_and_replays_without_another_enter() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("screen.json");
        let options = Options {
            saved: Some(path.clone()),
            ..Options::default()
        };
        let home = HomeEvent::All(Box::new(sample::quiet()));
        let draft = vec![
            (100, Event::Daemon(1, FromDaemon::Event(home))),
            (500, Event::bytes(b"finish this")),
        ];
        assert!(play_with(&options, draft, 501).requests.is_empty());
        let first = play_with(&options, vec![(500, Event::bytes(b"\r"))], 501);
        assert!(
            matches!(first.requests.as_slice(), [HomeRequest::Start { prompt, .. }] if prompt == "finish this")
        );

        let second = play_with(&options, vec![], 500);
        assert!(second.shown.contains("Starting"), "{}", second.shown);
        assert_eq!(second.requests, first.requests);
        let reply = FromDaemon::Reply(1, HomeReply::Started { id: "s1".into() });
        let third = play_with(&options, vec![(100, Event::Daemon(0, reply))], 501);
        assert_eq!(third.requests, first.requests);
        let saved = Saved::read(&path).unwrap();
        // Only Up brings it back.
        let mut prompt = saved.parts["prompt"].clone();
        let sent = prompt["history"].take();
        assert!(sent.to_string().contains("finish this"));
        assert!(!prompt.to_string().contains("finish this"));
        assert!(
            play_with(&options, vec![(500, Event::bytes(b"\r"))], 501)
                .requests
                .is_empty()
        );
    }

    #[test]
    fn a_failed_write_sends_nothing_and_returns_the_words() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("screen.json");
        std::fs::create_dir(&path).unwrap();
        let (into, saves) = channel();
        let (replies, answered) = channel();
        let link = Feeds::new(channel().0);
        let mut screen = Screen::new(screen::parts(), None, None);
        let home = HomeEvent::All(Box::new(sample::quiet()));
        screen.daemon(FromDaemon::Event(home), 0);
        screen.input(Input::Paste("try again".into()), 500);
        screen.input(
            Input::Key(crate::view::Key::plain(crate::view::Code::Enter)),
            600,
        );
        let Some(Effect::Ask(number, request)) = screen.effects().pop() else {
            panic!("missing start");
        };
        into.send(Save {
            screen: screen.save(None),
            active: true,
            start: Some((number, request)),
        })
        .unwrap();
        drop(into);
        keep(path, saves, &link, replies);
        assert!(link.requests.into_inner().unwrap().is_empty());
        screen.daemon(answered.try_recv().unwrap(), 700);
        let saved = screen.save(None);
        assert_eq!(saved.parts["prompt"]["unsent"][0][0]["prompt"], "try again");
        screen.settle(1_000);
        let saved = screen.save(None);
        assert_eq!(saved.parts["prompt"]["field"]["text"], "try again");
        assert!(prompt::resume(&saved.parts["prompt"]).is_none());
    }

    // [prompt.voice]
    #[test]
    fn what_was_only_said_is_saved_like_what_was_typed() {
        let voice = Voice::pretend();
        let prompt = Prompt::default().with_voice(voice.clone(), true);
        let mut screen = Screen::new(screen::with_prompt(prompt), None, None);
        let home = HomeEvent::All(Box::new(sample::quiet()));
        screen.daemon(FromDaemon::Event(home), 0);
        let mut edits = Edits {
            at: 0,
            active: false,
        };
        let f2 = crate::view::Key::plain(crate::view::Code::F2);
        screen.input(Input::Key(f2), 500);
        voice.say(r#"{"is":"listening"}"#);
        assert!(!edits.learned(&mut screen, 600), "nobody has said anything");
        voice.say(r#"{"is":"words","text":"Fix it."}"#);
        assert!(edits.learned(&mut screen, 700));
        assert!(edits.active);

        // The pane closes in the middle of a sentence.
        let at = edits.at;
        voice.say(r#"{"is":"draft","text":"then test"}"#);
        edits.hush(&mut screen);
        assert!(edits.at > at);
        let text = |edits: &Edits, screen: &mut Screen| {
            let last = edits.save(screen.save(None), None);
            last.screen.parts["prompt"]["field"]["text"].clone()
        };
        assert_eq!(text(&edits, &mut screen), "Fix it. then test");

        // Nor does it lose what was typed after an Enter that still waits for the last words.
        voice.say(r#"{"is":"over"}"#);
        edits.learned(&mut screen, 800);
        for (code, ms) in [
            (crate::view::Code::F2, 1_000),
            (crate::view::Code::Enter, 2_000),
            (crate::view::Code::Char('N'), 2_100),
        ] {
            if code == crate::view::Code::Enter {
                voice.say(r#"{"is":"listening"}"#);
                edits.learned(&mut screen, 1_100);
                screen.frame();
            }
            screen.input(Input::Key(crate::view::Key::plain(code)), ms);
        }
        edits.hush(&mut screen);
        assert_eq!(text(&edits, &mut screen), "Fix it. then test\nN");
    }

    // [screen.letters]
    #[test]
    fn a_bracket_after_the_escape_key_shows_without_another_key() {
        let day = |prefix: &str, more: &[(u64, &str)]| {
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"list\x1b")),
                (600, Event::bytes(prefix)),
            ];
            events.extend(more.iter().map(|&(ms, text)| (ms, Event::bytes(text))));
            play(events, 700)
        };
        for prefix in ["[", "[2", "[20", "[200"] {
            let typed = day(prefix, &[]);
            assert!(
                typed.shown.contains(&format!("list{prefix}")),
                "{}",
                typed.shown
            );
            // The same bytes can begin a paste. Even a second pause cannot
            // turn a carriage return inside it into Enter.
            for at in [600 + ESC - 1, 600 + ESC + 1] {
                let rest = &"[200~one\rtwo\x1b[201~"[prefix.len()..];
                let paste = day(prefix, &[(at, rest)]);
                assert!(paste.requests.is_empty(), "{:?}", paste.requests);
                assert!(paste.shown.contains("two"), "{}", paste.shown);
            }
        }
    }

    // [screen.letters]
    #[test]
    fn two_pauses_in_the_closing_marker_of_a_stopped_paste_leave_no_bracket() {
        for pause in [500, PASTE + 1] {
            for (rest, expected) in [("201~", "one"), ("two]", "one[two]")] {
                let requests = sent(
                    sample::quiet(),
                    &[
                        (500, "\x1b[200~one"),
                        (11_500, "\x1b"),
                        (12_000, "["),
                        (12_000 + pause, rest),
                        (12_500 + pause, "\r"),
                    ],
                );
                assert!(
                    matches!(requests.as_slice(),
                        [HomeRequest::Start { prompt, .. }] if prompt == expected
                    ),
                    "{requests:?}"
                );
            }
        }
    }

    // [screen.letters]
    #[test]
    fn no_pause_in_a_paste_marker_can_press_enter() {
        let paste = b"\x1b[200~hello\rworld\x1b[201~";
        for cut in 1..paste.len() {
            for pause in [0, ESC - 1, ESC, ESC + 1, 50, PASTE - 1, PASTE, PASTE + 1] {
                let home = HomeEvent::All(Box::new(sample::quiet()));
                let at = 500 + pause;
                let events = vec![
                    (100, Event::Daemon(1, FromDaemon::Event(home))),
                    (500, Event::bytes(&paste[..cut])),
                    (at, Event::bytes(&paste[cut..])),
                    (at + 500, Event::bytes(b"!\r")),
                ];
                let played = play(events, at + 501);
                assert!(
                    matches!(played.requests.as_slice(), [HomeRequest::Start { prompt, .. }]
                        if prompt == "hello\nworld!"),
                    "cut {cut}, pause {pause} ms: {:?}",
                    played.requests
                );
            }
        }
    }

    // [screen.letters] [prompt.start]
    #[test]
    fn after_ten_seconds_of_silence_a_line_break_cannot_start_the_paste() {
        let run = |more: &[(u64, &str)], blocked: &[u64]| {
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"\x1b[200~one")),
                (11_500, Event::bytes(b"\rtwo")),
            ];
            events.extend(more.iter().map(|&(ms, text)| (ms, Event::bytes(text))));
            play_blocked(&Options::default(), events, 14_000, blocked)
        };
        let warning = "The paste stopped halfway. Esc ends it.";
        let first = run(&[], &[]);
        assert!(first.requests.is_empty());
        assert!(first.shown.contains(warning), "{}", first.shown);
        // A slow write cannot turn a burst of line breaks into a confirmation.
        let quick = run(&[(11_799, "\r")], &[11_500]);
        assert!(quick.requests.is_empty());
        for end in ["\x1b[201~", "\x1b", "\x1b[27u"] {
            let played = run(&[(11_550, end), (11_650, "\r")], &[]);
            assert!(!played.shown.contains(warning));
            assert!(
                matches!(played.requests.as_slice(),
                    [HomeRequest::Start { prompt, .. }] if prompt == "one\ntwo"
                ),
                "{end:?}: {:?}",
                played.requests
            );
        }
        let again = run(&[(11_800, "\r"), (13_000, "\r")], &[]);
        assert!(again.requests.is_empty());
        assert!(again.shown.contains(warning));
    }

    /// What went out after these reads of the terminal, to a daemon that says yes to everything.
    fn sent(home: Home, reads: &[(u64, &str)]) -> Vec<HomeRequest> {
        let home = HomeEvent::All(Box::new(home));
        let mut events = vec![(100, Event::Daemon(1, FromDaemon::Event(home)))];
        events.extend(reads.iter().map(|&(ms, read)| (ms, Event::bytes(read))));
        let last = reads.last().unwrap().0;
        for number in 1..=9 {
            let id = format!("s{number}");
            let reply = FromDaemon::Reply(number, HomeReply::Started { id });
            events.push((last + number * 100, Event::Daemon(0, reply)));
        }
        let mut requests = play(events, last + 1_000).requests;
        requests.retain(|r| matches!(r, HomeRequest::Start { .. } | HomeRequest::Answer { .. }));
        requests
    }

    // [screen.letters]
    #[test]
    fn the_loop_waits_for_the_rest_of_a_sentence_after_a_letter_that_acts() {
        let play = |reads: &[(u64, &str)], end| {
            let home = HomeEvent::All(Box::new(sample::busy()));
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (1_000, Event::bytes("\x1b[B")),
            ];
            events.extend(reads.iter().map(|&(ms, read)| (ms, Event::bytes(read))));
            let mut played = play(events, end);
            let later = |r: &HomeRequest| matches!(r, HomeRequest::Later { .. });
            played.requests.retain(later);
            (played.requests.len(), played.shown)
        };
        assert_eq!(play(&[(2_000, "l")], 2_599).0, 0);
        assert_eq!(play(&[(2_000, "l")], 2_600).0, 1);
        for reads in [
            vec![(2_000, "look at this")],
            vec![(2_000, "l"), (2_500, "ook at this")],
        ] {
            let (later, shown) = play(&reads, 9_000);
            assert_eq!(later, 0);
            assert!(shown.contains("look at this"), "{shown}");
        }
    }

    // After a stall, a slow line brings the rest in pieces, each a round trip after the last.
    // Nobody has pressed a key.
    // [screen.letters] [prompt.start]
    #[test]
    fn the_rest_of_a_stalled_paste_starts_nothing_when_it_comes_in_two_pieces() {
        let sent = sent(
            sample::quiet(),
            &[
                (500, "\x1b[200~one"),
                (11_500, "\rtwo"),
                (12_000, "\rthree\rfour\rfive\x1b[201~"),
            ],
        );
        assert!(sent.is_empty(), "{sent:?}");
    }

    /// Only a question that takes text is open, and the highlight goes there with Down.
    fn a_question() -> Home {
        let mut home = sample::busy();
        home.needs
            .retain(|need| need.reply == vapor_proto::home::Reply::Text);
        home
    }

    fn decision() -> vapor_proto::home::Need {
        let mut question = sample::busy().needs.remove(1);
        question.decision = Some(vapor_proto::home::Decision {
            comparison: false,
            requested: false,
            original: None,
        });
        question
    }

    fn changed_decision(question: vapor_proto::home::Need) -> FromDaemon {
        let delta = HomeChange {
            version: 2,
            needs: Some(vec![question]),
            ..HomeChange::default()
        };
        FromDaemon::Event(HomeEvent::Change(Box::new(delta)))
    }

    const PRIVATE_PASTE: &[u8] = b"\x1b[200~private words\x1b[201~";
    const AFTER_PRIVATE: usize = b"\x1b[200~private ".len();

    fn requesting_info() -> Vec<(u64, Event)> {
        let mut home = sample::busy();
        home.needs = vec![decision()];
        vec![
            (
                100,
                Event::Daemon(1, FromDaemon::Event(HomeEvent::All(Box::new(home)))),
            ),
            (2_000, Event::bytes(b"\x1b[B")),
            (3_500, Event::bytes(b"\r")),
        ]
    }

    fn request_info_paste(change: Option<FromDaemon>, rest: u64, cut: usize) -> Played {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("screen.json");
        let options = Options {
            saved: Some(path.clone()),
            ..Options::default()
        };
        let mut events = requesting_info();
        events.push((4_000, Event::bytes(&PRIVATE_PASTE[..cut])));
        if let Some(change) = change {
            events.push((4_001, Event::Daemon(1, change)));
        }
        events.push((rest, Event::bytes(&PRIVATE_PASTE[cut..])));
        let played = play_with(&options, events, rest + 500);
        assert!(
            !played.requests.iter().any(|r| matches!(
                r,
                HomeRequest::Answer { .. }
                    | HomeRequest::RequestInfo { .. }
                    | HomeRequest::Start { .. }
            )),
            "{}",
            played.shown
        );
        let saved = Saved::read(&path).unwrap();
        assert_eq!(
            saved.parts["prompt"]["field"]["text"], "",
            "{}",
            played.shown
        );
        let stored = serde_json::to_string(&saved.parts).unwrap();
        assert!(!stored.contains("private"));
        played
    }

    // [screen.guard] [queue.changed] The terminal can buffer the first
    // fragment without telling the screen until the editor has closed.
    #[test]
    fn a_buffered_request_info_paste_stays_private_after_a_feed_change() {
        for rest in [4_050, 4_050 + PASTE] {
            let offline = FromDaemon::Offline {
                words: "Away".into(),
                stuck: true,
            };
            let mut revised = decision();
            revised.seen = "2".into();
            for change in [offline, changed_decision(revised)] {
                let played = request_info_paste(Some(change), rest, AFTER_PRIVATE);
                assert!(!played.shown.contains("Send question"), "{}", played.shown);
            }
        }
    }

    // [screen.letters] A read can end in the opening marker itself.
    #[test]
    fn a_buffered_request_info_paste_keeps_its_origin_across_a_split_marker() {
        for rest in [4_020, 4_050] {
            for cut in 1..b"\x1b[200~".len() {
                let offline = FromDaemon::Offline {
                    words: "Away".into(),
                    stuck: true,
                };
                request_info_paste(Some(offline), rest, cut);
            }
        }
    }

    // [screen.letters] A lone Esc or a split arrow can precede a new paste.
    #[test]
    fn a_partial_escape_in_request_info_does_not_capture_a_new_prompt_paste() {
        for (first, tail, rest) in [
            ("\x1b", "", 4_050),
            ("\x1b[", "D", 4_020),
            ("\x1b[", "D", 4_050),
        ] {
            let mut events = requesting_info();
            events.push((4_000, Event::bytes(first)));
            events.push((
                4_001,
                Event::Daemon(
                    1,
                    FromDaemon::Offline {
                        words: "Away".into(),
                        stuck: true,
                    },
                ),
            ));
            events.push((
                rest,
                Event::bytes(format!("{tail}\x1b[200~public draft\x1b[201~")),
            ));
            let played = play(events, rest + 500);
            assert!(played.shown.contains("public draft"), "{}", played.shown);
        }
    }

    // [screen.letters] [queue.person-answers]
    #[test]
    fn a_buffered_request_info_paste_finishes_in_its_original_editor() {
        // Edit draft changes the answer version, but the evidence is identical.
        let mut pane = decision();
        pane.decision.as_mut().unwrap().original = Some(pane.seen.clone());
        pane.seen = vapor_proto::below::pane_version(7, &pane);
        let vapor_proto::home::Reply::One { answers } = &mut pane.reply else {
            unreachable!()
        };
        let write = answers.last_mut().unwrap();
        write.id = vapor_proto::home::EDIT_DRAFT.into();
        write.label = "Edit draft…".into();
        for rest in [4_050, 4_050 + PASTE] {
            for change in [None, Some(changed_decision(pane.clone()))] {
                let played = request_info_paste(change, rest, AFTER_PRIVATE);
                assert!(
                    played.shown.contains("Send question")
                        && played.shown.contains("private words"),
                    "{}",
                    played.shown
                );
            }
        }
    }

    // [screen.letters] [queue.person-answers]
    #[test]
    fn the_rest_of_a_stalled_answer_is_not_sent_in_two_pieces() {
        let sent = sent(
            a_question(),
            &[
                (1_000, "\x1b[B"),
                (2_000, "\x1b[200~first"),
                (13_000, "\rsecond"),
                (13_500, "\rthird\x1b[201~"),
            ],
        );
        assert!(sent.is_empty(), "{sent:?}");
    }

    // Tab opens the models and then turns the choice, and a name with a space chooses one.
    // [screen.letters] [prompt.choice]
    #[test]
    fn a_tab_or_a_name_in_the_rest_of_a_stalled_paste_changes_no_choice() {
        let start = |reads: &[(u64, &str)]| {
            let mut sent = sent(sample::quiet(), reads);
            let Some(HomeRequest::Start { prompt, choice, .. }) = sent.pop() else {
                panic!("nothing started");
            };
            (prompt, choice)
        };
        for (first, rest) in [
            ("if a {", "\r\t\tb();\r}"),
            ("if a {", "\nAsk @terra about it."),
            ("Ask @terra", " about it."),
            ("Ask ", "@terra"),
        ] {
            let whole = format!("\x1b[200~{first}{rest} now\x1b[201~");
            let whole = start(&[(500, &whole), (30_000, "\r")]);
            let first = format!("\x1b[200~{first}");
            let pieces = start(&[
                (500, &first),
                (11_500, rest),
                (29_000, " now\x1b[201~"),
                (30_000, "\r"),
            ]);
            assert_eq!(pieces, whole);
        }
    }

    // [screen.letters] [queue.person-answers]
    #[test]
    fn a_tab_in_the_rest_of_a_stalled_answer_stays_in_the_answer() {
        let mut sent = sent(
            a_question(),
            &[
                (1_000, "\x1b[B"),
                (2_000, "\x1b[200~first"),
                (13_000, "\tsecond\rthird\x1b[201~"),
                (14_000, "\r"),
            ],
        );
        let last = sent.pop();
        assert!(
            matches!(&last, Some(HomeRequest::Answer { given, .. })
                if *given == vapor_proto::home::Given::Text("first\tsecond\nthird".into())),
            "{last:?}"
        );
        assert!(sent.is_empty(), "{sent:?}");
    }

    // [screen.letters] [queue.person-answers]
    #[test]
    fn an_interrupted_paste_stays_in_the_folder_search_or_answer_field() {
        use vapor_proto::home::{Given, Reply};

        let run = |open: &str, first: &str, rest: &str, end| {
            let mut home = sample::busy();
            home.needs.retain(|need| need.reply == Reply::Text);
            let all = HomeEvent::All(Box::new(home));
            play(
                vec![
                    (100, Event::Daemon(1, FromDaemon::Event(all))),
                    (1_000, Event::bytes(open)),
                    (2_000, Event::bytes(format!("\x1b[200~{first}"))),
                    (13_000, Event::bytes(rest)),
                    (14_000, Event::bytes(b"\r")),
                ],
                end,
            )
        };
        // A pasted line break is a space in a single-line field.
        for (open, first, rest, expected) in [
            ("@folder\r", "/src", "\rsite", "/src site"),
            ("\x06", "flaky", "\rtest", "flaky test"),
        ] {
            let played = run(open, first, rest, 13_500);
            assert!(played.shown.contains(expected), "{}", played.shown);
            assert!(
                !played
                    .requests
                    .iter()
                    .any(|r| matches!(r, HomeRequest::Open { .. } | HomeRequest::Start { .. }))
            );
        }
        let answer = run("\x1b[B", "first", "\rsecond\x1b[201~", 14_500);
        let answers = answer
            .requests
            .iter()
            .filter_map(|request| match request {
                HomeRequest::Answer { given, .. } => Some(given),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(answers, [&Given::Text("first\nsecond".into())]);
    }

    // The line has asked for Esc since 12 s. A slow connection keeps their order, so the rest of
    // the paste comes just before that key.
    // [screen.letters] [queue.person-answers]
    #[test]
    fn the_esc_that_a_stopped_paste_asks_for_can_come_late_without_leaving_the_answer() {
        let sent = sent(
            a_question(),
            &[
                (1_000, "\x1b[B"),
                (2_000, "\x1b[200~first"),
                (13_000, "\rsecond\x1b[201~\x1b"),
                (14_000, " and third"),
                (15_000, "\r"),
            ],
        );
        let given = vapor_proto::home::Given::Text("first\nsecond and third".into());
        assert!(
            matches!(sent.as_slice(), [HomeRequest::Answer { given: text, .. }] if *text == given),
            "{sent:?}"
        );
    }

    // In a screen that has started again, the rest of the paste would be keys, and each of its
    // line breaks an Enter.
    // [screen.restart] [screen.letters]
    #[test]
    fn a_restart_waits_for_the_end_of_a_paste() {
        for (restart, rest) in [(600, 1_500), (600, 13_000), (11_000, 24_000), (600, 75_000)] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("screen.json");
            let options = Options {
                saved: Some(path.clone()),
                ..Options::default()
            };
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"\x1b[200~one")),
                (restart, Event::Daemon(1, FromDaemon::Restart)),
                (rest, Event::bytes(b"\rtwo\x1b[201~")),
            ];
            let (ended, _) = play_until(&options, events, rest + 1_000, &[]);
            assert_eq!(ended, Ended::Exit(Exit::Restart));
            let kept = Saved::read(&path).and_then(|saved| saved.parts.get("prompt").cloned());
            let text = kept.map(|prompt| prompt["field"]["text"].clone());
            assert_eq!(text, Some("one\ntwo".into()), "what the next screen has");
        }
    }

    // The loop holds the first part of a paste, which can take ten seconds. A prompt that came
    // back meanwhile would swallow the rest.
    // [prompt.start] [screen.letters]
    #[test]
    fn a_prompt_that_did_not_start_waits_for_the_end_of_a_paste() {
        // The marker in front of the text can come in two parts, too.
        for (part, rest) in [(9, 2_400), (9, 5_000), (9, 11_900), (4, 5_000)] {
            let (first, second) = "\x1b[200~one\rtwo\x1b[201~".split_at(part);
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let say = "There is no folder ~/gone.".to_owned();
            let why = Refusal::Failed;
            let refused = FromDaemon::Reply(1, HomeReply::Refused { why, say });
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"first")),
                (1_000, Event::bytes(b"\r")),
                (2_000, Event::bytes(first)),
                (2_100, Event::Daemon(0, refused)),
                (rest, Event::bytes(second)),
                (rest + 1_000, Event::bytes(b"\r")),
            ];
            let played = play(events, rest + 2_000);
            let sent: Vec<&str> = played
                .requests
                .iter()
                .filter_map(|request| match request {
                    HomeRequest::Start { prompt, .. } => Some(prompt.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(sent, ["first", "one\ntwo"], "{first:?}, rest at {rest}");
            assert!(played.shown.contains("❯ first"), "{}", played.shown);
        }
    }

    // Esc can be the beginning of a longer key, so the loop holds it for a moment.
    // [prompt.start]
    #[test]
    fn a_prompt_that_waits_behind_the_key_list_is_back_after_esc() {
        let back = |end| {
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let say = "There is no folder ~/gone.".to_owned();
            let why = Refusal::Failed;
            let refused = FromDaemon::Reply(1, HomeReply::Refused { why, say });
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"first")),
                (1_000, Event::bytes(b"\r")),
                (2_000, Event::bytes(b"?")),
                (2_100, Event::Daemon(0, refused)),
                (5_000, Event::bytes(b"\x1b")),
            ];
            play(events, end).shown.contains("❯ first")
        };
        assert_eq!([4_900, 5_350, 5_500].map(back), [false, false, true]);
    }

    // [screen.restart] [screen.letters]
    #[test]
    fn the_restart_waits_for_the_person_to_leave_a_search_or_folder_field() {
        for open in ["@folder\rf", "\x06f"] {
            let run = |end| {
                let home = HomeEvent::All(Box::new(sample::busy()));
                let events = vec![
                    (100, Event::Daemon(1, FromDaemon::Event(home))),
                    (1_000, Event::bytes(open)),
                    (2_000, Event::Daemon(1, FromDaemon::Restart)),
                    (3_000, Event::bytes(b"laky")),
                    (4_000, Event::bytes(b"\x1b")),
                    (5_000, Event::bytes(b"\x1b")),
                ];
                play_until(&Options::default(), events, end, &[])
            };
            let (ended, played) = run(3_500);
            assert_eq!(ended, Ended::HungUp);
            assert!(played.shown.contains("flaky"), "{}", played.shown);
            assert_eq!(run(6_000).0, Ended::Exit(Exit::Restart));
        }
    }

    // The list stays open after Enter, also for days. Until the screen has started again, it
    // hears nothing more from the daemon.
    // [screen.restart] [queue.first]
    #[test]
    fn a_restart_does_not_wait_for_a_list_that_nobody_uses() {
        let home = HomeEvent::All(Box::new(sample::busy()));
        let events = vec![
            (100, Event::Daemon(1, FromDaemon::Event(home))),
            (1_000, Event::bytes("\x06")),
            (2_000, Event::bytes(b"flaky")),
            (3_000, Event::bytes(b"\r")),
            (4_000, Event::Daemon(1, FromDaemon::Restart)),
        ];
        let (ended, played) = play_until(&Options::default(), events, 600_000, &[]);
        let opens = |r: &HomeRequest| matches!(r, HomeRequest::Look { detail: true, .. });
        assert!(played.requests.iter().any(opens), "{:?}", played.requests);
        assert_eq!(ended, Ended::Exit(Exit::Restart), "{}", played.shown);
    }

    // [screen.restart]
    #[test]
    fn an_empty_search_releases_a_restart_at_once() {
        let run = |open: &str, end| {
            let home = HomeEvent::All(Box::new(sample::busy()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (1_000, Event::bytes(open)),
                (1_100, Event::Daemon(1, FromDaemon::Restart)),
                (2_000, Event::bytes(b"\x7f")),
            ];
            play_until(&Options::default(), events, end, &[]).0
        };
        assert_eq!(run("\x06", 1_100), Ended::Exit(Exit::Restart));
        assert_eq!(run("\x06f", 1_999), Ended::HungUp);
        assert_eq!(run("\x06f", 2_000), Ended::Exit(Exit::Restart));
    }

    // [screen.restart]
    #[test]
    fn a_restart_waits_one_minute_after_the_last_search_or_folder_key() {
        for open in ["@folder\r", "\x06f"] {
            let run = |end| {
                let home = HomeEvent::All(Box::new(sample::busy()));
                let away = FromDaemon::Offline {
                    words: "Trying again.".into(),
                    stuck: false,
                };
                let events = vec![
                    (100, Event::Daemon(1, FromDaemon::Event(home))),
                    (1_000, Event::bytes(open)),
                    (2_000, Event::Daemon(1, away)),
                    (6_000, Event::Daemon(1, FromDaemon::Restart)),
                    (55_000, Event::bytes(b"l")),
                    (90_000, Event::bytes(b"\x1b[O")),
                ];
                play_until(&Options::default(), events, end, &[])
            };
            let (ended, played) = run(114_999);
            assert_eq!(ended, Ended::HungUp, "{open:?}");
            assert!(!played.shown.contains("Trying again."), "{}", played.shown);
            assert_eq!(run(115_000).0, Ended::Exit(Exit::Restart), "{open:?}");
        }
    }

    // Down shows the whole question. The person closes the screen without an answer, and the next
    // one that they open starts with a prompt.
    // [screen.letters] [queue.person-answers]
    #[test]
    fn a_new_start_has_the_text_cursor_in_the_prompt() {
        for looks in [
            &["\x1b[B"][..],
            &["\x1b[B", "\x03", "\x03"],
            &["\x1b[B", "Bec"],
        ] {
            let folder = tempfile::tempdir().unwrap();
            let options = Options {
                saved: Some(folder.path().join("screen.json")),
                ..Options::default()
            };
            let run = |reads: &[&str]| {
                let home = HomeEvent::All(Box::new(a_question()));
                let mut events = vec![(100, Event::Daemon(1, FromDaemon::Event(home)))];
                let reads = (1_000..).step_by(1_000).zip(reads);
                events.extend(reads.map(|(ms, read)| (ms, Event::bytes(*read))));
                play_until(&options, events, 9_000, &[]).1
            };
            run(looks);
            let bytes = std::fs::read(options.saved.as_ref().unwrap()).unwrap();
            let shared: Saved = serde_json::from_slice(&bytes).unwrap();
            assert!(!shared.parts.contains_key("focus"));
            assert!(!shared.parts.contains_key("queue"));
            let next = run(&["Fix the login", "\r"]);
            let sent: Vec<_> = next
                .requests
                .iter()
                .filter(|r| matches!(r, HomeRequest::Start { .. } | HomeRequest::Answer { .. }))
                .collect();
            assert!(
                matches!(sent[..], [HomeRequest::Start { prompt, .. }] if prompt == "Fix the login"),
                "{looks:?}: {sent:?}"
            );
        }
    }

    // [screen.restart]
    #[test]
    fn starting_a_screen_removes_only_abandoned_restart_files() {
        use vapor_os::private_file::{self, Create};
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let path = dir.join("home-screen.json");
        let mut fresh = Saved::new(None, Default::default(), None);
        fresh.parts.insert("queue".into(), "answer".into());
        fresh.write_restart(&path).unwrap();

        let old = |name: &str| {
            let file = dir.join(name);
            private_file::open(&file, Create::New)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
            file
        };
        let pid = std::process::id() + 1;
        let abandoned = old(&format!("home-screen.restart-{pid}.json"));
        let keep = [
            old("home-screen.restart-42.json.bak"),
            old("home-screen.restart-.json"),
            old("home-screen.restart-0.json"),
            old("home-screen.restart-042.json"),
            old("home-screen.restart-+42.json"),
            old("home-screen.restart-4294967296.json"),
            old("home-screen.restart-other.json"),
        ];
        #[cfg(unix)]
        let links = {
            let soft = dir.join(format!("home-screen.restart-{}.json", pid + 1));
            let hard = dir.join(format!("home-screen.restart-{}.json", pid + 2));
            std::os::unix::fs::symlink(&keep[0], &soft).unwrap();
            std::fs::hard_link(&keep[1], &hard).unwrap();
            (soft, hard)
        };

        let options = Options {
            saved: Some(path.clone()),
            ..Options::default()
        };
        play_with(&options, vec![], 1_000);
        assert!(!abandoned.exists());
        assert!(keep.iter().all(|file| file.exists()));
        #[cfg(unix)]
        assert!(links.0.is_symlink() && links.1.exists());
        assert_eq!(
            Saved::take_restart(&path, &Saved::restart_name()),
            Some(fresh)
        );
    }

    // An update starts every open screen again at the same moment.
    // [screen.restart]
    #[test]
    fn an_answer_survives_the_restart_beside_a_screen_with_a_newer_prompt() {
        use vapor_proto::home::Given;
        let folder = tempfile::tempdir().unwrap();
        let options = Options {
            saved: Some(folder.path().join("screen.json")),
            ..Options::default()
        };
        let feed = || FromDaemon::Event(HomeEvent::All(Box::new(a_question())));
        let now = Instant::now();
        let open = |ago, reads: &[&str]| {
            let screen = show(options.clone());
            screen.input.send(Event::Daemon(1, feed())).unwrap();
            for read in reads {
                let at = now - Duration::from_secs(ago);
                let read = Event::Bytes(at, read.as_bytes().to_vec());
                screen.input.send(read).unwrap();
            }
            screen
        };
        let answers = open(2, &["\x1b[B", "Bec"]);
        let writes = open(1, &["next"]);
        for screen in [writes, answers] {
            let (ended, _) = screen.end(Event::Daemon(1, FromDaemon::Restart));
            assert_eq!(ended, Ended::Exit(Exit::Restart));
        }
        let events = vec![
            (100, Event::Daemon(1, feed())),
            (1_000, Event::bytes(b"ause it is clearer")),
            (2_000, Event::bytes(b"\r")),
        ];
        let path = options.saved.as_deref().unwrap();
        let draft = || Saved::read(path).unwrap().parts["prompt"]["field"]["text"].clone();
        assert_eq!(draft(), "next");
        let restarted = Options {
            restart: Some(Saved::restart_name()),
            ..options.clone()
        };
        let sent = play_with(&restarted, events, 3_000).requests;
        assert_eq!(draft(), "next");
        assert!(!sent.iter().any(|r| matches!(r, HomeRequest::Start { .. })));
        let answer = |r: &HomeRequest| {
            matches!(r, HomeRequest::Answer { given: Given::Text(text), .. }
                if text == "Because it is clearer")
        };
        assert!(sent.iter().any(answer), "{sent:?}");
    }

    // The disk is full, or the folder belongs to somebody else. The next program needs nothing from
    // this one, and a pane in Rex closes with its program.
    // [screen.restart]
    #[test]
    fn a_screen_that_cannot_hand_over_its_answers_starts_again_all_the_same() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let screen = show(Options {
            // Nothing fits below a file, not even for root.
            saved: Some(file.path().join("screen.json")),
            ..Options::default()
        });
        let restart = Event::Daemon(1, FromDaemon::Restart);
        screen.input.send(restart).unwrap();
        let ended = screen.ended.join().unwrap();
        assert!(matches!(ended, Ok(Ended::Exit(Exit::Restart))), "{ended:?}");
    }

    // [screen.restart]
    #[test]
    fn only_a_failed_save_with_a_draft_warns_on_the_next_screen() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let options = Options {
            saved: Some(file.path().join("screen.json")),
            ..Options::default()
        };
        let warning = "Vapor couldn't keep your draft.";
        let feed = |home| Event::Daemon(1, FromDaemon::Event(HomeEvent::All(Box::new(home))));
        for (keys, gone, warn) in [
            ("draft", false, true),
            ("\x1b[B", false, false),
            ("\x1b[B", true, false),
            ("\x1b[Banswer", false, true),
            ("\x1b[Banswer", true, true),
        ] {
            let mut home = a_question();
            if gone {
                home.needs.clear();
            }
            let events = vec![
                (100, feed(a_question())),
                (1_000, Event::bytes(keys)),
                (2_000, feed(home)),
                (3_000, Event::Daemon(1, FromDaemon::Restart)),
            ];
            let (ended, _) = play_until(&options, events, 4_000, &[]);
            let Ended::Exit(exit) = ended else {
                panic!("{ended:?}");
            };
            let next = Options {
                restart: Some(exit.restart_marker().unwrap()),
                ..options.clone()
            };
            let played = play_with(&next, vec![(100, feed(a_question()))], 500);
            assert_eq!(
                played.shown.contains(warning),
                warn,
                "{keys:?}, gone={gone}: {}",
                played.shown
            );
        }
    }

    // [screen.letters]
    #[test]
    fn only_enter_after_a_slow_paste_starts_work() {
        let home = HomeEvent::All(Box::new(sample::quiet()));
        let mut events = vec![
            (100, Event::Daemon(1, FromDaemon::Event(home))),
            (500, Event::bytes(b"\x1b[20")),
            (4_500, Event::bytes(b"0~one\x1b")),
            (14_499, Event::bytes(b"[31m")),
        ];
        let mut at = 14_499;
        for byte in "\r\ntwo\r鍵\x1b[201~".bytes() {
            at += 4_000;
            events.push((at, Event::bytes(vec![byte])));
        }
        events.push((at + 500, Event::bytes(b"\r")));
        let played = play(events, at + 501);
        assert!(matches!(
            played.requests.as_slice(),
            [HomeRequest::Start { prompt, .. }] if prompt == "one[31m\ntwo\n鍵"
        ));
    }

    #[test]
    fn silence_or_escape_recovers_an_unfinished_paste_without_sending_it() {
        for (end, wait) in [
            ("", PASTE + 1),
            ("\x1b[20", PASTE + 1),
            ("\x1b", 50),
            ("\x1b[27u", 50),
        ] {
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (500, Event::bytes(b"\x1b[200~violet\rindigo")),
                (600, Event::bytes(end)),
                (600 + wait, Event::bytes(b"\x7f")),
            ];
            let played = play(events, 700 + wait);
            assert!(played.requests.is_empty());
            let shown = played.shown;
            assert!(
                shown.contains("violet") && shown.contains("indig"),
                "{shown}"
            );
            assert!(!shown.contains("indigo"), "{shown}");
        }
    }

    #[test]
    fn words_about_a_key_make_way_two_seconds_later() {
        let day = |last: &[(u64, &str)]| {
            let home = HomeEvent::All(Box::new(sample::busy()));
            // Shift+Tab adds Ultra to the highest level, and Ctrl+S makes the choice the default.
            let keys = |(at, keys): (u64, &str)| (at, Event::bytes(keys));
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                keys((10_000, "\x1b[Z")),
                keys((11_000, "\x13")),
                // The first request asks what goes on in the session in view.
                (
                    11_010,
                    Event::Daemon(0, FromDaemon::Reply(2, HomeReply::Done)),
                ),
            ];
            events.extend(last.iter().copied().map(keys));
            play(events, 20_000).shown
        };
        let said = "Opus saved for Claude Code.";
        let shown = day(&[(12_000, "a")]);
        assert!(shown.contains(said), "{shown}");
        let shown = day(&[(12_000, "a"), (13_100, "b")]);
        assert!(shown.contains("Claude · Opus 5.6 · max  Ultra"), "{shown}");
    }

    #[test]
    fn the_first_prompt_goes_to_the_folder_where_vapor_was_typed() {
        let shown = |folder: Option<&str>| {
            let options = Options {
                folder: folder.map(str::to_owned),
                ..Options::default()
            };
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let events = vec![(100, Event::Daemon(1, FromDaemon::Event(home)))];
            play_with(&options, events, 1_000).shown
        };
        let (typed, last) = (shown(Some("/src/docs")), shown(None));
        assert!(typed.contains("/src/docs"), "{typed}");
        assert!(last.contains("/src/api"), "{last}");
    }

    // [screen.select]
    #[test]
    fn a_copy_goes_to_the_clipboard_in_a_write_of_its_own() {
        const TEXT: &str = "fix it\nthen 修复";
        let home = HomeEvent::All(Box::new(sample::quiet()));
        let paste = format!("\x1b[200~{TEXT}\x1b[201~");
        let copies = |keys: &[&str]| {
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home.clone()))),
                (1_000, Event::bytes(paste.as_str())),
            ];
            let keys = (2..).map(|n| n * 1_000).zip(keys);
            events.extend(keys.map(|(ms, key)| (ms, Event::bytes(*key))));
            let played = play(events, 9_000);
            let copies = played
                .written
                .into_iter()
                .filter(|w| w.contains("\x1b]52;"));
            (copies.collect::<Vec<_>>(), played.shown)
        };
        let whole = format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(TEXT));
        let last = format!("\x1b]52;c;{}\x1b\\", STANDARD.encode("then 修复"));
        // Ctrl+A twice and Ctrl+C.
        let (sent, shown) = copies(&["\x01", "\x01", "\x03"]);
        assert_eq!(sent, [whole.as_str()]);
        assert!(
            shown.contains("Copied 2 lines") && shown.contains("fix it"),
            "{shown}"
        );
        // Ctrl+A and Ctrl+K, and Ctrl+Y brings it back.
        let (sent, shown) = copies(&["\x01", "\x0b"]);
        assert_eq!(sent, [last.as_str()]);
        assert!(
            shown.contains("Cut 7 letters") && !shown.contains("then"),
            "{shown}"
        );
        let (sent, shown) = copies(&["\x01", "\x0b", "\x19"]);
        assert_eq!(sent, [last.as_str()]);
        assert!(shown.contains("then"), "{shown}");
        // Nothing goes there unless somebody copies or cuts.
        assert!(copies(&["\x01", "\x01", "\x15", "\x19"]).0.is_empty());
        // All of it, copy, clear, and quit, faster than the screen draws.
        let events = vec![
            (100, Event::Daemon(1, FromDaemon::Event(home.clone()))),
            (1_000, Event::bytes(paste.as_str())),
            (2_000, Event::bytes("\x01\x01\x03\x03\x03\x03")),
        ];
        let (ended, played) = play_until(&Options::default(), events, 9_000, &[]);
        assert_eq!(ended, Ended::Exit(Exit::Quit));
        assert!(played.written.contains(&whole), "{:?}", played.written);
        // A new Vapor waits for the selection, and with the next letter it takes over. It doesn't
        // know what was cut or copied.
        for cut in ["\x18a", "\x03a"] {
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home.clone()))),
                (1_000, Event::bytes(paste.as_str())),
                (2_000, Event::bytes("\x01\x01")),
                (3_000, Event::Daemon(1, FromDaemon::Restart)),
                (4_000, Event::bytes(cut)),
            ];
            let (ended, played) = play_until(&Options::default(), events, 9_000, &[]);
            assert_eq!(ended, Ended::Exit(Exit::Restart), "{cut:?}");
            let copies = played.written.iter().filter(|w| w.contains("\x1b]52;"));
            assert_eq!(copies.collect::<Vec<_>>(), [&whole], "{cut:?}");
        }
    }

    // [screen.guard]
    #[test]
    fn an_answer_counts_from_the_end_of_the_write_to_the_arrival_of_the_input() {
        let start = || {
            let mut home = sample::busy();
            home.needs.truncate(1);
            let all = |home| Event::Daemon(1, FromDaemon::Event(HomeEvent::All(Box::new(home))));
            let first = all(home.clone());
            home.needs[0].seen = "replacement".into();
            home.needs[0].text = "Run the other command".into();
            vec![
                (100, first),
                (1_000, Event::bytes(b"\x1b[B")),
                (2_000, all(home)),
                (2_600, Event::Resized),
            ]
        };
        let shown = play(start(), 1_500).shown;
        let (row, col) = shown
            .lines()
            .enumerate()
            .find_map(|(row, line)| {
                let before = &line[..line.find("Allow once")?];
                Some((row + 1, before.chars().count() + 1))
            })
            .unwrap();
        let tap = format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m");
        for input in ["\r", &tap] {
            // The replacement finishes at 2,500. A second write holds the loop until 3,100.
            for (times, accepts) in [
                (&[2_100][..], false),
                (&[2_899], false),
                (&[2_900], true),
                // These reach the loop 590 ms apart, but the person pressed twice in 390 ms.
                (&[2_510, 2_900], false),
            ] {
                let mut events = start();
                events.extend(times.iter().map(|&at| (at, Event::bytes(input))));
                events.sort_by_key(|(ms, _)| *ms);
                let played = play_blocked(&Options::default(), events, 3_500, &[2_000, 2_600]);
                let answers = played
                    .requests
                    .iter()
                    .filter_map(|request| match request {
                        HomeRequest::Answer { seen, .. } => Some(seen.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    answers,
                    ["replacement"][..usize::from(accepts)],
                    "{input:?} at {times:?}"
                );
            }
        }
    }

    #[test]
    fn a_request_whose_answer_got_lost_is_back_after_ten_seconds() {
        let shown = |until| {
            let home = HomeEvent::All(Box::new(sample::busy()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (5_000, Event::bytes(b"\x1b[B")),
                (6_000, Event::bytes(b"\r")),
            ];
            play(events, until).shown.contains("NEEDS YOU · 4")
        };
        // Enter leaves three at once. No reply comes, and no further key.
        assert_eq!(
            [5_999, 6_001, 15_999, 16_001].map(shown),
            [true, false, false, true]
        );
    }

    #[test]
    fn a_resize_back_to_the_same_width_restores_the_missing_text() {
        let draft = format!("{}right edge", "x".repeat(45));
        let played = play(
            vec![
                (100, Event::bytes(draft.into_bytes())),
                (500, Event::Resized),
            ],
            1_000,
        );
        // The terminal shrank and grew again before the loop could ask for its size.
        // The color query marks where the loop heard about the resize.
        let bytes = played.written.concat();
        let (before, after) = bytes.rsplit_once(ASK_COLORS).unwrap();
        let mut terminal = VtScreen::new(24, 80, 0);
        terminal.feed(before.as_bytes());
        let original = terminal.visible_lines();
        assert!(original.join("\n").contains("right edge"));
        terminal.resize(24, 40);
        terminal.resize(24, 80);
        assert_ne!(terminal.visible_lines(), original);
        terminal.feed(after.as_bytes());
        assert_eq!(terminal.visible_lines(), original);
        assert_eq!(after.matches("\x1b[2J").count(), 1);
    }

    // [screen.fast]
    #[test]
    fn a_quiet_hour_writes_nothing_and_wakes_once_a_minute() {
        let start = play(Vec::new(), 0);
        let hour = play(Vec::new(), 3_600_000);
        assert_eq!(hour.written, start.written);
        assert_eq!((start.wakes, hour.wakes), (0, 60));
    }

    // [screen.fast]
    #[test]
    fn rows_change_with_the_second_and_not_up_to_a_second_later() {
        let mut home = sample::busy();
        home.needs.truncate(1);
        let shown = |end| {
            let home = HomeEvent::All(Box::new(home.clone()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (5_000, Event::bytes("\x1b[B")),
                (10_600, Event::bytes("\r")),
            ];
            play(events, end).shown
        };
        // The words stand for one second and what was left of the one before.
        let (before, after) = (shown(11_990), shown(12_010));
        assert!(before.contains("All clear"), "{before}");
        assert!(!after.contains("All clear"), "{after}");
    }

    // [screen.tap]
    #[test]
    fn a_tap_opens_the_session_that_stood_there_until_the_rows_moved() {
        let mut home = sample::busy();
        home.needs.truncate(1);
        // Keep the target visible in either column of the inline grid.
        let title = "Retry upload";
        home.sessions[1].title = title.into();
        let play = |end, tap_at: Option<(u64, (usize, usize))>| {
            let home = HomeEvent::All(Box::new(home.clone()));
            let mut events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (5_000, Event::bytes("\x1b[B")),
                (10_600, Event::bytes("\r")),
            ];
            let tap = |(at, (row, col))| {
                let click = format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m");
                (at, Event::bytes(click))
            };
            events.extend(tap_at.map(tap));
            // "All clear" goes away at 12,000, and the write of that frame ends at 12,500.
            play_blocked(&Options::default(), events, end, &[12_000])
        };
        let place = |shown: &str| {
            let mut lines = shown.lines().enumerate();
            lines.find_map(|(row, line)| {
                let before = &line[..line.find(title)?];
                Some((row + 1, before.chars().count() + 1))
            })
        };
        let there = place(&play(11_990, None).shown).unwrap();
        assert_ne!(place(&play(13_000, None).shown).unwrap(), there);
        let opens = |at| {
            let mut requests = play(13_500, Some((at, there))).requests.into_iter();
            requests.find_map(|request| match request {
                HomeRequest::Look {
                    detail: true,
                    sessions,
                    ..
                } => sessions.into_iter().next(),
                _ => None,
            })
        };
        assert_eq!(opens(12_100).as_deref(), Some("s1"));
        // Nobody can have aimed at what has only just come to that place.
        assert_eq!(opens(12_600), None);
    }

    // [screen.fast]
    #[test]
    fn signs_step_while_something_works_and_slower_while_the_person_is_elsewhere() {
        // Writes in the ten seconds after the first ten.
        let writes = |works: bool, options: &Options, elsewhere: bool| {
            let until = |end| {
                let mut home = sample::busy();
                home.needs.clear();
                if !works {
                    home.missions.clear();
                    let sessions = home.sessions.iter_mut();
                    sessions.for_each(|s| s.state = vapor_proto::home::SessionState::Done);
                }
                let home = HomeEvent::All(Box::new(home));
                let mut events = vec![(100, Event::Daemon(1, FromDaemon::Event(home)))];
                if elsewhere {
                    events.push((5_000, Event::bytes("\x1b[O")));
                }
                play_with(options, events, end).written.len()
            };
            until(20_000) - until(10_000)
        };
        let moves = Options {
            motion: true,
            ..Options::default()
        };
        assert_eq!(writes(true, &moves, false), 50);
        assert_eq!(writes(true, &moves, true), 10);
        assert_eq!(writes(false, &moves, false), 0);
        assert_eq!(writes(true, &Options::default(), false), 0);
    }

    // [screen.rows] [screen.fast]
    #[test]
    fn the_light_behind_a_landing_goes_when_the_person_leaves() {
        // Writes between the moment they leave, if they do, and ten seconds later.
        let writes = |leaves: bool| {
            let until = |end| {
                let mut home = sample::busy();
                home.needs.clear();
                home.missions.clear();
                home.live.clear();
                for session in &mut home.sessions {
                    session.state = vapor_proto::home::SessionState::Done;
                    session.turn_end = Some(vapor_proto::home::TurnEnd::Landing);
                }
                let home = HomeEvent::All(Box::new(home));
                let colors = "\x1b]10;rgb:ed/ed/ed\x1b\\\x1b]11;rgb:0a/0a/0a\x1b\\";
                let mut events = vec![
                    (50, Event::bytes(colors)),
                    (100, Event::Daemon(1, FromDaemon::Event(home))),
                ];
                if leaves {
                    events.push((5_000, Event::bytes("\x1b[O")));
                }
                let moves = Options {
                    motion: true,
                    ..Options::default()
                };
                play_with(&moves, events, end).written.len()
            };
            until(15_000) - until(4_999)
        };
        assert!(writes(false) > 20);
        assert_eq!(writes(true), 1, "one write restores what was lit");
    }

    // [screen.fast]
    #[test]
    fn a_live_desktop_change_stops_the_clock_without_overriding_the_terminal() {
        let writes = |motion, end| {
            let home = HomeEvent::All(Box::new(sample::busy()));
            let events = vec![
                (100, Event::Daemon(1, FromDaemon::Event(home))),
                (1_000, Event::ReduceMotion(true)),
                (10_000, Event::ReduceMotion(false)),
            ];
            play_with(
                &Options {
                    motion,
                    ..Options::default()
                },
                events,
                end,
            )
            .written
            .len()
        };
        assert_eq!(writes(true, 2_000), writes(true, 9_000));
        assert!(writes(true, 11_000) < writes(true, 13_000));
        assert_eq!(writes(false, 11_000), writes(false, 13_000));
    }

    // [screen.fast]
    #[test]
    fn a_pointer_that_moves_over_one_column_writes_nothing() {
        let moves = (0..100).map(|n| {
            let bytes = format!("\x1b[<35;{};{}M", n % 70 + 1, n % 20 + 1);
            (1_000 + 10 * n, Event::bytes(bytes))
        });
        let (rests, moved) = (play(Vec::new(), 50_000), play(moves.collect(), 50_000));
        assert_eq!(moved.written, rests.written);
        assert_eq!((rests.wakes, moved.wakes), (0, 100));
    }

    // [screen.fast]
    #[test]
    fn what_stays_open_in_the_prompt_writes_nothing() {
        let day = |pressed: &[&str], end| {
            let home = HomeEvent::All(Box::new(sample::quiet()));
            let mut events = vec![(100, Event::Daemon(1, FromDaemon::Event(home)))];
            for (at, keys) in (1_000..).step_by(1_000).zip(pressed) {
                events.push((at, Event::bytes(*keys)));
                if *keys == "\r" {
                    let reply = HomeReply::Started { id: "s1".into() };
                    let reply = FromDaemon::Reply(1, reply);
                    events.push((at + 500, Event::Daemon(0, reply)));
                }
            }
            play(events, end)
        };
        let days: [(&str, &[&str]); 5] = [
            ("Fable", &["\t"]),
            ("SONNET", &["see @s"]),
            ("effort", &["/"]),
            ("Started", &["Fix it", "\r"]),
            ("Fix it", &["Fix it", "\r", "\x1b[A"]),
        ];
        for (shows, pressed) in days {
            // Nothing else on the screen changes before the minute is over.
            let (soon, later) = (day(pressed, 15_000), day(pressed, 59_000));
            let shown = soon.shown.to_uppercase();
            assert!(shown.contains(&shows.to_uppercase()), "{}", soon.shown);
            assert_eq!(later.written, soon.written, "{shows}");
            assert_eq!(later.wakes, soon.wakes, "{shows}");
        }
    }

    #[test]
    fn a_terminal_that_is_gone_ends_it_without_an_error() {
        let ((listening, _input), (written, _read), (feed, _feeds)) =
            (channel(), channel(), channel());
        let mut paper = Paper {
            listening,
            written,
            gone: true,
            blocked: None,
        };
        let ended = drive(&mut paper, &Feeds::new(feed), &Options::default());
        assert_eq!(ended.unwrap(), Ended::HungUp);
    }
}
