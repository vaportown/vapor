// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Speaking a prompt or an answer. A small program beside Vapor listens and turns speech into
//! words, and this file is the only one that talks to it.
//!
//! Nothing here draws, and nothing here listens by itself: only [`Voice::start`] and
//! [`Voice::resume`] open the microphone, and both follow a key that the person pressed. No
//! sound reaches this process. It gets words, and how loud it is.
//!
//! The part with the text field reads [`Voice::now`] when it draws. Vapor calls its `changed`
//! when there is something new, and there the part takes [`Voice::heard`].
//!
//! The program runs only as long as its input is open. So it ends with the pane and with the
//! screen, also when one of them crashes.

mod program;

pub use program::remove;

use serde::Deserialize;
use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// How many levels the drawing shows.
pub const LEVELS: usize = 7;
/// One-sentence notice shown when macOS microphone access for Rex Server is denied.
pub const MICROPHONE_DENIED: &str =
    "To speak, allow Rex Server in System Settings, Privacy & Security, Microphone.";
/// Explains why macOS lists microphone permission under Rex Server rather than Vapor.
pub const MICROPHONE_WHY: &str =
    "Vapor runs inside Rex Server, so macOS lists microphone access under Rex Server.";
/// Levels and drafts make the screen look at most ten times a second, whatever the program sends.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The longest line that can mean something, in bytes.
const LONGEST: u64 = 64 * 1024;
/// The Mac slept when the clock on the wall is ahead by this much.
const NAP: Duration = Duration::from_secs(5);

/// What changes the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// Words that stay. They take the place of the draft. [`fitted`] adds the spaces, and one
    /// `Field::insert` for each piece makes Ctrl+Z take back the last one.
    Words(String),
    /// Nothing listens any more, and everything that was heard has been handed over.
    Over,
    /// Nothing listens any more. The sentence tells the person why, and what to do.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum State {
    /// Nothing listens, and no program runs.
    #[default]
    Off,
    /// The microphone isn't open yet. When that takes longer, [`Now::note`] says why.
    Starting,
    /// Nothing listens, and [`Now::note`] is a question. [`Voice::agree`] is a yes, and
    /// [`Voice::cancel`] is a no.
    Asking,
    Listening,
    /// The microphone closes 0.15 seconds after the key, so that the last syllable gets in, and
    /// the program waits for [`Voice::resume`].
    Paused,
    /// The microphone closes in the same way, and the last words are on their way.
    Finishing,
}

/// What the screen shows while somebody speaks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Now {
    pub state: State,
    /// How long it has listened, without the pauses.
    pub seconds: u64,
    /// How loud it was, from 0 to 7, the newest last.
    pub levels: [u8; LEVELS],
    /// Words that may still change. Draw them at the cursor. They aren't in the text yet.
    pub draft: String,
    /// What it waits for before it can listen, or what it asks.
    pub note: Option<String>,
}

/// One line from the program that listens.
#[derive(Debug, Deserialize)]
#[serde(tag = "is", rename_all = "lowercase")]
enum Line {
    /// macOS asks the person about the microphone. It comes again until they have answered.
    Asking,
    /// They said yes, and the program has ended. They may have done so from another window, so
    /// the microphone opens with the next F2.
    Allowed,
    /// macOS doesn't have what it needs to understand this language yet.
    Missing {
        language: String,
        megabytes: u32,
    },
    /// macOS fetches it. Apple doesn't say how far it is.
    Fetching {
        language: String,
    },
    /// It is there now. The program has ended, because the person agreed to a download and not
    /// to an open microphone.
    Fetched {
        language: String,
    },
    Listening,
    Level {
        level: u8,
    },
    Draft {
        text: String,
    },
    Words {
        text: String,
    },
    Over,
    Failed {
        why: Why,
    },
}

/// Why the program can't listen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Why {
    /// The person said no when macOS asked, now or earlier.
    Denied,
    /// No microphone is connected.
    Microphone,
    /// It was unplugged, or another program took it.
    Lost,
    /// Apple's recognizer has none of the person's languages.
    Language,
    /// The language didn't arrive.
    Fetch,
    #[serde(other)]
    Other,
}

/// What a key asks of the program that listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Fetch,
    Pause,
    Resume,
    Finish,
}

impl Order {
    /// The line that the program gets.
    fn line(self) -> &'static [u8] {
        match self {
            Self::Fetch => b"fetch\n",
            Self::Pause => b"pause\n",
            Self::Resume => b"resume\n",
            Self::Finish => b"finish\n",
        }
    }
}

/// How long everything may take. A test has less time.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Until the microphone is open, from one line of the program to the next.
    starts: Duration,
    /// The same while the microphone is open. Eight levels come every second then.
    speaks: Duration,
    /// After the last sound, from one word to the next. A recognizer that doesn't answer then
    /// loses nothing: the words on the screen stay.
    finishes: Duration,
    /// Without a word or a key.
    silence: Duration,
    /// Until a program that should have ended is killed.
    ends: Duration,
    /// How long a screen that closes waits for that.
    leaves: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            starts: Duration::from_secs(10),
            speaks: Duration::from_secs(5),
            finishes: Duration::from_millis(1500),
            silence: Duration::from_secs(120),
            ends: Duration::from_secs(1),
            leaves: Duration::from_millis(200),
        }
    }
}

/// What the thread that keeps the program waits for.
enum Message {
    /// A key has left an order, or it has ended the conversation.
    Look,
    Line(Line),
    /// The program has closed its output.
    Gone,
}

/// One conversation with that program. It only counts and remembers, so that a test can play
/// both sides of it.
#[derive(Debug)]
struct Talk {
    /// Which start this is. The thread of an earlier one changes nothing any more.
    run: u64,
    now: Now,
    heard: Vec<Heard>,
    orders: VecDeque<Order>,
    /// Since when the microphone is open.
    open: Option<Instant>,
    /// How long it was open before that.
    before: Duration,
    /// When the program last said something, or got something to do.
    seen: Instant,
    /// When a word or a key last came.
    busy: Instant,
    /// When a level or a draft last made the screen look.
    shown: Option<Instant>,
    /// Wakes the thread that keeps the program.
    bell: Option<SyncSender<Message>>,
}

