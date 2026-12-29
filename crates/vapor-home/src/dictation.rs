// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A text field that somebody speaks into. [`crate::voice`] listens, and a [`Dictation`] gives
//! it four keys and puts what it hears into the field.
//!
//! F2 and Space pause and go on, Esc takes back what was said, and Enter sends the text once the
//! last words are there. Any other key closes the microphone, keeps the words, and does its own
//! work, so nobody has to leave a mode before they can type.
//!
//! After Enter, the text stays as it is until it goes out, and only the last words still change
//! in it. Whatever is typed, pasted, or fetched meanwhile waits for the next text. When the last
//! words don't come, nothing goes out, because somebody has to read the text first.
//!
//! The part that has the field calls [`Dictation::hear`] in its `changed` and before each key,
//! hands every key to [`Dictation::key`] and every paste to [`Dictation::paste`] first, and calls
//! [`Dictation::stop`] when the person goes on in another way.

use std::mem;
use std::sync::{Arc, Mutex, PoisonError};

use crate::cursor::Field;
use crate::fit::Token;
use crate::guide;
use crate::view::{Code, Key, Tone};
use crate::voice::{Heard, MICROPHONE_DENIED, Now, State, Voice, fitted};

/// Shared slot for a floating macOS Microphone guide, guarded by a generation counter so a
/// background launch that completes after cancellation is closed immediately.
#[derive(Debug, Default)]
struct GuideSlot {
    generation: u64,
    handle: Option<guide::Handle>,
}

impl GuideSlot {
    fn bump_and_close(&mut self) -> u64 {
        self.generation += 1;
        if let Some(mut handle) = self.handle.take() {
            handle.close();
        }
        self.generation
    }

    fn install_if_current(&mut self, generation: u64, mut handle: guide::Handle) {
        if self.generation == generation {
            if let Some(mut old) = self.handle.replace(handle) {
                old.close();
            }
        } else {
            handle.close();
        }
    }
}

/// The voice of one field.
#[derive(Debug, Clone, Default)]
pub struct Dictation {
    /// Only a running terminal has one.
    voice: Option<Voice>,
    /// The person wants a screen that keeps still, so a word stands in the place of the level.
    still: bool,
    spoken: Option<Spoken>,
    /// Last attempt failed because macOS denied microphone permission for Rex Server.
    microphone_denied: bool,
    /// Active floating macOS guide beside System Settings, if opened from the denied notice.
    guide: Arc<Mutex<GuideSlot>>,
}

/// From F2 until the last words are there.
#[derive(Debug, Clone)]
struct Spoken {
    /// The text and the cursor before it, which Esc brings back.
    text: String,
    at: usize,
    /// The closed session that the text came from.
    of: Option<String>,
    /// What the last words take the place of, once the person has gone on.
    draft: Option<Draft>,
    /// Enter was pressed, so the text goes out after the last words.
    send: bool,
    /// What came after that Enter.
    next: Vec<Later>,
}

/// What somebody did after an Enter that waited for the last words. It belongs to the next text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Later {
    Key(Key),
    Paste(String),
}

/// The words that somebody read when they went on. They stand in the text at once, although the
/// voice may still correct them.
#[derive(Debug, Clone)]
struct Draft {
    from: usize,
    /// The text up to their end. When it has changed, the person has corrected them already.
    text: String,
    /// What was selected in their place. It comes back when nobody says a word. Until the first
    /// one is there, it still stands at the end of `text`.
    instead: String,
    /// There was a word to read.
    said: bool,
    /// The closed session that the text came from while that stood there.
    of: Option<String>,
    /// The last words have come, and more of them go behind them.
    corrected: bool,
}

/// How it ended. All words are in the field then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Over,
    /// Enter was pressed, so the text goes out now. What came after that Enter begins the next
    /// text.
    Send(Vec<Later>),
    /// Nothing goes out, because the person has to look at the words first. The sentence says
    /// what happened.
    Failed(String),
    /// The field is full, so the last words aren't in it, and nothing goes out. What came after
    /// an Enter has no room in it either.
    Full(Vec<Later>),
}

