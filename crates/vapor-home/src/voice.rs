// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Speaking a prompt. A small program beside Vapor listens and turns speech into words, and
//! this file is the only one that talks to it.
//!
//! Nothing here draws, and nothing here listens by itself: only [`Voice::start`] and
//! [`Voice::resume`] open the microphone, and both follow a key that the person pressed. No
//! sound reaches this process. It gets words, and how loud it is.
//!
//! The prompt reads [`Voice::now`] when it draws. Vapor calls `changed` when there is
//! something new, and there the prompt takes [`Voice::heard`].

use serde::Deserialize;
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How many levels the drawing shows.
pub const LEVELS: usize = 7;
/// The level moves at most ten times a second, whatever the program sends.
const LEVEL_EVERY: Duration = Duration::from_millis(100);

/// What changes the text of the prompt.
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
    /// The microphone is closed, and the program waits for [`Voice::resume`].
    Paused,
    /// The microphone is closed, and the last words are on their way.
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
    /// macOS asks the person about the microphone.
    Asking,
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
}

/// What a key asks of the program that listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Fetch,
    Pause,
    Resume,
    Finish,
}

/// One conversation with that program. It only counts and remembers, so that a test can play
/// both sides of it.
#[derive(Debug, Default)]
struct Talk {
    now: Now,
    heard: Vec<Heard>,
    orders: VecDeque<Order>,
    /// Since when the microphone is open.
    open: Option<Instant>,
    /// How long it was open before that.
    before: Duration,
    /// When the level last moved.
    level: Option<Instant>,
}

impl Talk {
    /// Close the microphone's clock and its level.
    fn close(&mut self, at: Instant) {
        if let Some(open) = self.open.take() {
            self.before += at.duration_since(open);
        }
        self.now.levels = [0; LEVELS];
    }

    fn end(&mut self, last: Heard) {
        self.orders.clear();
        self.now = Now::default();
        self.heard.push(last);
    }

    /// Takes one line of the program. The answer says whether the screen should look again.
    fn line(&mut self, line: &str, at: Instant) -> bool {
        // A line from a newer or a broken program says nothing.
        let Ok(line) = serde_json::from_str(line) else {
            return false;
        };
        if self.now.state == State::Off {
            return false;
        }
        match line {
            Line::Asking => {
                self.now.note =
                    Some("macOS asks about the microphone. Choose Allow to speak.".into());
            }
            Line::Missing {
                language,
                megabytes,
            } => {
                if self.now.state != State::Starting {
                    return false;
                }
                self.now.state = State::Asking;
                self.now.note = Some(format!(
                    "Download {} for speech from Apple? It takes about {megabytes} MB.",
                    tidy(&language)
                ));
            }
            Line::Fetching { language } => {
                if self.now.state != State::Starting {
                    return false;
                }
                let note = format!("Apple sends {} for speech.", tidy(&language));
                return self.now.note.replace(note.clone()) != Some(note);
            }
            Line::Fetched { language } => {
                let language = tidy(&language);
                self.end(Heard::Failed(format!(
                    "{language} for speech is here. Press F2 to speak."
                )));
            }
            Line::Listening => {
                if self.now.state != State::Starting {
                    return false;
                }
                self.now.state = State::Listening;
                self.now.note = None;
                self.open = Some(at);
            }
            Line::Level { level } => {
                let soon = self
                    .level
                    .is_some_and(|last| at.duration_since(last) < LEVEL_EVERY);
                if soon || self.now.state != State::Listening {
                    return false;
                }
                self.level = Some(at);
                self.now.levels.rotate_left(1);
                self.now.levels[LEVELS - 1] = level.min(7);
            }
            Line::Draft { text } => self.now.draft = tidy(&text),
            Line::Words { text } => {
                self.now.draft.clear();
                let text = tidy(&text);
                if !text.is_empty() {
                    self.heard.push(Heard::Words(text));
                }
            }
            Line::Over => self.end(Heard::Over),
        }
        true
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

struct Shared {
    talk: Mutex<Talk>,
    /// Makes the loop call the prompt's `changed`. Any thread may do it.
    wake: Box<dyn Fn() + Send + Sync>,
    /// In a test the lines come from [`Voice::say`].
    pretend: bool,
}

/// The one voice of a screen. A copy is the same voice.
#[derive(Clone)]
pub struct Voice(Arc<Shared>);

impl fmt::Debug for Voice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Voice").field(&self.talk().now).finish()
    }
}