impl Talk {
    fn new(run: u64, at: Instant) -> Self {
        Self {
            run,
            now: Now::default(),
            heard: Vec::new(),
            orders: VecDeque::new(),
            open: None,
            before: Duration::ZERO,
            seen: at,
            busy: at,
            shown: None,
            bell: None,
        }
    }

    /// Every change of the state. The limits count from it.
    fn turn(&mut self, state: State, at: Instant) {
        if let Some(open) = self.open.take() {
            self.before += at.duration_since(open);
        }
        if state == State::Listening {
            self.open = Some(at);
        }
        self.now.state = state;
        self.now.levels = [0; LEVELS];
        self.now.note = None;
        (self.seen, self.busy) = (at, at);
    }

    /// What a key wants. When the thread has a full box, it is awake and looks anyway.
    fn order(&mut self, order: Option<Order>) {
        self.orders.extend(order);
        if let Some(bell) = &self.bell {
            let _ = bell.try_send(Message::Look);
        }
    }

    /// The end, once. A draft that the person has seen becomes words.
    fn end(&mut self, last: Heard) -> bool {
        if self.now.state == State::Off {
            return false;
        }
        let draft = std::mem::take(&mut self.now.draft);
        self.words(draft);
        self.orders.clear();
        self.open = None;
        self.now = Now::default();
        self.heard.push(last);
        true
    }

    fn fail(&mut self, why: impl Into<String>) -> bool {
        self.end(Heard::Failed(why.into()))
    }

    /// The program is gone, or it says nothing any more.
    fn lose(&mut self) -> bool {
        self.fail(match self.now.state {
            State::Starting => "Voice didn't start. Press F2 to try again.",
            // Without its last words, a text must not go out by itself.
            State::Finishing => {
                "The last words may be wrong or missing. Read the text before you press Enter."
            }
            _ => "Voice stopped. Press F2 to go on.",
        })
    }

    fn words(&mut self, text: String) {
        if !text.is_empty() {
            self.heard.push(Heard::Words(text));
        }
    }

    /// Says what it waits for. The answer says whether that is news.
    fn tell(&mut self, note: String) -> bool {
        self.now.note.replace(note) != self.now.note
    }

    /// Whether the screen looks now. Otherwise it sees this with the next level.
    fn moved(&mut self, at: Instant) -> bool {
        let soon = |last| at.duration_since(last) < LOOK_EVERY;
        if self.shown.is_some_and(soon) {
            return false;
        }
        self.shown = Some(at);
        true
    }

    /// Takes one line of the program. The answer says whether the screen should look again.
    fn take(&mut self, line: Line, at: Instant) -> bool {
        let state = self.now.state;
        // From the last sound on, only words count.
        let words = matches!(line, Line::Words { .. } | Line::Draft { .. });
        if state != State::Finishing || words {
            self.seen = at;
        }
        match (line, state) {
            (_, State::Off) => return false,
            (Line::Words { text }, _) => {
                let text = tidy(&text);
                self.now.draft.clear();
                if !text.is_empty() {
                    self.busy = at;
                }
                self.words(text);
            }
            (Line::Draft { text }, _) => {
                let text = tidy(&text);
                if text == self.now.draft {
                    return false;
                }
                self.busy = at;
                self.now.draft = text;
                return self.moved(at);
            }
            (Line::Level { level }, State::Listening) => {
                self.now.levels.rotate_left(1);
                self.now.levels[LEVELS - 1] = level.min(7);
                return self.moved(at);
            }
            // The recognizer never confirmed this draft. In silence it may guess a "no" at its end,
            // which must neither start a session nor answer a question unread.
            (Line::Over, _) if !self.now.draft.is_empty() => return self.lose(),
            (Line::Over, _) => return self.end(Heard::Over),
            (Line::Failed { why }, _) => {
                return match why {
                    Why::Denied => self.fail(MICROPHONE_DENIED),
                    Why::Microphone => self.fail("No microphone is connected to this Mac."),
                    Why::Lost => {
                        self.fail("The microphone is gone. Press F2 to go on with another.")
                    }
                    Why::Language => self.fail(
                        "Voice knows none of the languages in System Settings, Language & Region.",
                    ),
                    Why::Fetch => {
                        self.fail("The download from Apple stopped. Press F2 to try again.")
                    }
                    Why::Other => self.lose(),
                };
            }
            (Line::Listening, State::Starting) => self.turn(State::Listening, at),
            (Line::Asking, State::Starting) => {
                let note = "macOS asks about the microphone. Choose Allow to speak.";
                return self.tell(note.into());
            }
            (Line::Allowed, State::Starting) => {
                return self.fail("macOS allows the microphone now. Press F2 to speak.");
            }
            (
                Line::Missing {
                    language,
                    megabytes,
                },
                State::Starting,
            ) => {
                self.turn(State::Asking, at);
                self.now.note = Some(format!(
                    "Download {} for speech from Apple? It takes about {megabytes} MB.",
                    tidy(&language)
                ));
            }
            (Line::Fetching { language }, State::Starting) => {
                self.busy = at;
                return self.tell(format!("Apple sends {} for speech.", tidy(&language)));
            }
            (Line::Fetched { language }, State::Starting) => {
                let language = tidy(&language);
                return self.fail(format!("{language} for speech is here. Press F2 to speak."));
            }
            // A key was faster than this line, or the program is broken.
            _ => return false,
        }
        true
    }

    /// When a limit passes, if nothing comes before. Without a conversation there is none.
    fn due(&self, limits: &Limits) -> Option<Instant> {
        let quiet = match self.now.state {
            State::Off => return None,
            State::Starting => limits.starts,
            State::Listening => limits.speaks,
            State::Finishing => limits.finishes,
            // The program waits for a key and says nothing.
            State::Asking | State::Paused => limits.silence,
        };
        Some((self.seen + quiet).min(self.busy + limits.silence))
    }

    /// Ends it when a limit has passed. The answer says whether one has.
    fn late(&mut self, at: Instant, limits: &Limits) -> bool {
        if self.due(limits).is_none_or(|due| at < due) {
            false
        } else if at >= self.busy + limits.silence {
            self.fail("Voice ended after two minutes without a word.")
        } else {
            self.lose()
        }
    }
}

