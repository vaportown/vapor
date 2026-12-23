// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Why a permission request waits for the person: what Vapor's review said when it left the
//! request to them.
//!
//! A client's own hook asks for that review, so its words and the client's menu reach the
//! daemon apart, in either order. They stay in memory, because a request can hold a secret.

use crate::approvals::normalize_lexical;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use vapor_store::locks::{Mutex, MutexGuard};

/// More requests than this rarely wait at once. A forgotten reason costs one line.
const MOST: usize = 256;
/// A reason has one line on the screen.
const WORDS: usize = 12;

#[derive(Default)]
pub(crate) struct Held(Mutex<VecDeque<Left>>);

struct Left {
    session: String,
    request: String,
    why: String,
}

impl Held {
    fn lock(&self) -> MutexGuard<'_, VecDeque<Left>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps the newest reason for a request of the session record `session`, or drops it with
    /// `None`, when no review ran. Returns whether the person may see something else now.
    pub(crate) fn leave(&self, session: &str, request: &str, why: Option<&str>) -> bool {
        let mut left = self.lock();
        let before = left.len();
        left.retain(|had| had.session != session || had.request != request);
        let Some(why) = why.filter(|_| !request.is_empty()) else {
            return left.len() != before;
        };
        if left.len() == MOST {
            left.pop_front();
        }
        left.push_back(Left {
            session: session.into(),
            request: request.into(),
            why: why.into(),
        });
        true
    }

    /// What a review said about the request that `menu` shows.
    pub(super) fn why(&self, session: &str, menu: &str, at: Place<'_>) -> Option<String> {
        let left = self.lock();
        let mut own = left.iter().rev().filter(|had| had.session == session);
        own.find(|had| at.shows(menu, &had.request))
            .map(|had| had.why.clone())
    }

    pub(super) fn forget(&self, session: &str) {
        self.lock().retain(|had| had.session != session);
    }
}

/// Where a session works. A client shortens the paths that it shows.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub(crate) folder: &'a str,
    pub(crate) home: &'a Path,
}

impl Place<'_> {
    /// Whether `menu` shows exactly this request, however the client breaks its lines. The
    /// reason for another one would mislead the person, so a likely match isn't enough.
    pub(crate) fn shows(self, menu: &str, request: &str) -> bool {
        let bare = |text: &str| text.split_whitespace().collect::<String>();
        let (shown, asked) = (bare(menu), bare(request));
        if shown == asked || shown.strip_prefix("Run") == Some(asked.as_str()) {
            return true;
        }
        // A file or a page stands in the first line, after the client's name for the request.
        let first = menu.lines().next().unwrap_or_default();
        let named = first.split_once(": ").or_else(|| first.split_once(' '));
        named.is_some_and(|(_, target)| {
            bare(target) == asked || self.path(target) == self.path(request)
        })
    }

    fn path(self, path: &str) -> PathBuf {
        let path = match path.trim().strip_prefix("~/") {
            Some(rest) => self.home.join(rest),
            None => Path::new(self.folder).join(path.trim()),
        };
        normalize_lexical(&path)
    }
}

/// The first sentence, or the first twelve words of a longer one.
pub(super) fn brief(why: &str) -> Option<String> {
    let mut words = why
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty());
    let mut said = Vec::new();
    for word in words.by_ref().take(WORDS) {
        said.push(word);
        if word.ends_with(['.', '!', '?']) {
            return Some(said.join(" "));
        }
    }
    let more = if words.next().is_some() { "…" } else { "" };
    (!said.is_empty()).then(|| said.join(" ") + more)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Place<'static> {
        Place {
            folder: "/work/app",
            home: Path::new("/Users/me"),
        }
    }

    #[test]
    fn a_reason_belongs_to_exactly_the_request_on_the_screen() {
        let held = Held::default();
        let why = |menu: &str| held.why("s", menu, at());
        held.leave("s", "cargo publish --token $T", Some("It publishes."));
        held.leave("s", "/work/app/src/main.rs", Some("It edits."));
        held.leave("s", "https://example.com/a b", Some("It fetches."));

        // A client breaks a long line where its pane ends.
        for menu in [
            "Run cargo publish --token $T",
            "  cargo publish\n  --token $T",
            "cargo publish --tok\nen $T",
        ] {
            assert_eq!(why(menu).as_deref(), Some("It publishes."), "{menu}");
        }
        for menu in [
            "Edit file: src/main.rs\n 1 +fn main() {}",
            "Edit file: ./src/../src/main.rs",
            "Edit file: /work/app/src/main.rs",
        ] {
            assert_eq!(why(menu).as_deref(), Some("It edits."), "{menu}");
        }
        let page = why("Fetch https://example.com/a b\nprompt: Read it");
        assert_eq!(page.as_deref(), Some("It fetches."));

        for other in [
            "Run cargo publish --token $T && rm -rf /",
            "Run cargo publish",
            "Edit file: other/src/main.rs",
            "Edit file: main.rs",
            "Fetch https://example.com/a",
            "",
        ] {
            assert_eq!(why(other), None, "{other}");
        }
        assert_eq!(held.why("t", "Run cargo publish --token $T", at()), None);
    }

    #[test]
    fn a_review_replaces_the_reason_that_an_earlier_one_gave() {
        let held = Held::default();
        let why = || held.why("s", "Run ls ~/Documents", at());
        held.leave("s", "ls ~/Documents", Some("One."));
        held.leave("s", "ls ~/Documents", Some("Two."));
        assert_eq!(why().as_deref(), Some("Two."));
        assert!(held.leave("s", "ls ~/Documents", None));
        assert_eq!(why(), None, "approvals are off now");
        assert!(!held.leave("s", "ls ~/Documents", None));

        held.leave("s", "ls ~/Documents", Some("Three."));
        held.forget("s");
        assert_eq!(why(), None);

        held.leave("s", "ls ~/Documents", Some("Four."));
        for n in 0..MOST {
            held.leave("t", &format!("ls {n}"), Some("Five."));
        }
        assert_eq!(why(), None);
        assert_eq!(held.lock().len(), MOST);
    }

    #[test]
    fn a_reason_is_one_line_of_at_most_twelve_words() {
        for (said, shown) in [
            ("It deletes files.", Some("It deletes files.")),
            (
                "It deletes\n\tfiles. It may be fine.",
                Some("It deletes files."),
            ),
            ("It reads v1.2 of a file", Some("It reads v1.2 of a file")),
            ("It\u{1b}[31m reads", Some("It [31m reads")),
            (" \n\u{7}", None),
            (
                "one two three four five six seven eight nine ten eleven twelve",
                Some("one two three four five six seven eight nine ten eleven twelve"),
            ),
            (
                "one two three four five six seven eight nine ten eleven twelve thirteen",
                Some("one two three four five six seven eight nine ten eleven twelve…"),
            ),
        ] {
            assert_eq!(brief(said).as_deref(), shown, "{said:?}");
        }
    }
}
