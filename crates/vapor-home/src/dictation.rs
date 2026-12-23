// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A text field that somebody speaks into. [`crate::voice`] listens, and a [`Dictation`] gives
//! it four keys and puts what it hears into the field.
//!
//! F2 and Space pause and go on, Esc takes back what was said, and Enter sends the text once the
//! last words are there. Any other key closes the microphone, keeps the words, and does its own
//! work, so nobody has to leave a mode before they can type.
//!
//! The part that has the field calls [`Dictation::hear`] in its `changed` and before each key,
//! hands every key to [`Dictation::key`] first, and calls [`Dictation::stop`] when the person
//! goes on in another way, such as with a paste.

use crate::cursor::Field;
use crate::fit::Token;
use crate::view::{Code, Key, Tone};
use crate::voice::{Heard, Now, State, Voice, fitted};

/// The voice of one field.
#[derive(Debug, Clone, Default)]
pub struct Dictation {
    /// Only a running terminal has one.
    voice: Option<Voice>,
    /// The person wants a screen that keeps still, so a word stands in the place of the level.
    still: bool,
    spoken: Option<Spoken>,
}

/// From F2 until the last words are there.
#[derive(Debug, Clone)]
struct Spoken {
    /// The text and the cursor before it, which Esc brings back.
    text: String,
    at: usize,
    /// What the last words take the place of, once the person has gone on.
    draft: Option<Draft>,
    /// Enter was pressed, so the text goes out after the last words.
    send: bool,
    /// What was typed after that Enter.
    next: String,
}

/// The words that somebody read when they went on. They stand in the text at once, although the
/// voice may still correct them.
#[derive(Debug, Clone)]
struct Draft {
    from: usize,
    /// The text up to their end. When it has changed, the person has corrected them already.
    text: String,
    /// The last words have come, and more of them go behind them.
    corrected: bool,
}

/// How it ended. All words are in the field then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Over,
    /// Enter was pressed, so the text goes out now. What was typed after that Enter begins the
    /// next text.
    Send(String),
    /// Nothing goes out, because the person has to look at the words first. The sentence says
    /// what happened.
    Failed(String),
    /// The field is full, and the last words aren't in it.
    Full,
}

/// What a click on the keys of [`Dictation::keys`] sends. It stands for F2, Esc, and Enter.
pub struct Taps {
    pub speak: String,
    pub cancel: String,
    pub enter: String,
}

impl Dictation {
    /// `motion` is off for somebody who wants a screen that keeps still.
    pub fn new(voice: Voice, motion: bool) -> Self {
        Self {
            voice: Some(voice),
            still: !motion,
            spoken: None,
        }
    }

    /// Whether somebody can speak here at all, so that the screen shows the key for it. Without
    /// that the key says why not.
    pub fn hears(&self) -> bool {
        self.voice.as_ref().is_some_and(Voice::can_listen)
    }

    /// What was typed after an Enter that waits for the last words.
    #[cfg(test)]
    pub(crate) fn typed_ahead(&self) -> &str {
        self.spoken.as_ref().map_or("", |spoken| &spoken.next)
    }

    /// Somebody speaks, or [`Dictation::hear`] hasn't given the end of it yet. Vapor doesn't
    /// restart until then.
    pub fn is_open(&self) -> bool {
        self.spoken.is_some()
    }

    fn speaking(&self) -> Option<Now> {
        let now = self.voice.as_ref()?.now();
        (now.state != State::Off).then_some(now)
    }

    /// What it does as long as the heading and the keys belong to it. Somebody who types has
    /// their field back at once, although the last words are still on their way.
    pub fn now(&self) -> Option<Now> {
        let sends = self.spoken.as_ref().is_some_and(|s| s.send);
        self.speaking()
            .filter(|now| now.state != State::Finishing || sends)
    }

    // ---- Keys ----