/// One line of words. Nothing in it can move the terminal's cursor or turn the text around.
fn tidy(text: &str) -> String {
    let turns = |c: &char| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let text: String = text.chars().filter(|c| !turns(c)).collect();
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    words
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `words` with the spaces they need between the text before the cursor and the text after it.
pub fn fitted(before: &str, words: &str, after: &str) -> String {
    let joins = |c: char| ".,;:!?)]}%…".contains(c);
    let opens = |c: char| c.is_whitespace() || "([{\"'`/@".contains(c);
    let left = before.chars().next_back().is_some_and(|c| !opens(c));
    let left = left && words.chars().next().is_some_and(|c| !joins(c));
    let right = after
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace() && !joins(c));
    let space = |needed: bool| if needed { " " } else { "" };
    format!("{}{words}{}", space(left), space(right))
}

/// The clock on the wall goes on while the Mac sleeps, and the running clock doesn't.
struct Clocks {
    running: Instant,
    wall: SystemTime,
}

impl Clocks {
    /// Whether the Mac slept since the last look.
    fn slept(&mut self, running: Instant, wall: SystemTime) -> bool {
        let awake = running.duration_since(self.running);
        let passed = wall.duration_since(self.wall).unwrap_or_default();
        *self = Self { running, wall };
        passed > awake + NAP
    }
}

/// Makes the command that starts the program, or says in one sentence why nothing can listen.
type Program = Box<dyn Fn() -> Result<Command, String> + Send + Sync>;

struct Shared {
    talk: Mutex<Talk>,
    /// Makes the loop call the part's `changed`. Any thread may do it, and nobody does it
    /// while they hold `talk`.
    wake: Box<dyn Fn() + Send + Sync>,
    /// None in a test, where the lines come from [`Voice::say`].
    program: Option<Program>,
    limits: Limits,
}

impl Shared {
    /// Nobody holds it for longer than it takes to change a few fields, so a key never waits.
    fn talk(&self) -> MutexGuard<'_, Talk> {
        self.talk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Escape. The thread sees that its start is over, and ends the program.
    fn cancel(&self) {
        let mut talk = self.talk();
        talk.order(None);
        *talk = Talk::new(talk.run + 1, Instant::now());
    }

    /// Changes the conversation of this start, unless a key has ended it.
    fn change(&self, run: u64, change: impl FnOnce(&mut Talk) -> bool) {
        let mut talk = self.talk();
        let news = talk.run == run && change(&mut talk);
        drop(talk);
        if news {
            (self.wake)();
        }
    }

    /// Whether no key has ended this start.
    fn wanted(&self, run: u64) -> bool {
        let talk = self.talk();
        talk.run == run && talk.now.state != State::Off
    }

    /// Runs the program of one start until the end. Only this thread waits for it.
    fn keep(&self, run: u64, bell: SyncSender<Message>, inbox: &Receiver<Message>) {
        let mut command = match self.program.as_ref().map(|program| program()) {
            Some(Ok(command)) => command,
            Some(Err(why)) => return self.change(run, |talk| talk.fail(why)),
            None => return,
        };
        // Escape may have been faster, and then no microphone opens.
        if !self.wanted(run) {
            return;
        }
        // What the program has to say to a developer would land in the middle of the screen.
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let Ok(mut child) = command.stderr(Stdio::null()).spawn() else {
            return self.change(run, Talk::lose);
        };
        let mut input = child.stdin.take();
        let output = child.stdout.take();
        let reader = thread::Builder::new().name("voice-lines".into());
        let reader = reader.spawn(move || output.into_iter().for_each(|o| read(o, &bell)));

        let mut clocks = Clocks {
            running: Instant::now(),
            wall: SystemTime::now(),
        };
        let mut message = reader.is_err().then_some(Message::Gone);
        let mut gone = false;
        loop {
            gone |= matches!(message, Some(Message::Gone));
            let at = Instant::now();
            let slept = clocks.slept(at, SystemTime::now());
            let (mut due, mut orders) = (None, VecDeque::new());
            self.change(run, |talk| {
                let mut news = match message.take() {
                    Some(Message::Line(line)) => talk.take(line, at),
                    Some(Message::Gone) => talk.lose(),
                    Some(Message::Look) | None => false,
                };
                news |= slept && talk.fail("Voice ended while the Mac slept. Press F2 to go on.");
                news |= talk.late(at, &self.limits);
                due = talk.due(&self.limits);
                orders = std::mem::take(&mut talk.orders);
                news
            });
            let Some(due) = due else { break };
            for order in orders {
                // When the program can't take it, its output closes too.
                let _ = input.as_mut().map(|input| input.write_all(order.line()));
            }
            message = inbox.recv_timeout(due.saturating_duration_since(at)).ok();
        }

        // This closes the microphone and ends the program. One that doesn't notice is killed.
        drop(input);
        let until = Instant::now() + self.limits.ends;
        while !gone && Instant::now() < until {
            let left = until.saturating_duration_since(Instant::now());
            gone = matches!(inbox.recv_timeout(left), Ok(Message::Gone));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Hands on the lines that say something, until the program closes its output.
fn read(output: ChildStdout, to: &SyncSender<Message>) {
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    while let Ok(1..) = output.by_ref().take(LONGEST).read_until(b'\n', &mut line) {
        // A line from a newer or a broken program says nothing.
        if let Ok(line) = serde_json::from_slice(&line)
            && to.send(Message::Line(line)).is_err()
        {
            return;
        }
        line.clear();
    }
    let _ = to.send(Message::Gone);
}

/// What all copies of a voice hold together.
struct Held {
    shared: Arc<Shared>,
    /// Closes when the program of the last start is gone.
    done: Mutex<Option<Receiver<()>>>,
}

impl Drop for Held {
    /// The screen closes, or it starts itself again as a new version. Neither leaves a program
    /// behind, and neither waits long for one that hangs.
    fn drop(&mut self) {
        self.shared.cancel();
        let done = self.done.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some(done) = done.take() {
            let _ = done.recv_timeout(self.shared.limits.leaves);
        }
    }
}

/// The voice of one text field. A copy is the same voice, and what one of them takes, the other
/// doesn't get. So a second field needs its own.
#[derive(Clone)]
pub struct Voice(Arc<Held>);

impl fmt::Debug for Voice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Voice").field(&self.talk().now).finish()
    }
}

impl Voice {
    /// `wake` makes the loop call the part's `changed`, as `Event::Learned` does.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with(Some(Box::new(program::command)), wake, Limits::default())
    }