/// What a click on the keys of [`Dictation::keys`] sends. It stands for F2, Esc, and Enter.
pub struct Taps {
    pub speak: String,
    pub cancel: String,
    pub enter: String,
}

impl Dictation {
    pub(crate) fn set_motion(&mut self, enabled: bool) {
        self.still = !enabled;
    }

    /// `motion` is off for somebody who wants a screen that keeps still.
    pub fn new(voice: Voice, motion: bool) -> Self {
        Self {
            voice: Some(voice),
            still: !motion,
            spoken: None,
            microphone_denied: false,
            guide: Arc::default(),
        }
    }

    /// True when the last voice attempt was refused because macOS microphone access is off.
    pub const fn microphone_denied(&self) -> bool {
        self.microphone_denied
    }

    /// Clears the microphone-denied state (e.g. when the person starts typing or retries).
    pub fn clear_microphone_denied(&mut self) {
        self.microphone_denied = false;
    }

    /// Opens macOS Microphone System Settings (and a floating guide beside it when available) on
    /// a background thread so the terminal loop never blocks.
    pub fn open_microphone_settings(&self) {
        let generation = self
            .guide
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bump_and_close();
        let slot = Arc::downgrade(&self.guide);
        std::thread::spawn(move || {
            if let Ok(Some(mut handle)) = guide::open_microphone_settings() {
                if let Some(slot) = slot.upgrade() {
                    slot.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .install_if_current(generation, handle);
                } else {
                    handle.close();
                }
            }
        });
    }

    /// Closes any open floating Microphone guide panel immediately and cancels pending launches.
    pub fn close_guide(&self) {
        self.guide
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bump_and_close();
    }

    /// Whether somebody can speak here at all, so that the screen shows the key for it. Without
    /// that the key says why not.
    pub fn hears(&self) -> bool {
        self.voice.as_ref().is_some_and(Voice::can_listen)
    }

    /// Whether the key does anything here, if only to say why nobody is heard.
    pub const fn answers(&self) -> bool {
        self.voice.is_some()
    }

    /// The field to save while an Enter waits for the last words. A pane that closes before they
    /// come sends nothing, and what was typed since then stands behind the text.
    pub fn kept(&self, field: &Field) -> Option<Field> {
        let next = &self.spoken.as_ref()?.next;
        (!next.is_empty()).then(|| {
            let mut field = field.clone();
            write(&mut field, next.clone());
            field
        })
    }

    /// What was typed and pasted after an Enter that waits for the last words.
    #[cfg(test)]
    pub(crate) fn typed_ahead(&self) -> String {
        let mut field = Field::default();
        let later = self.spoken.iter().flat_map(|spoken| spoken.next.clone());
        write(&mut field, later.collect());
        field.text().to_owned()
    }

    /// Somebody speaks, or [`Dictation::hear`] hasn't given the end of it yet. Vapor doesn't
    /// restart until then.
    pub fn is_open(&self) -> bool {
        self.spoken.is_some()
    }

    /// Enter was pressed, and the last words are on their way. Until then nothing else may change
    /// the text, nor what goes out with it.
    pub fn sends(&self) -> bool {
        self.spoken.as_ref().is_some_and(|spoken| spoken.send)
    }

    fn speaking(&self) -> Option<Now> {
        let now = self.voice.as_ref()?.now();
        (now.state != State::Off).then_some(now)
    }

    /// What it does as long as the heading and the keys belong to it. Somebody who types has
    /// their field back at once, although the last words are still on their way.
    pub fn now(&self) -> Option<Now> {
        self.speaking()
            .filter(|now| now.state != State::Finishing || self.sends())
    }

    /// Enter starts what somebody typed or chose while the last words are on their way, so it
    /// waits for them. False when nothing is on its way.
    pub fn wait(&mut self) -> bool {
        let Some(spoken) = &mut self.spoken else {
            return false;
        };
        spoken.send = true;
        true
    }

    // ---- Keys ----

