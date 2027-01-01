// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A letter that acts on the highlight, such as `L` on an item of the queue.
//!
//! Whoever starts to write doesn't always look where the highlight is, so the letter can also
//! be the first one of a sentence. It acts at once, and the next key says what it was. When
//! more letters follow, the part takes back what it did, and all of them stand in the prompt.

use super::Screen;
use crate::keys::Input;
use crate::view::{Code, Did, Key, Then, Which};
use vapor_proto::home::HomeRequest;

/// Whoever writes a sentence types the next letter before this.
const PAUSE: u64 = 600;

#[derive(Debug)]
struct Letter {
    /// The one that acted, or none when the screen itself did.
    part: Option<Which>,
    key: Key,
    /// The daemon can't take it back, so this waits.
    asks: Option<HomeRequest>,
}

/// The letters that acted and may still be the start of a sentence. The same one can act
/// several times.
#[derive(Debug, Default)]
pub(super) struct Letters {
    typed: Vec<Letter>,
    until: u64,
}

impl Letters {
    pub(super) fn wake_at(&self) -> Option<u64> {
        (!self.typed.is_empty()).then_some(self.until)
    }
}

impl Screen {
    pub(super) fn letter_acted(
        &mut self,
        part: Option<Which>,
        key: Key,
        then: Option<Then>,
        at: u64,
    ) {
        let (asks, then) = match then {
            Some(Then::Ask(request)) => (Some(request), None),
            then => (None, then),
        };
        self.letters.typed.push(Letter { part, key, asks });
        self.letters.until = at + PAUSE;
        // What the daemon says waits too, so that there is something to go back to.
        self.still_until = self.still_until.max(self.letters.until);
        if let Some(part) = part {
            self.done(part, then.map_or(Did::Done, Did::And));
        }
    }

    /// The next thing that the person does says what the letters were.
    pub(super) fn after_letters(&mut self, next: &Input, arrived: u64) {
        let Some(last) = self.letters.typed.last() else {
            return;
        };
        let in_time = arrived < self.letters.until;
        let writes = match next {
            Input::Key(key) if in_time && *key == last.key => return,
            Input::Key(key) => key.letter().is_some() || *key == Key::plain(Code::Backspace),
            Input::Paste(_) | Input::PasteStopped(_) => true,
            Input::Tap { .. } => false,
            _ => return,
        };
        if !(in_time && writes) {
            self.letters_count();
            return;
        }
        let typed = std::mem::take(&mut self.letters.typed);
        for Letter { part, asks, .. } in typed.iter().rev() {
            let Some(part) = *part else {
                self.hide_help();
                continue;
            };
            let cx = self.cx(part);
            self.parts[part as usize].take_back(asks.as_ref(), &self.home, &cx);
        }
        // A code can start with the Later shortcut. Leave the highlight
        // on the sign-in so the next key or paste gets the same guidance.
        if typed.iter().any(|letter| {
            matches!(&letter.asks,
                Some(HomeRequest::Later { need }) if self.home.needs.iter()
                    .any(|item| item.id == *need && crate::queue::sign_in(item))
            )
        }) {
            return;
        }
        self.move_to(Which::Prompt);
        for letter in typed {
            let did = self.offer(Which::Prompt, letter.key, arrived);
            self.done(Which::Prompt, did);
        }
    }

    /// No sentence followed.
    pub(super) fn letters_count(&mut self) {
        for letter in std::mem::take(&mut self.letters.typed) {
            if let (Some(part), Some(request)) = (letter.part, letter.asks) {
                self.ask(part, request);
            }
        }
    }
}