    /// For tests and pictures: no program runs, no microphone opens, and [`Voice::say`] gives
    /// it the program's lines.
    pub fn pretend() -> Self {
        Self::with(None, || (), Limits::default())
    }

    fn with(
        program: Option<Program>,
        wake: impl Fn() + Send + Sync + 'static,
        limits: Limits,
    ) -> Self {
        Self(Arc::new(Held {
            shared: Arc::new(Shared {
                talk: Mutex::new(Talk::new(0, Instant::now())),
                wake: Box::new(wake),
                program,
                limits,
            }),
            done: Mutex::default(),
        }))
    }

    /// Whether somebody can be heard here. The screen offers the key only then. The key itself
    /// always calls [`Voice::start`], which says why it can't.
    pub fn can_listen(&self) -> bool {
        self.0.shared.program.is_none() || program::why_not().is_none()
    }

    /// One line of the program, for a voice from [`Voice::pretend`]:
    /// `{"is":"listening"}`, `{"is":"level","level":5}`, `{"is":"draft","text":"add a"}`,
    /// `{"is":"words","text":"Add a test."}`, `{"is":"over"}`, `{"is":"asking"}`,
    /// `{"is":"missing","language":"German","megabytes":600}`,
    /// `{"is":"fetching","language":"German"}`, `{"is":"fetched","language":"German"}`, or
    /// `{"is":"failed","why":"denied"}`.
    pub fn say(&self, line: &str) {
        if self.0.shared.program.is_none()
            && let Ok(line) = serde_json::from_str(line)
        {
            self.talk().take(line, Instant::now());
        }
    }

