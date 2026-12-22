// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The loop: keys, taps, and daemon events in, frames out.
//!
//! One thread waits on one channel and draws. It never waits for anything else: input, the
//! feed, requests, and the disk each have a thread of their own. With nothing to do it sleeps
//! until the next minute, when the ages on screen change.

use crate::guard::Tty;
use crate::keys::{Input, Parser};
use crate::link::{FromDaemon, Link};
use crate::paint::Painter;
use crate::saved::{self, Saved, SavedLook};
use crate::screen::{self, Effect, Screen};
use crate::theme::{Colors, Depth, Rgb, Theme};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vapor_os::process::raise_priority;
use vapor_os::terminal::{self, Size};

/// How the screen ended. The terminal is as it was before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Quit,
    /// Vapor was updated. Start the same command again.
    Restart,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// The file that keeps the last screen and the unsent prompt. Without one, nothing is kept.
    pub saved: Option<PathBuf>,
    /// The Rex block that shows this screen.
    pub block: Option<String>,
    pub depth: Depth,
    /// Names the terminal. What another one said about its colors doesn't count here.
    pub terminal: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            saved: None,
            block: None,
            depth: Depth::Full,
            terminal: String::new(),
        }
    }
}

impl Options {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        let block = var("REX_BLOCK");
        let (term, program) = (var("TERM"), var("TERM_PROGRAM"));
        let depth = if !var("NO_COLOR").is_empty() || term == "dumb" {
            Depth::None
        } else if !block.is_empty() || matches!(var("COLORTERM").as_str(), "truecolor" | "24bit") {
            Depth::Full
        } else {
            Depth::Few
        };
        Self {
            saved: None,
            block: Some(block).filter(|b| !b.is_empty()),
            depth,
            terminal: format!("{program} {term}"),
        }
    }
}

/// What reaches the loop.
#[derive(Debug)]
pub enum Event {
    /// What the person typed, and what the terminal answered.
    Bytes(Vec<u8>),
    Resized,
    /// The terminal is gone, or this signal asks the program to end.
    End(Option<i32>),
    /// From the daemon. The number says which opening of the feed it belongs to.
    Daemon(u64, FromDaemon),
}

/// What shows the screen: a terminal, a Rex block, or a test.
pub trait Host {
    /// Starts to send input and sizes to the loop, on another thread.
    fn listen(&mut self, into: Sender<Event>);
    fn size(&self) -> io::Result<Size>;
    /// Writes one whole frame.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Gives the screen to the person's editor, and returns the text that it saved, or words
    /// that say why there is none.
    fn edit(&mut self, text: &str) -> Result<String, String>;
}