    /// Opens the microphone, or closes it for a moment and opens it again. F2 does this.
    pub fn speak(&mut self, field: &Field) {
        let Some(voice) = &self.voice else {
            return;
        };
        match voice.now().state {
            State::Off => {
                self.microphone_denied = false;
                self.close_guide();
                self.spoken = Some(Spoken {
                    text: field.text().to_owned(),
                    at: field.at(),
                    of: field.of.clone(),
                    draft: None,
                    send: false,
                    next: Vec::new(),
                });
                voice.start();
            }
            State::Listening => voice.pause(),
            State::Paused => voice.resume(),
            State::Starting => voice.finish(),
            State::Asking => {
                voice.cancel();
                self.spoken = None;
            }
            State::Finishing => {}
        }
    }

    /// True when the key belonged to the voice. Any other key belongs to the field, and the
    /// microphone is closed then.
    pub fn key(&mut self, key: Key, field: &mut Field) -> bool {
        let plain = key == Key::plain(key.code);
        if plain && key.code == Code::F2 && self.voice.is_some() {
            self.speak(field);
            return true;
        }
        // Also when the last words have just come, and nobody has looked yet.
        if let Some(spoken) = self.spoken.as_mut().filter(|spoken| spoken.send) {
            if key.code == Code::Esc || key.ctrl && key.code == Code::Char('c') {
                // This takes the Enter back, and what came after it goes behind the words.
                spoken.send = false;
                write(field, mem::take(&mut spoken.next));
            } else if !(plain && key.code == Code::Enter) {
                spoken.next.push(Later::Key(key));
            }
            return true;
        }
        let (Some(voice), Some(now)) = (&self.voice, self.speaking()) else {
            return false;
        };
        match (key.code, now.state) {
            (Code::Enter, State::Asking) if plain => voice.agree(),
            (Code::Enter, _) if plain => {
                self.stop(field);
                if let Some(spoken) = &mut self.spoken {
                    spoken.send = true;
                }
            }
            (Code::Char(' '), State::Listening) if plain => voice.pause(),
            (Code::Char(' '), State::Paused) if plain => voice.resume(),
            // The microphone isn't open yet, and it stays closed.
            (Code::Char(' '), State::Starting) if plain => self.stop(field),
            (_, State::Finishing) => return false,
            (Code::Esc, _) => self.take_back(field),
            (Code::Char('c'), _) if key.ctrl => self.take_back(field),
            _ => {
                self.stop(field);
                return false;
            }
        }
        true
    }

    /// True when an Enter waits for the last words. The paste belongs to the next text then, and
    /// the field stays as it is.
    pub fn paste(&mut self, text: &str) -> bool {
        let Some(spoken) = self.spoken.as_mut().filter(|spoken| spoken.send) else {
            return false;
        };
        // A long one comes in pieces.
        match spoken.next.last_mut() {
            Some(Later::Paste(before)) => before.push_str(text),
            _ => spoken.next.push(Later::Paste(text.into())),
        }
        true
    }

    /// The highlight or the whole pane has gone to another place, so an open microphone closes,
    /// and the words stay. True when one was open.
    pub fn hush(&mut self, field: &mut Field) -> bool {
        let open = self.speaking().is_some_and(|now| match now.state {
            State::Listening => true,
            // A question of macOS takes the focus away by itself, and no microphone opens after
            // it before the next F2.
            State::Starting => now.note.is_none(),
            _ => false,
        });
        if open {
            self.stop(field);
        }
        open
    }

    /// Closes the microphone and keeps the words. What the person reads becomes text now, and
    /// the last words take its place in a moment.
    pub fn stop(&mut self, field: &mut Field) {
        let (Some(voice), Some(now)) = (&self.voice, self.speaking()) else {
            return;
        };
        if now.state == State::Finishing {
            return;
        }
        let from = field.sides().0.len();
        let instead = field.selected().unwrap_or_default().to_owned();
        let of = field.of.clone();
        put(field, &now.draft);
        if let Some(spoken) = &mut self.spoken {
            let end = field.text().len() - field.sides().1.len();
            spoken.draft = Some(Draft {
                from,
                text: field.text()[..end].to_owned(),
                instead,
                said: !now.draft.is_empty(),
                of,
                corrected: false,
            });
        }
        voice.finish();
    }

