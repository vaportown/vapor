// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Typed names such as `@sol` and `@max` in a prompt.
//!
//! Only a known name counts, so `@src/main.rs` stays in the prompt.

use crate::cursor::Field;
use crate::picker::{models, recent};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use vapor_proto::home::{Choice, Client, Effort, Family, Home, Target};

/// Something to choose, on the board or after an `@`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Word {
    /// A model and its effort, as they were chosen before.
    Again(Choice),
    Client(Client),
    Target(Target),
    Effort(Effort),
    /// An absolute path.
    Folder(String),
    /// The list of folders.
    Folders,
}

/// The order in which letters find a name: the model that each client starts with, the other
/// models, a mission, and then the rest. It never follows what the person chose before, so a
/// letter never changes its meaning.
const MODELS: [Family; 11] = [
    Family::Opus,
    Family::Sol,
    Family::Neon,
    Family::DeepSeek,
    Family::Fable,
    Family::Sonnet,
    Family::Astra,
    Family::Terra,
    Family::Carbon,
    Family::Helium,
    Family::Kimi,
];
const EFFORTS: [Effort; 7] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
    Effort::Persistent,
    Effort::Ultra,
];

/// The last part of a path.
pub(crate) fn last(path: &str) -> &str {
    let name = path.trim_end_matches('/').rsplit('/').next();
    name.filter(|n| !n.is_empty()).unwrap_or(path)
}

/// A choice in as few words as it takes, such as `Sol xhigh`.
pub(crate) fn words(choice: &Choice) -> String {
    let Target::Model(family) = choice.target else {
        return "Mission".into();
    };
    let mut words = family.name().to_owned();
    if let Some(effort) = choice.effort {
        words.push(' ');
        words.push_str(effort.name());
    }
    if choice.ultra {
        words.push_str(" Ultra");
    }
    words
}

impl Word {
    /// What a person reads, and what they type after the `@`.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Again(choice) => words(choice),
            Self::Client(client) => client.name().into(),
            Self::Target(Target::Mission) => "Mission".into(),
            Self::Target(Target::Model(family)) => family.name().into(),
            Self::Effort(Effort::Ultra) => "Ultra".into(),
            Self::Effort(effort) => effort.name().into(),
            Self::Folder(path) => last(path).into(),
            Self::Folders => "folder".into(),
        }
    }

    /// These letters are the whole name.
    pub(crate) fn is(&self, letters: &str) -> bool {
        let letters = letters.to_lowercase();
        self.theirs() == Some(&*letters) || self.text().to_lowercase() == letters
    }

    /// A name begins with these letters, which are lowercase.
    fn begins(&self, letters: &str) -> bool {
        let name = self.text().to_lowercase();
        name.starts_with(letters) || self.theirs().is_some_and(|n| n.starts_with(letters))
    }

    /// Claude Code calls it ultracode, and people who know it from there type that.
    fn theirs(&self) -> Option<&'static str> {
        (*self == Self::Effort(Effort::Ultra)).then_some("ultracode")
    }
}

/// Every name that counts, in the order that letters find them.
fn known(home: &Home) -> impl Iterator<Item = Word> {
    let offered = move |f: &Family| models(home).any(|m| m.family == *f);
    let level = move |e: &Effort| models(home).any(|m| m.efforts.contains(e));
    let model = |f: Family| Word::Target(Target::Model(f));
    let clients = home.models.iter().map(|row| Word::Client(row.client));
    let folders = home.choices.folders.iter().cloned().map(Word::Folder);
    let first = MODELS.into_iter().filter(offered).map(model);
    first
        .chain([Word::Target(Target::Mission)])
        .chain(Some(Family::Mistral).filter(offered).map(model))
        .chain(EFFORTS.into_iter().filter(level).map(Word::Effort))
        .chain(Some(Family::Local).filter(offered).map(model))
        .chain(clients)
        .chain(folders)
        .chain([Word::Folders])
        // Until a login is set up, there is nothing to choose.
        .filter(move |_| !home.models.is_empty())
}

/// The names that these letters may stand for, the best one first. No letters at all stand
/// for the last choice.
pub(crate) fn matches(letters: &str, home: &Home) -> Vec<Word> {
    let start = letters.to_lowercase();
    let again = recent(home).into_iter().map(Word::Again);
    let mut found: Vec<Word> = again.filter(|_| start.is_empty()).collect();
    found.extend(known(home).filter(|w| w.begins(&start)));
    // A whole name comes before a longer one that begins with it.
    found.sort_by_key(|w| !w.is(letters));
    found
}