/// Shows the screen until the person quits. It blocks, and it needs no async runtime.
pub fn run(link: Box<dyn Link>, options: Options) -> io::Result<Exit> {
    let mut tty = Tty::open()?;
    let ended = drive(&mut tty, &*link, &options);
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
/// An Esc on its own is the Esc key when nothing follows it for this long.
const ESC: u64 = 30;
/// The end of pasted text got lost when nothing follows for this long.
const PASTE: u64 = 1_000;
/// Input that arrives together is drawn together, but never later than this.
const TOGETHER: u64 = 8;
/// How long the screen may differ from what is kept on disk.
const KEEP: u64 = 2_000;

/// Runs the screen on any host.
pub fn drive(host: &mut dyn Host, link: &dyn Link, options: &Options) -> io::Result<Ended> {
    raise_priority();
    let clock = Clock(Instant::now());
    let saved = options.saved.as_deref().and_then(Saved::read);
    let look = saved.as_ref().and_then(|s| s.look.clone());
    let look = look.filter(|l| l.terminal == options.terminal);
    let mut own = Own {
        ink: look.as_ref().and_then(|l| l.colors).map(|c| c.ink),
        paper: look.as_ref().and_then(|l| l.colors).map(|c| c.paper),
    };
    let mut painter = Painter::new(Theme {
        colors: own.colors(),
        depth: options.depth,
    });
    let mut screen = Screen::new(screen::parts(), saved, options.block.clone());
    let mut rows = resize(host, &mut screen)?;
    let (now, offset) = clock.wall();
    screen.clock(now, offset);
    // The first frame comes from the last run, before anything can answer.
    if let Err(e) = host.write(painter.draw(screen.frame(), rows).as_bytes()) {
        return gone(e);
    }

    let (into, events) = channel();
    host.write(ASK_COLORS.as_bytes())?;
    host.listen(into.clone());
    let mut feed = Feed {
        opened: Arc::default(),
        into: into.clone(),
    };
    feed.open(link);
    let (replies, answered) = channel();
    forward(answered, into, 0, None);
    let keeper = options.saved.clone().map(saved::keep);

    let mut parser = Parser::default();
    let mut parser_due = None;
    let mut keep_due: Option<u64> = None;
    let mut minute = next_minute(now, clock.ms());
    let ended = 'ended: loop {
        let wake = [Some(minute), screen.wake_at(), parser_due, keep_due]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(minute);
        let Ok(mut event) = clock.wait(&events, wake) else {
            break Ended::HungUp;
        };
        let drawn_by = clock.ms() + TOGETHER;
        let mut inputs = Vec::new();
        while let Some(heard) = event {
            let ms = clock.ms();
            match heard {
                Event::Bytes(bytes) => {
                    parser.feed(&bytes, &mut inputs);
                    parser_due = parser
                        .waiting()
                        .then(|| ms + if parser.pasting() { PASTE } else { ESC });
                }
                Event::Resized => rows = resize(host, &mut screen)?,
                Event::Daemon(opened, _) if opened != 0 && opened != feed.newest() => {}
                Event::Daemon(_, from) => {
                    screen.daemon(from, ms);
                    keep_due = keep_due.or(Some(ms + KEEP));
                }
                Event::End(signal) => {
                    break 'ended signal.map_or(Ended::HungUp, Ended::Signal);
                }
            }
            for input in inputs.drain(..) {
                match input {
                    Input::Ink(color) => own.ink = Some(color),
                    Input::Paper(color) => own.paper = Some(color),
                    Input::NewColors => host.write(ASK_COLORS.as_bytes())?,
                    input => {
                        screen.input(input, ms);
                        keep_due = keep_due.or(Some(ms + KEEP));
                    }
                }
                painter.theme.colors = own.colors();
            }
            event = if ms < drawn_by {
                events.try_recv().ok()
            } else {
                None
            };
        }

        let ms = clock.ms();
        if parser_due.is_some_and(|due| ms >= due) {
            parser_due = None;
            parser.settle(&mut inputs);
            for input in inputs {
                screen.input(input, ms);
            }
        }
        if ms >= minute {
            let (now, offset) = clock.wall();
            screen.clock(now, offset);
            minute = next_minute(now, ms);
        }
        screen.settle(ms);
        loop {
            let effects = screen.effects();
            if effects.is_empty() {
                break;
            }
            for effect in effects {
                match effect {
                    Effect::Ask(number, request) => link.ask(number, request, replies.clone()),
                    Effect::Reopen => feed.open(link),
                    Effect::Edit(part, text) => {
                        let text = host.edit(&text);
                        painter.forget();
                        rows = resize(host, &mut screen)?;
                        screen.edited(part, text);
                    }
                    Effect::Started => {}
                    Effect::End(exit) => break 'ended Ended::Exit(exit),
                }
            }
        }
        let bytes = painter.draw(screen.frame(), rows);
        if !bytes.is_empty()
            && let Err(e) = host.write(bytes.as_bytes())
        {
            break gone(e)?;
        }
        if keep_due.is_some_and(|due| ms >= due) {
            keep_due = None;
            if let Some((into, _)) = &keeper {
                let _ = into.send(screen.save(own.look(options)));
            }
        }
    };
    if let Some((into, thread)) = keeper {
        let _ = into.send(screen.save(own.look(options)));
        drop(into);
        let _ = thread.join();
    }
    Ok(ended)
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
fn resize(host: &dyn Host, screen: &mut Screen) -> io::Result<u16> {
    let size = host.size()?;
    // Some terminals report nothing until they have drawn their window.
    let (cols, rows) = match (size.cols, size.rows) {
        (0, _) | (_, 0) => (80, 24),
        size => size,
    };
    screen.resize(cols, rows);
    Ok(rows)
}

/// The terminal's own colors, as it answers for one after the other.
struct Own {
    ink: Option<Rgb>,
    paper: Option<Rgb>,
}

impl Own {
    fn colors(&self) -> Option<Colors> {
        let (ink, paper) = (self.ink?, self.paper?);
        Some(Colors { ink, paper })
    }

    fn look(&self, options: &Options) -> Option<SavedLook> {
        Some(SavedLook {
            terminal: options.terminal.clone(),
            colors: Some(self.colors()?),
            pictures: false,
        })
    }
}

struct Clock(Instant);

impl Clock {
    /// Milliseconds since the start.
    fn ms(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The time on the wall, and what to add to it for the hour here.
    fn wall(&self) -> (u64, i32) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        (now, terminal::utc_offset(now).unwrap_or(0))
    }

    /// Sleeps until an event comes, or until this time.
    fn wait(&self, events: &Receiver<Event>, until: u64) -> Result<Option<Event>, ()> {
        let long = Duration::from_millis(until.saturating_sub(self.ms()));
        match events.recv_timeout(long) {
            Ok(event) => Ok(Some(event)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }
}

fn next_minute(now: u64, ms: u64) -> u64 {
    ms + (60 - now % 60) * 1_000
}

/// The daemon's feed. When a change went missing it is opened again, and what the earlier
/// one still sends doesn't count.
struct Feed {
    opened: Arc<AtomicU64>,
    into: Sender<Event>,
}

impl Feed {
    fn newest(&self) -> u64 {
        self.opened.load(SeqCst)
    }

    fn open(&mut self, link: &dyn Link) {
        let number = self.opened.fetch_add(1, SeqCst) + 1;
        let (into, from) = channel();
        link.listen(into);
        forward(from, self.into.clone(), number, Some(self.opened.clone()));
    }
}

/// Passes the daemon's messages into the loop's one channel. It ends with the loop, or when
/// a newer feed took its place.
fn forward(
    from: Receiver<FromDaemon>,
    into: Sender<Event>,
    number: u64,
    newest: Option<Arc<AtomicU64>>,
) {
    thread::spawn(move || {
        raise_priority();
        for message in from {
            let old = newest.as_ref().is_some_and(|n| n.load(SeqCst) != number);
            if old || into.send(Event::Daemon(number, message)).is_err() {
                return;
            }
        }
    });
}