    /// Closes the microphone and takes everything out of the text that came from it. Undo
    /// brings it back.
    fn take_back(&mut self, field: &mut Field) {
        if let Some(voice) = &self.voice {
            voice.cancel();
        }
        if let Some(Spoken { text, at, of, .. }) = self.spoken.take()
            && field.text() != text
        {
            field.go_back(&text, at);
            field.of = of;
        }
    }

    // ---- What it hears ----

    /// Puts what was said since the last look into the field. The answer comes once, when
    /// nothing more follows.
    pub fn hear(&mut self, field: &mut Field) -> Option<End> {
        let voice = self.voice.clone()?;
        let mut end = None;
        for heard in voice.heard() {
            let why = match heard {
                Heard::Words(words) if self.write_down(&words, field) => continue,
                Heard::Words(_) => {
                    voice.cancel();
                    self.microphone_denied = false;
                    let later = self.spoken.take().map(|spoken| spoken.next);
                    return Some(End::Full(later.unwrap_or_default()));
                }
                Heard::Over => None,
                Heard::Failed(why) => Some(why),
            };
            end = Some(self.end(why, field));
        }
        end
    }

    fn end(&mut self, failed: Option<String>, field: &mut Field) -> End {
        self.microphone_denied = failed.as_deref() == Some(MICROPHONE_DENIED);
        if let Some(spoken) = self.spoken.take() {
            // No last words have taken the place of this draft, so nobody said it.
            if let Some(draft) = spoken.draft.filter(|draft| !draft.corrected) {
                correct(field, draft, "");
            }
            if spoken.send && failed.is_none() {
                return End::Send(spoken.next);
            }
            write(field, spoken.next);
        }
        failed.map_or(End::Over, End::Failed)
    }

    /// Puts words into the text that stay as they are. False when they don't fit.
    fn write_down(&mut self, words: &str, field: &mut Field) -> bool {
        let Some(spoken) = &mut self.spoken else {
            return put(field, words);
        };
        let Some(draft) = spoken.draft.take() else {
            return put(field, words);
        };
        let (draft, fits) = correct(field, draft, words);
        spoken.draft = Some(draft);
        fits
    }

    // ---- What it looks like ----

    /// The field to draw. What may still change is dim, and it isn't in the text yet.
    pub fn shown(&self, field: &Field) -> Option<Field> {
        let draft = self.speaking()?.draft;
        let in_text = self.spoken.as_ref().is_some_and(|s| s.draft.is_some());
        if in_text || draft.is_empty() {
            return None;
        }
        let (before, after) = field.sides();
        Some(field.with(&fitted(before, &draft, after)))
    }

    /// `● VOICE · 0:04 ▁▃▆█▅▃▁`, for a heading.
    pub fn head(&self, now: &Now) -> Vec<Token> {
        let hears = now.state == State::Listening;
        let dot = if hears { Tone::Live } else { Tone::Dim };
        let mut words = vec![
            Token::new(dot, "●"),
            Token::new(Tone::Name, "Voice").gap(" "),
        ];
        if now.seconds > 0 || matches!(now.state, State::Listening | State::Paused) {
            let time = format!("{}:{:02}", now.seconds / 60, now.seconds % 60);
            words.push(Token::new(Tone::Text, time).or(90, ""));
        }
        match now.state {
            State::Listening if !self.still => {
                const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
                let level = |level: &u8| LEVELS[usize::from(*level).min(LEVELS.len() - 1)];
                let meter: String = now.levels.iter().map(level).collect();
                words.push(Token::new(Tone::Good, meter).or(10, "").gap(" "));
            }
            State::Listening => words.push(Token::new(Tone::Dim, "listening").or(10, "")),
            State::Paused => words.push(Token::new(Tone::Dim, "paused").or(10, "")),
            _ => {}
        }
        words
    }

    /// `Space pause · Esc cancel · Enter start`. They keep their places until the end. `sign` is
    /// Enter's name, and `does` is what it does with the text.
    pub fn keys(&self, now: &Now, sign: &str, does: &str, taps: Taps) -> Vec<Token> {
        let key = |text: &str, tap: String| Token::new(Tone::Dim, text).tap(tap);
        let space = match now.state {
            State::Asking => None,
            State::Paused => Some("Space resume"),
            _ => Some("Space pause"),
        };
        let does = match now.state {
            State::Asking => "download",
            _ => does,
        };
        let space = space.map(|space| key(space, taps.speak).or(60, "Space").or(80, ""));
        let enter = key(&format!("{sign} {does}"), taps.enter).or(50, sign);
        let keys = [key("Esc cancel", taps.cancel).or(70, "Esc"), enter];
        space.into_iter().chain(keys).collect()
    }
}