    fn talk(&self) -> MutexGuard<'_, Talk> {
        self.0.shared.talk()
    }

    /// Listen. Every start ends with one [`Heard::Over`] or one [`Heard::Failed`], unless
    /// [`Voice::cancel`] comes first. While one start is under way, another does nothing.
    pub fn start(&self) {
        let at = Instant::now();
        let mut talk = self.talk();
        if talk.now.state != State::Off {
            return;
        }
        let (bell, inbox) = mpsc::sync_channel(64);
        let run = talk.run + 1;
        *talk = Talk {
            heard: std::mem::take(&mut talk.heard),
            bell: Some(bell.clone()),
            ..Talk::new(run, at)
        };
        talk.turn(State::Starting, at);
        drop(talk);
        if self.0.shared.program.is_none() {
            return;
        }

        let (alive, done) = mpsc::channel::<()>();
        *self.0.done.lock().unwrap_or_else(PoisonError::into_inner) = Some(done);
        let shared = Arc::clone(&self.0.shared);
        let keeper = thread::Builder::new().name("voice".into()).spawn(move || {
            shared.keep(run, bell, &inbox);
            drop(alive);
        });
        if keeper.is_err() {
            self.0.shared.change(run, Talk::lose);
        }
    }

    /// Yes to the question in [`Now::note`].
    pub fn agree(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Asking {
            talk.turn(State::Starting, Instant::now());
            talk.order(Some(Order::Fetch));
        }
    }

    /// Close the microphone and keep the words. After two minutes it ends by itself.
    pub fn pause(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Listening {
            talk.turn(State::Paused, Instant::now());
            talk.order(Some(Order::Pause));
        }
    }

    pub fn resume(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Paused {
            talk.turn(State::Starting, Instant::now());
            talk.order(Some(Order::Resume));
        }
    }

    /// Close the microphone and hand over the last words. [`Heard::Over`] comes after them. When
    /// the recognizer ends without confirming the draft, or says nothing for a second and a half,
    /// the draft becomes words, and [`Heard::Failed`] comes. When nothing listens, nothing follows.
    pub fn finish(&self) {
        let mut talk = self.talk();
        match talk.now.state {
            State::Off | State::Finishing => {}
            // Nothing was heard, so there is nothing to wait for.
            State::Starting | State::Asking if talk.before.is_zero() => {
                talk.end(Heard::Over);
                talk.order(None);
                drop(talk);
                (self.0.shared.wake)();
            }
            State::Starting | State::Asking | State::Listening | State::Paused => {
                talk.turn(State::Finishing, Instant::now());
                talk.order(Some(Order::Finish));
            }
        }
    }

    /// Stop at once and forget what the part hasn't taken yet. Nothing follows.
    pub fn cancel(&self) {
        self.0.shared.cancel();
    }

    /// What to draw. It never waits.
    pub fn now(&self) -> Now {
        let talk = self.talk();
        let open = talk.open.map(|open| open.elapsed()).unwrap_or_default();
        Now {
            seconds: (talk.before + open).as_secs(),
            ..talk.now.clone()
        }
    }

    /// What is new for the text, in order. Each piece comes once.
    pub fn heard(&self) -> Vec<Heard> {
        std::mem::take(&mut self.talk().heard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listening() -> Voice {
        let voice = Voice::pretend();
        voice.start();
        voice.say(r#"{"is":"listening"}"#);
        voice
    }

    #[test]
    fn the_key_is_offered_only_where_somebody_can_be_heard() {
        assert!(Voice::pretend().can_listen());
        // An embedded helper belongs to the other Mac during an SSH session.
        let remote = ["SSH_CONNECTION", "SSH_TTY"]
            .into_iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
        assert_eq!(
            Voice::new(|| ()).can_listen(),
            cfg!(voice_inside) && !remote
        );
    }

    #[test]
    fn words_stay_a_draft_changes_and_the_end_comes_once() {
        let voice = Voice::pretend();
        assert_eq!(voice.now(), Now::default(), "nothing listens by itself");
        voice.say(r#"{"is":"listening"}"#);
        assert_eq!(voice.now().state, State::Off, "only a key starts it");

        voice.start();
        assert_eq!(voice.now().state, State::Starting);
        voice.say(r#"{"is":"listening"}"#);
        assert_eq!(
            (voice.now().state, voice.now().note),
            (State::Listening, None)
        );

        voice.say(r#"{"is":"draft","text":"add a"}"#);
        voice.say(r#"{"is":"draft","text":"add a test"}"#);
        assert_eq!(voice.now().draft, "add a test");
        assert_eq!(voice.heard(), []);
        voice.say(r#"{"is":"words","text":"Add a test."}"#);
        assert_eq!(voice.now().draft, "");
        assert_eq!(voice.heard(), [Heard::Words("Add a test.".into())]);

        voice.finish();
        assert_eq!(voice.now().state, State::Finishing);
        voice.say(r#"{"is":"words","text":"Then run it."}"#);
        voice.say(r#"{"is":"over"}"#);
        voice.say(r#"{"is":"over"}"#);
        let last = [Heard::Words("Then run it.".into()), Heard::Over];
        assert_eq!(voice.heard(), last);
        assert_eq!(voice.now(), Now::default());
    }

    #[test]
    fn a_pause_closes_the_microphone_and_escape_forgets_what_is_left() {
        let voice = listening();
        voice.say(r#"{"is":"level","level":9}"#);
        assert_eq!(voice.now().levels, [0, 0, 0, 0, 0, 0, 7]);
        voice.pause();
        assert_eq!(
            (voice.now().state, voice.now().levels),
            (State::Paused, [0; LEVELS])
        );
        voice.say(r#"{"is":"level","level":3}"#);
        assert_eq!(voice.now().levels, [0; LEVELS], "a late level says nothing");
        voice.resume();
        assert_eq!(voice.now().state, State::Starting, "not open again so far");
        voice.say(r#"{"is":"listening"}"#);
        assert_eq!(voice.now().state, State::Listening);

        voice.say(r#"{"is":"words","text":"Never mind."}"#);
        voice.cancel();
        assert_eq!((voice.now(), voice.heard()), (Now::default(), vec![]));
        voice.say(r#"{"is":"words","text":"Too late."}"#);
        assert_eq!(voice.heard(), []);
        voice.finish();
        assert_eq!(voice.heard(), [], "nothing listens, so nothing follows");
    }

    #[test]
    fn a_yes_to_macos_opens_no_microphone_yet() {
        let voice = Voice::pretend();
        voice.start();
        voice.say(r#"{"is":"asking"}"#);
        assert!(voice.now().note.unwrap().contains("microphone"));
        voice.say(r#"{"is":"allowed"}"#);
        voice.say(r#"{"is":"listening"}"#);
        assert_eq!(voice.now(), Now::default());
        let last = "macOS allows the microphone now. Press F2 to speak.";
        assert_eq!(voice.heard(), [Heard::Failed(last.into())]);
    }

    #[test]
    fn a_missing_language_is_fetched_after_a_yes_and_nothing_listens_after_it() {
        let voice = Voice::pretend();
        voice.agree();
        voice.start();
        voice.agree();
        assert_eq!(voice.now().state, State::Starting, "nobody asked so far");
        voice.say(r#"{"is":"missing","language":"German","megabytes":600}"#);
        let now = voice.now();
        assert_eq!(now.state, State::Asking);
        let question = "Download German for speech from Apple? It takes about 600 MB.";
        assert_eq!(now.note.as_deref(), Some(question));
        assert_eq!(voice.talk().orders, [], "only a yes fetches it");

        voice.agree();
        assert_eq!(voice.talk().orders, [Order::Fetch]);
        voice.say(r#"{"is":"fetching","language":"German"}"#);
        let now = voice.now();
        assert_eq!(now.state, State::Starting);
        assert_eq!(now.note.as_deref(), Some("Apple sends German for speech."));
        voice.say(r#"{"is":"fetched","language":"German"}"#);
        assert_eq!(voice.now(), Now::default(), "the yes was for the download");
        let last = "German for speech is here. Press F2 to speak.";
        assert_eq!(voice.heard(), [Heard::Failed(last.into())]);

        voice.start();
        voice.say(r#"{"is":"missing","language":"German","megabytes":600}"#);
        voice.cancel();
        assert_eq!((voice.now(), voice.heard()), (Now::default(), vec![]));
    }

    fn line(text: &str) -> Line {
        serde_json::from_str(text).unwrap()
    }

    /// A conversation in which the microphone has been open since `at`.
    fn open(at: Instant) -> Talk {
        let mut talk = Talk::new(1, at);
        talk.turn(State::Starting, at);
        assert!(talk.take(line(r#"{"is":"listening"}"#), at));
        talk
    }

    #[test]
    fn levels_and_drafts_make_the_screen_look_at_most_ten_times_a_second() {
        let start = Instant::now();
        let mut talk = open(start);
        let looks = (0..1000)
            .filter(|ms| {
                let at = start + Duration::from_millis(*ms);
                let draft = format!(r#"{{"is":"draft","text":"word {ms}"}}"#);
                let level = talk.take(line(r#"{"is":"level","level":4}"#), at);
                talk.take(line(&draft), at) || level
            })
            .count();
        assert_eq!(looks, 10);
        assert_eq!(talk.now.draft, "word 999", "the next look shows the newest");
        // Words that stay never wait.
        let words = line(r#"{"is":"words","text":"Word."}"#);
        assert!(talk.take(words, start + Duration::from_millis(999)));
    }

    #[test]
    fn two_minutes_without_a_word_or_a_key_end_it() {
        let limits = Limits::default();
        let start = Instant::now();
        let after = |secs| start + Duration::from_secs(secs);
        let level = || line(r#"{"is":"level","level":1}"#);
        let over = Heard::Failed("Voice ended after two minutes without a word.".into());

        // Sounds that aren't words don't count, and neither does an empty piece.
        let mut talk = open(start);
        for secs in 0..120 {
            talk.take(level(), after(secs));
            talk.take(line(r#"{"is":"words","text":" "}"#), after(secs));
            assert!(!talk.late(after(secs), &limits), "{secs}");
        }
        assert!(talk.late(after(120), &limits));
        assert_eq!(
            (talk.now.state, &talk.heard[..]),
            (State::Off, &[over.clone()][..])
        );
        assert!(!talk.late(after(500), &limits), "it ends once");

        // A word does, and the draft that never became words stays.
        let mut talk = open(start);
        for secs in 0..180 {
            talk.take(level(), after(secs));
            if secs == 60 {
                talk.take(line(r#"{"is":"draft","text":"so then"}"#), after(secs));
            }
            assert!(!talk.late(after(secs), &limits), "{secs}");
        }
        assert!(talk.late(after(180), &limits));
        assert_eq!(talk.heard, [Heard::Words("so then".into()), over.clone()]);

        // The same while it is paused, and while a question waits for its answer.
        let missing = r#"{"is":"missing","language":"German","megabytes":600}"#;
        for state in [State::Paused, State::Asking, State::Starting] {
            let mut talk = open(start);
            talk.turn(state, start);
            if state == State::Asking {
                talk.turn(State::Starting, start);
                assert!(talk.take(line(missing), start));
            }
            for secs in (0..120).filter(|_| state == State::Starting) {
                // macOS asks about the microphone, and nobody is there.
                talk.take(line(r#"{"is":"asking"}"#), after(secs));
            }
            assert!(!talk.late(after(119), &limits), "{state:?}");
            assert!(talk.late(after(120), &limits), "{state:?}");
            assert_eq!(talk.heard, std::slice::from_ref(&over), "{state:?}");
        }
    }

    #[test]
    fn a_recognizer_that_never_answers_gets_a_second_and_a_half_and_no_word_is_lost() {
        let limits = Limits::default();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut talk = open(start);
        talk.take(line(r#"{"is":"words","text":"Open the folder,"}"#), start);
        talk.take(line(r#"{"is":"draft","text":"then test"}"#), start);
        // Nothing answers the pause, and after Enter one more word comes, but no end.
        talk.turn(State::Paused, after(100));
        talk.turn(State::Finishing, after(1000));
        talk.take(line(r#"{"is":"draft","text":"then test it"}"#), after(2000));
        talk.take(line(r#"{"is":"level","level":3}"#), after(3000));
        assert!(!talk.late(after(3499), &limits));
        assert!(talk.late(after(3500), &limits));
        let why = "The last words may be wrong or missing. Read the text before you press Enter.";
        let words = |text: &str| Heard::Words(text.into());
        let all = [
            words("Open the folder,"),
            words("then test it"),
            Heard::Failed(why.into()),
        ];
        assert_eq!(talk.heard, all);
    }

    #[test]
    fn enter_starts_nothing_with_a_word_that_the_recognizer_never_confirmed() {
        let voice = listening();
        voice.finish();
        voice.say(r#"{"is":"draft","text":"no"}"#);
        voice.say(r#"{"is":"over"}"#);
        let heard = voice.heard();
        let [Heard::Words(words), Heard::Failed(why)] = &heard[..] else {
            panic!("{heard:?}");
        };
        assert!(words == "no" && why.contains("Read the text"), "{why}");

        // Mostly it takes such a word back.
        let voice = listening();
        voice.say(r#"{"is":"draft","text":"no"}"#);
        voice.finish();
        voice.say(r#"{"is":"words","text":""}"#);
        voice.say(r#"{"is":"over"}"#);
        assert_eq!(voice.heard(), [Heard::Over]);
    }

    #[test]
    fn a_long_download_goes_on_as_long_as_macos_works_on_it() {
        let limits = Limits::default();
        let start = Instant::now();
        let mut talk = Talk::new(1, start);
        talk.turn(State::Starting, start);
        let after = |secs| start + Duration::from_secs(secs);
        let fetching = r#"{"is":"fetching","language":"German"}"#;
        let news = (0..600).filter(|secs| {
            assert!(!talk.late(after(*secs), &limits));
            talk.take(line(fetching), after(*secs))
        });
        assert_eq!(news.count(), 1, "the screen looks once");
        assert!(talk.late(after(609), &limits));
        let last = "Voice didn't start. Press F2 to try again.";
        assert_eq!(talk.heard, [Heard::Failed(last.into())]);
    }

    #[test]
    fn a_mac_that_slept_is_told_from_one_that_waited() {
        let (running, wall) = (Instant::now(), SystemTime::now());
        let mut clocks = Clocks { running, wall };
        let minute = Duration::from_secs(60);
        assert!(!clocks.slept(running + minute, wall + minute));
        let running = running + minute;
        let second = Duration::from_secs(1);
        assert!(clocks.slept(running + second, wall + minute + minute));
        let wall = wall + minute + minute;
        assert!(!clocks.slept(running + second * 2, wall + second), "once");
        // Somebody sets the clock back.
        assert!(!clocks.slept(running + second * 3, wall - minute));
    }

    #[test]
    fn everything_that_keeps_it_from_listening_is_one_sentence() {
        for why in [
            "denied",
            "microphone",
            "lost",
            "language",
            "fetch",
            "a new one",
        ] {
            let voice = Voice::pretend();
            voice.start();
            voice.say(&format!(r#"{{"is":"failed","why":"{why}"}}"#));
            let heard = voice.heard();
            let [Heard::Failed(said)] = &heard[..] else {
                panic!("{why}: {heard:?}")
            };
            assert!(said.ends_with('.') && said.len() < 90, "{said}");
            let settings = "System Settings, Privacy & Security, Microphone";
            assert_eq!(said.contains(settings), why == "denied", "{said}");
            assert_eq!(voice.now(), Now::default());
        }
    }

    /// A voice with this shell script in the place of the program, and what tells the screen
    /// to look again.
    fn stand_in(script: &str, limits: Limits) -> (Voice, Receiver<()>) {
        let script = script.to_owned();
        let program = move || {
            let mut command = Command::new(vapor_os::process::posix_shell().unwrap());
            command.args(["-c", &script]);
            Ok(command)
        };
        let (into, looks) = mpsc::channel();
        let wake = move || {
            let _ = into.send(());
        };
        (Voice::with(Some(Box::new(program)), wake, limits), looks)
    }

    /// Nothing below waits this long, unless something is broken. Then a program that should
    /// have ended by itself is still there, because nobody kills it.
    fn patient() -> Limits {
        let long = Duration::from_secs(20);
        Limits {
            starts: long,
            speaks: long,
            finishes: long,
            silence: long,
            ends: long * 100,
            leaves: long,
        }
    }

    const SHORT: Duration = Duration::from_millis(20);

    /// Looks whenever the screen would, until it sees this.
    fn until(voice: &Voice, looks: &Receiver<()>, seen: impl Fn(&Now) -> bool) -> Now {
        loop {
            let now = voice.now();
            if seen(&now) {
                return now;
            }
            if looks.recv_timeout(Duration::from_secs(20)).is_err() {
                panic!("nothing new after {now:?}, {:?}", voice.heard());
            }
        }
    }

    /// Everything that it hears until the end.
    fn all(voice: &Voice, looks: &Receiver<()>) -> Vec<Heard> {
        until(voice, looks, |now| now.state == State::Off);
        voice.heard()
    }

    /// The screen closes. The program must be gone then, whose number was its first word.
    fn closed(voice: Voice, number: &str) {
        drop(voice);
        let number = number.parse().unwrap();
        assert_eq!(vapor_os::process::is_alive(number), Some(false));
    }

    const NUMBER: &str = r#"echo '{"is":"draft","text":"'$$'"}'; "#;
    const LISTENS: &str = r#"echo '{"is":"listening"}'; "#;

    #[test]
    fn a_program_gets_what_the_keys_ask_for_and_goes_when_it_is_over() {
        let script = r#"
            while read -r order; do
                case $order in
                    pause) echo '{"is":"words","text":"Add a test."}' ;;
                    resume) echo '{"is":"listening"}' ;;
                    finish) echo '{"is":"words","text":"Then run it."}'; echo '{"is":"over"}' ;;
                esac
            done"#;
        let (voice, looks) = stand_in(&format!("{LISTENS}{NUMBER}{script}"), patient());
        assert_eq!(voice.now(), Now::default(), "nothing listens by itself");
        voice.start();
        voice.start();
        let number = until(&voice, &looks, |now| !now.draft.is_empty()).draft;
        assert_eq!(voice.now().state, State::Listening);
        voice.pause();
        assert_eq!(voice.now().state, State::Paused, "the key doesn't wait");
        until(&voice, &looks, |now| now.draft.is_empty());
        assert_eq!(voice.heard(), [Heard::Words("Add a test.".into())]);
        voice.resume();
        until(&voice, &looks, |now| now.state == State::Listening);
        voice.finish();
        let last = [Heard::Words("Then run it.".into()), Heard::Over];
        assert_eq!(all(&voice, &looks), last);
        closed(voice, &number);
    }

    #[test]
    fn no_program_stays_when_the_screen_closes_or_escape_comes() {
        // It ends as the real one does, when its input closes. Only then its output closes too.
        let script = format!("{LISTENS}{NUMBER}exec cat");
        let (voice, looks) = stand_in(&script, patient());
        voice.start();
        let number = until(&voice, &looks, |now| !now.draft.is_empty()).draft;
        voice.cancel();
        assert_eq!((voice.now(), voice.heard()), (Now::default(), vec![]));
        closed(voice, &number);

        let (voice, looks) = stand_in(&script, patient());
        voice.start();
        let number = until(&voice, &looks, |now| !now.draft.is_empty()).draft;
        closed(voice, &number);
    }

    #[test]
    fn a_program_that_hangs_ends_in_a_sentence_and_is_killed() {
        let limits = Limits {
            speaks: SHORT,
            ends: SHORT,
            ..patient()
        };
        let (voice, looks) = stand_in(&format!("{NUMBER}{LISTENS}exec sleep 600"), limits);
        voice.start();
        let heard = all(&voice, &looks);
        let [Heard::Words(number), Heard::Failed(why)] = &heard[..] else {
            panic!("{heard:?}")
        };
        assert_eq!(why, "Voice stopped. Press F2 to go on.");
        closed(voice, number);

        // One that never says anything, and one that never hands over the last words.
        let starts = Limits {
            starts: SHORT,
            ends: SHORT,
            ..patient()
        };
        let (voice, looks) = stand_in("exec sleep 600", starts);
        voice.start();
        let why = "Voice didn't start. Press F2 to try again.";
        assert_eq!(all(&voice, &looks), [Heard::Failed(why.into())]);

        let finishes = Limits {
            finishes: SHORT,
            ends: SHORT,
            ..patient()
        };
        let (voice, looks) = stand_in(&format!("{LISTENS}{NUMBER}exec sleep 600"), finishes);
        voice.start();
        until(&voice, &looks, |now| !now.draft.is_empty());
        voice.pause();
        voice.finish();
        let heard = all(&voice, &looks);
        assert!(
            matches!(&heard[..], [Heard::Words(_), Heard::Failed(why)] if why.contains("last words"))
        );
    }

    #[test]
    fn a_program_that_prints_rubbish_changes_nothing_and_ends() {
        let limits = Limits {
            starts: SHORT,
            ends: SHORT,
            ..patient()
        };
        for rubbish in [r#"yes '{"is":"song"}'"#, "cat /dev/zero", "yes"] {
            let (voice, looks) = stand_in(&format!("exec {rubbish}"), limits);
            voice.start();
            let why = "Voice didn't start. Press F2 to try again.";
            assert_eq!(
                all(&voice, &looks),
                [Heard::Failed(why.into())],
                "{rubbish}"
            );
        }
        // Between rubbish, a line that means something still counts.
        let long = format!("head -c 200000 /dev/zero; echo; {LISTENS}exec cat");
        let (voice, looks) = stand_in(&long, patient());
        voice.start();
        until(&voice, &looks, |now| now.state == State::Listening);
    }

    #[test]
    fn a_program_that_dies_or_cannot_start_ends_in_a_sentence() {
        let (voice, looks) = stand_in(
            &format!(r#"{LISTENS}echo '{{"is":"draft","text":"so"}}'"#),
            patient(),
        );
        voice.start();
        let why = "Voice stopped. Press F2 to go on.";
        let last = [Heard::Words("so".into()), Heard::Failed(why.into())];
        assert_eq!(all(&voice, &looks), last);
        // The next F2 starts another one.
        voice.start();
        assert_eq!(all(&voice, &looks), last);

        let nothing: Program = Box::new(|| Ok(Command::new("/nowhere/vapor-voice")));
        let refused: Program = Box::new(|| Err("This Mac is too old.".into()));
        let didnt = "Voice didn't start. Press F2 to try again.";
        for (program, why) in [(nothing, didnt), (refused, "This Mac is too old.")] {
            let (into, looks) = mpsc::channel();
            let wake = move || {
                let _ = into.send(());
            };
            let voice = Voice::with(Some(program), wake, patient());
            voice.start();
            assert_eq!(all(&voice, &looks), [Heard::Failed(why.into())]);
        }
    }

    // [prompt.voice] Both recordings use the Mac's speech recognizer. Keep each
    // test's turn until its helper exits, including the pause and restart.
    #[cfg(voice_inside)]
    static DICTATION: Mutex<()> = Mutex::new(());

    /// The program that this build carries. It hears what a voice of this Mac has recorded, and a
    /// quiet room after that.
    #[cfg(voice_inside)]
    fn real(folder: &std::path::Path, prompt: &str) -> (Voice, Receiver<()>) {
        let said = Command::new("say")
            .args(["--file-format=WAVE", "--data-format=LEI16@22050"])
            .args(["-o", "prompt.wav", prompt])
            .current_dir(folder)
            .status();
        assert!(said.unwrap().success());
        program::embedded(folder).unwrap();
        let listen = "echo $$ >number; exec env -i ./vapor-voice --sound prompt.wav";
        stand_in(&format!("cd '{}'; {listen}", folder.display()), patient())
    }

    #[cfg(voice_inside)]
    #[test]
    fn the_real_program_hears_a_recorded_prompt_with_a_pause_in_it() {
        let _recording = DICTATION.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = tempfile::tempdir().unwrap();
        let prompt = "Open the website folder. [[slnc 2000]] Then write a test for the footer.";
        let (voice, looks) = real(folder.path(), prompt);
        // Waits for a word, also in the draft when it needn't stay. Answers with all that stays.
        let mut words = String::new();
        let mut hears = |word: &str, stays: bool| {
            loop {
                for heard in voice.heard() {
                    match heard {
                        Heard::Words(text) => words += &fitted(&words, &text.to_lowercase(), ""),
                        Heard::Over => {}
                        Heard::Failed(why) => panic!("{why}"),
                    }
                }
                let now = voice.now();
                if words.contains(word) || !stays && now.draft.contains(word) {
                    return words.clone();
                }
                let more = looks.recv_timeout(Duration::from_secs(20));
                assert!(more.is_ok(), "no {word} in {words}, {now:?}");
            }
        };

        // Pause in the recorded silence. On a busy Mac the first draft can
        // arrive after the second sentence has already played.
        let loud = |now: &Now| now.levels.iter().any(|level| *level > 2);
        voice.start();
        until(&voice, &looks, loud);
        until(&voice, &looks, |now| now.levels == [0; LEVELS]);
        voice.pause();
        let first = hears("folder", true);
        assert!(
            first.contains("website") && !first.contains("test"),
            "{first}"
        );
        voice.resume();
        until(&voice, &looks, loud);
        hears("footer", false);
        voice.finish();
        let all = hears("footer", true);
        assert!(all.starts_with(&first) && all.contains("test"), "{all}");
        until(&voice, &looks, |now| now.state == State::Off);

        voice.start();
        until(&voice, &looks, |now| now.state == State::Listening);
        let number = std::fs::read_to_string(folder.path().join("number")).unwrap();
        closed(voice, number.trim());
    }

    /// Alone, Apple's recognizer writes "no" and "yes" where nobody speaks, and then Enter would
    /// start a session or answer a question with it. Without the detector, 17 of 20 runs failed.
    #[cfg(voice_inside)]
    #[test]
    fn pauses_in_a_quiet_room_before_enter_add_no_word() {
        let _recording = DICTATION.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = tempfile::tempdir().unwrap();
        let (voice, looks) = real(folder.path(), "Open the website folder.");
        voice.start();
        let said = until(&voice, &looks, |now| now.draft.contains("folder")).seconds;
        for second in 2..10 {
            until(&voice, &looks, |now| now.seconds >= said + second);
            voice.pause();
            voice.resume();
        }
        until(&voice, &looks, |now| now.seconds >= said + 10);
        voice.finish();
        let heard = all(&voice, &looks);
        let [Heard::Words(words), Heard::Over] = &heard[..] else {
            panic!("{heard:?}");
        };
        assert_eq!(words.trim_end_matches('.'), "Open the website folder");
    }

    #[test]
    fn an_escape_before_the_program_runs_starts_none() {
        let folder = tempfile::tempdir().unwrap();
        let mark = folder.path().join("ran");
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let program = {
            let mark = mark.clone();
            move || {
                let _ = wait.lock().unwrap().recv();
                let mut command = Command::new("touch");
                command.arg(&mark);
                Ok(command)
            }
        };
        let voice = Voice::with(Some(Box::new(program)), || (), patient());
        voice.start();
        voice.cancel();
        drop(go);
        drop(voice);
        assert!(!mark.exists());
    }

    #[test]
    fn a_line_that_means_nothing_changes_nothing() {
        let voice = listening();
        let before = voice.now();
        for line in [
            "",
            "{",
            "[]",
            "null",
            r#"{"is":"song"}"#,
            r#"{"is":"level"}"#,
        ] {
            voice.say(line);
        }
        assert_eq!((voice.now(), voice.heard()), (before, vec![]));
        voice.say("{\"is\":\"draft\",\"text\":\" a\\u001b[2J\\n b\\u202e \"}");
        assert_eq!(voice.now().draft, "a [2J b");
    }

    #[test]
    fn words_get_the_spaces_they_need() {
        assert_eq!(fitted("", "Add a test.", ""), "Add a test.");
        assert_eq!(fitted("First.", "Then", ""), " Then");
        assert_eq!(fitted("Look at ", "this", "file"), "this ");
        assert_eq!(fitted("Look at", "this", ", then"), " this");
        assert_eq!(fitted("Run it", ", then stop.", ""), ", then stop.");
        assert_eq!(fitted("Use (", "this", ")"), "this");
    }
}