impl Voice {
    /// `wake` makes the loop call the prompt's `changed`, as `Event::Learned` does.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self(Arc::new(Shared {
            talk: Mutex::default(),
            wake: Box::new(wake),
            pretend: false,
        }))
    }

    /// For tests and pictures: no program runs, no microphone opens, and [`Voice::say`] gives
    /// it the program's lines.
    pub fn pretend() -> Self {
        Self(Arc::new(Shared {
            talk: Mutex::default(),
            wake: Box::new(|| ()),
            pretend: true,
        }))
    }

    /// One line of the program, for a voice from [`Voice::pretend`]:
    /// `{"is":"listening"}`, `{"is":"level","level":5}`, `{"is":"draft","text":"add a"}`,
    /// `{"is":"words","text":"Add a test."}`, `{"is":"over"}`, `{"is":"asking"}`,
    /// `{"is":"missing","language":"German","megabytes":600}`, or
    /// `{"is":"fetching","language":"German"}` and `{"is":"fetched","language":"German"}`.
    pub fn say(&self, line: &str) {
        if self.0.pretend {
            self.talk().line(line, Instant::now());
        }
    }

    fn talk(&self) -> MutexGuard<'_, Talk> {
        self.0.talk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Listen. Every start ends with one [`Heard::Over`] or one [`Heard::Failed`], unless
    /// [`Voice::cancel`] comes first. While one start is under way, another does nothing.
    pub fn start(&self) {
        let mut talk = self.talk();
        if talk.now.state != State::Off {
            return;
        }
        *talk = Talk {
            heard: std::mem::take(&mut talk.heard),
            ..Talk::default()
        };
        talk.now.state = State::Starting;
        if !self.0.pretend {
            talk.end(Heard::Failed(
                "Voice isn't part of this build of Vapor yet.".into(),
            ));
            drop(talk);
            (self.0.wake)();
        }
    }

    /// Yes to the question in [`Now::note`].
    pub fn agree(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Asking {
            talk.now.state = State::Starting;
            talk.now.note = None;
            talk.orders.push_back(Order::Fetch);
        }
    }

    /// Close the microphone and keep the words. After two minutes it ends by itself.
    pub fn pause(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Listening {
            talk.close(Instant::now());
            talk.now.state = State::Paused;
            talk.orders.push_back(Order::Pause);
        }
    }

    pub fn resume(&self) {
        let mut talk = self.talk();
        if talk.now.state == State::Paused {
            talk.now.state = State::Starting;
            talk.orders.push_back(Order::Resume);
        }
    }

    /// Close the microphone and hand over the last words. [`Heard::Over`] comes after them, or
    /// [`Heard::Failed`], within a few seconds. When nothing listens, nothing follows.
    pub fn finish(&self) {
        let mut talk = self.talk();
        match talk.now.state {
            State::Off | State::Finishing => {}
            // Nothing was heard, so there is nothing to wait for.
            State::Starting | State::Asking if talk.before.is_zero() => {
                talk.end(Heard::Over);
                drop(talk);
                (self.0.wake)();
            }
            State::Starting | State::Asking | State::Listening | State::Paused => {
                talk.close(Instant::now());
                talk.now.state = State::Finishing;
                talk.now.note = None;
                talk.orders.push_back(Order::Finish);
            }
        }
    }

    /// Stop at once and forget what the prompt hasn't taken yet. Nothing follows.
    pub fn cancel(&self) {
        *self.talk() = Talk::default();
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
    fn words_stay_a_draft_changes_and_the_end_comes_once() {
        let voice = Voice::pretend();
        assert_eq!(voice.now(), Now::default(), "nothing listens by itself");
        voice.say(r#"{"is":"listening"}"#);
        assert_eq!(voice.now().state, State::Off, "only a key starts it");

        voice.start();
        assert_eq!(voice.now().state, State::Starting);
        voice.say(r#"{"is":"asking"}"#);
        assert!(voice.now().note.unwrap().contains("microphone"));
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

    #[test]
    fn the_level_moves_at_most_ten_times_a_second() {
        let mut talk = Talk::default();
        let start = Instant::now();
        talk.now.state = State::Listening;
        let moved = (0..1000)
            .filter(|ms| {
                let at = start + Duration::from_millis(*ms);
                talk.line(r#"{"is":"level","level":4}"#, at)
            })
            .count();
        assert_eq!(moved, 10);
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