/// What a whole word such as `@sol` stands for.
fn exact(word: &str, home: &Home) -> Option<Word> {
    let name = word.strip_prefix('@')?;
    known(home).find(|w| *w != Word::Folders && w.is(name))
}

/// The name that the person is typing, from its `@` to the cursor.
pub(crate) fn typing(field: &Field) -> Option<Range<usize>> {
    let (before, after) = field.text().split_at(field.at());
    if after.chars().next().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let word = before.rsplit(char::is_whitespace).next()?;
    let start = before.len() - word.len();
    // A long paste shows as a label, so nobody can see a name in it.
    (word.starts_with('@') && !field.folded(start)).then_some(start..before.len())
}

/// Takes the names off the start and the end of text that came in one piece. A name in the
/// middle stays, because pasted code and mail have such words too.
pub(crate) fn split<'a>(
    text: &'a str,
    home: &Home,
    at_start: bool,
    at_end: bool,
) -> (Vec<Word>, &'a str) {
    let first = |text: &'a str| {
        let text = text.trim_start();
        let word = text.split(char::is_whitespace).next()?;
        Some((exact(word, home)?, text[word.len()..].trim_start()))
    };
    let last = |text: &'a str| {
        let text = text.trim_end();
        let word = text.rsplit(char::is_whitespace).next()?;
        Some((
            exact(word, home)?,
            text[..text.len() - word.len()].trim_end(),
        ))
    };
    let (mut names, mut rest) = (Vec::new(), text);
    while let Some((name, after)) = first(rest).filter(|_| at_start) {
        names.push(name);
        rest = after;
    }
    let before = names.len();
    while let Some((name, after)) = last(rest).filter(|_| at_end) {
        names.insert(before, name);
        rest = after;
    }
    (names, rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picker::tests::sample;

    #[test]
    fn a_letter_always_means_the_same_name() {
        let home = sample();
        let first = |letters: &str| matches(letters, &home).first().map(Word::text);
        for (letters, name) in [
            ("a", "Astra"),
            ("c", "Carbon"),
            ("d", "DeepSeek"),
            ("f", "Fable"),
            ("h", "Helium"),
            ("k", "Kimi"),
            ("l", "low"),
            ("m", "Mission"),
            ("me", "medium"),
            ("mi", "Mission"),
            ("mis", "Mission"),
            ("n", "Neon"),
            ("o", "Opus"),
            ("p", "persistent"),
            ("s", "Sol"),
            ("SON", "Sonnet"),
            ("t", "Terra"),
            ("u", "Ultra"),
            ("ultrac", "Ultra"),
            ("ultracode", "Ultra"),
            ("x", "xhigh"),
            ("codex", "Codex"),
            ("ap", "api"),
        ] {
            assert_eq!(first(letters).as_deref(), Some(name), "{letters}");
        }
        assert_eq!(first("z"), None);
        assert_eq!(first(""), Some("Sol xhigh".into()), "the last choice");
        // Antigravity serves a Hydrogen too, but nobody can pick it.
        assert!(!matches("hy", &home).iter().any(|w| w.is("hydrogen")));
        assert!(matches("", &Home::empty()).is_empty());
    }

    #[test]
    fn a_whole_name_wins_over_a_longer_one() {
        let mut home = sample();
        home.choices.folders = vec!["/a/site-old".into(), "/a/site".into()];
        assert_eq!(matches("site", &home)[0], Word::Folder("/a/site".into()));
        assert_eq!(
            matches("sit", &home)[0],
            Word::Folder("/a/site-old".into()),
            "the newest one first"
        );
    }

    #[test]
    fn text_in_one_piece_keeps_the_names_in_its_middle() {
        let home = sample();
        let split = |text, start, end| {
            let (names, rest) = split(text, &home, start, end);
            let names: Vec<_> = names.iter().map(Word::text).collect();
            format!("{} | {rest}", names.join(" "))
        };
        assert_eq!(
            split("@sol @max fix the test", true, true),
            "Sol max | fix the test"
        );
        assert_eq!(
            split("fix the test\n@Sol @max\n", true, true),
            "Sol max | fix the test"
        );
        assert_eq!(
            split("ask @opus about @src/main.rs", true, true),
            " | ask @opus about @src/main.rs"
        );
        assert_eq!(
            split("@sol fix @max", false, false),
            " | @sol fix @max",
            "words stand on both sides of it"
        );
        assert_eq!(split("@sol @max", true, true), "Sol max | ");
        assert_eq!(split("@folder of names", true, true), " | @folder of names");
        assert_eq!(split("  indented", true, true), " |   indented");
    }
}