    /// Opens the microphone, or closes it for a moment and opens it again. F2 does this.
    pub fn speak(&mut self, field: &Field) {
        let Some(voice) = &self.voice else {
            return;
        };
        match voice.now().state {
            State::Off => {
                self.spoken = Some(Spoken {
                    text: field.text().to_owned(),
                    at: field.at(),
                    draft: None,
                    send: false,
                    next: String::new(),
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
        let (Some(voice), Some(now)) = (&self.voice, self.speaking()) else {
            return false;
        };
        let sends = self.spoken.as_mut().filter(|s| s.send);
        match (key.code, now.state, sends) {
            (Code::Esc, State::Finishing, Some(spoken)) => spoken.send = false,
            (Code::Enter, State::Finishing, Some(_)) if plain => {}
            (Code::Enter, State::Asking, _) if plain => voice.agree(),
            (Code::Enter, ..) if plain => {
                self.stop(field);
                if let Some(spoken) = &mut self.spoken {
                    spoken.send = true;
                }
            }
            (Code::Char(' '), State::Listening, _) if plain => voice.pause(),
            (Code::Char(' '), State::Paused, _) if plain => voice.resume(),
            // It opens in a moment.
            (Code::Char(' '), State::Starting, _) if plain => {}
            (_, State::Finishing, Some(spoken)) if key.letter().is_some() => {
                spoken.next.extend(key.letter());
            }
            (_, State::Finishing, _) => return false,
            (Code::Esc, ..) => self.take_back(field),
            (Code::Char('c'), ..) if key.ctrl => self.take_back(field),
            _ => {
                self.stop(field);
                return false;
            }
        }
        true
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
        let from = field.at();
        put(field, &now.draft);
        if let Some(spoken) = &mut self.spoken {
            spoken.draft = Some(Draft {
                from,
                text: field.text()[..field.at()].to_owned(),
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
        if let Some(Spoken { text, at, .. }) = self.spoken.take()
            && field.text() != text
        {
            field.go_back(&text, at);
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
                    self.spoken = None;
                    return Some(End::Full);
                }
                Heard::Over => None,
                Heard::Failed(why) => Some(why),
            };
            end = Some(self.end(why, field));
        }
        end
    }

    fn end(&mut self, failed: Option<String>, field: &mut Field) -> End {
        let spoken = self.spoken.take();
        let (mut send, mut next) = (false, String::new());
        if let Some(spoken) = spoken {
            // No last words have taken the place of this draft, so nobody said it.
            if let Some(draft) = spoken.draft.filter(|draft| !draft.corrected) {
                correct(field, draft, "");
            }
            (send, next) = (spoken.send, spoken.next);
        }
        match failed {
            None if send => return End::Send(next),
            _ => field.insert(&next),
        };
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
        let (before, after) = field.text().split_at(field.at());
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
            words.push(Token::new(Tone::Text, time));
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
        let space = space.map(|space| key(space, taps.speak).or(60, "Space"));
        let enter = key(&format!("{sign} {does}"), taps.enter).or(50, sign);
        let keys = [key("Esc cancel", taps.cancel), enter];
        space.into_iter().chain(keys).collect()
    }
}

/// Puts words at the cursor, with the spaces that they need.
fn put(field: &mut Field, words: &str) -> bool {
    let (before, after) = field.text().split_at(field.at());
    words.is_empty() || field.insert(&fitted(before, words, after))
}

/// Puts words in the place of a draft, unless the person has changed it. More words go behind
/// them.
fn correct(field: &mut Field, draft: Draft, words: &str) -> (Draft, bool) {
    let Some(after) = field.text().strip_prefix(&*draft.text) else {
        return (draft, true);
    };
    let (before, old) = draft.text.split_at(draft.from);
    let new = match words {
        "" => String::new(),
        words => fitted(before, words, after),
    };
    if new != old && !field.mend(draft.from..draft.text.len(), &new) {
        return (draft, false);
    }
    let text = format!("{before}{new}");
    let draft = Draft {
        from: text.len(),
        text,
        corrected: true,
    };
    (draft, true)
}