/// Puts what was typed and pasted into the text, because the Enter before it sent nothing. It was
/// meant for the next text, so it begins a row.
pub(crate) fn write(field: &mut Field, later: Vec<Later>) {
    if later.is_empty() {
        return;
    }
    // That Enter was about all of the text, so what is selected stays.
    if field.selected().is_some() {
        field.move_to_end();
    }
    let before = field.sides().0.chars().next_back();
    if before.is_some_and(|c| c != '\n') {
        field.insert("\n");
    }
    for input in later {
        match input {
            Later::Key(key) => {
                let letter = key.letter().map(String::from).unwrap_or_default();
                field.insert(&letter);
            }
            Later::Paste(text) => {
                field.paste(&text);
            }
        }
    }
}

/// Puts words at the cursor or in the place of the selection, with the spaces that they need.
fn put(field: &mut Field, words: &str) -> bool {
    let (before, after) = field.sides();
    words.is_empty() || field.insert(&fitted(before, words, after))
}

/// Puts words in the place of a draft, unless the person has changed it. More words go behind
/// them.
fn correct(field: &mut Field, mut draft: Draft, words: &str) -> (Draft, bool) {
    if !draft.said && !field.text().starts_with(&draft.text) {
        // Something else took the place of what was selected, and the words go in front of it.
        draft.text.truncate(draft.from);
        draft.instead.clear();
    }
    let Some(after) = field.text().strip_prefix(&*draft.text) else {
        return (draft, true);
    };
    let (before, old) = draft.text.split_at(draft.from);
    let said = if draft.said { old } else { "" };
    // Letters that stand right behind the draft belong to its last word, so the period that the
    // last words bring doesn't come between them.
    let joined = said.chars().next_back().is_some_and(|c| !c.is_whitespace());
    let goes_on = said.ends_with(char::is_alphanumeric) && after.starts_with(char::is_alphanumeric);
    let words = if goes_on {
        words.trim_end_matches(['.', ',', ';', ':', '!', '?', '…'])
    } else {
        words
    };
    let new = match words {
        "" => draft.instead.clone(),
        words => fitted(before, words, if joined { "" } else { after }),
    };
    if new != old {
        // The cursor goes behind words that take the place of what is selected, and otherwise it
        // stays where the person goes on.
        let selected = !draft.said && field.selected() == Some(old) && field.sides().0 == before;
        let fits = if selected {
            field.insert(&new)
        } else {
            field.mend(draft.from..draft.text.len(), &new)
        };
        if !fits {
            return (draft, false);
        }
        if words.is_empty() && !draft.instead.is_empty() {
            field.of.clone_from(&draft.of);
        }
    }
    let text = format!("{before}{new}");
    let draft = Draft {
        from: text.len(),
        text,
        instead: String::new(),
        said: true,
        of: None,
        corrected: true,
    };
    (draft, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn stale_guide_launch_is_closed_immediately_after_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("cancelled.txt");
        let mut slot = GuideSlot::default();
        let gen1 = slot.bump_and_close();
        // Cancel before the background launch completes.
        let gen2 = slot.bump_and_close();
        assert_ne!(gen1, gen2);

        let shell = vapor_os::process::posix_shell().expect("posix shell");
        let child = Command::new(shell)
            .args(["-c", &format!("cat > '{}'", out.display())])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn shell stand-in");
        let handle = guide::Handle::from_child(child);

        slot.install_if_current(gen1, handle);
        assert!(slot.handle.is_none(), "stale handle must not be installed");

        let deadline = Instant::now() + Duration::from_secs(3);
        while !out.exists() || std::fs::read_to_string(&out).unwrap_or_default().is_empty() {
            assert!(Instant::now() < deadline, "stale handle was never closed");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "close");
    }
}
