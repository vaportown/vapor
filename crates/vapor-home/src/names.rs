// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Typed names such as `@sol` and `@max` in a prompt, and commands such as `/clear` at its
//! start.
//!
//! Only a known name or command counts. Anything else stays in the prompt, so a client gets its
//! own `/review`.

use crate::cursor::{Cut, Field};
use crate::files::Found;
use crate::picker::{has_connections, models, recent, restricted};
use serde::{Deserialize, Serialize};
use std::ops::Range;
use vapor_proto::home::{Choice, Client, Effort, Family, Home, Target};

/// Something to choose, in the list of models, after an `@`, or after a `/`.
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
    /// A file in the chosen folder. It stays in the prompt, and a folder ends in a slash.
    File(String),
    Command(Command),
}

/// What a word after a `/` does. Each of them can be done with a key or in a list too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Command {
    Model,
    Effort,
    Mission,
    Voice,
    Editor,
    Default,
    Resume,
    Clear,
}

const COMMANDS: [Command; 8] = [
    Command::Model,
    Command::Effort,
    Command::Mission,
    Command::Voice,
    Command::Editor,
    Command::Default,
    Command::Resume,
    Command::Clear,
];

impl Command {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Effort => "effort",
            Self::Mission => "mission",
            Self::Voice => "voice",
            Self::Editor => "editor",
            Self::Default => "default",
            Self::Resume => "resume",
            Self::Clear => "clear",
        }
    }

    /// What it does, in full and in short.
    pub(crate) const fn about(self) -> [&'static str; 2] {
        match self {
            Self::Model => ["choose a model", "choose a model"],
            Self::Effort => ["choose the effort", "choose the effort"],
            Self::Mission => ["start a mission with this prompt", "start a mission"],
            Self::Voice => ["speak the prompt", "speak the prompt"],
            Self::Editor => ["write the prompt in your editor", "open your editor"],
            Self::Default => ["make this choice the default", "set the default"],
            Self::Resume => ["reopen a closed session", "reopen a session"],
            Self::Clear => ["clear the prompt and the choice", "clear the prompt"],
        }
    }

    /// The key that does the same, as a word and as a sign.
    pub(crate) const fn key(self) -> Option<[&'static str; 2]> {
        match self {
            Self::Model => Some(["Tab", "⇥"]),
            Self::Effort => Some(["Shift+Tab", "⇧⇥"]),
            Self::Voice => Some(["F2", "F2"]),
            Self::Editor => Some(["Ctrl+G", "⌃G"]),
            Self::Default => Some(["Ctrl+S", "⌃S"]),
            Self::Clear => Some(["Ctrl+C", "⌃C"]),
            Self::Mission | Self::Resume => None,
        }
    }

    /// A name may follow it, as in `/model opus`.
    pub(crate) const fn takes_a_name(self) -> bool {
        matches!(self, Self::Model | Self::Effort)
    }
}

/// The order in which letters find a name: the model that each client starts with, the other
/// models, a mission, and then the rest. It never follows what the person chose before, so a
/// letter never changes its meaning.
const MODELS: [Family; 14] = [
    Family::Opus,
    Family::Sol,
    Family::Neon,
    Family::Grok,
    Family::Kimi,
    Family::Fable,
    Family::Sonnet,
    Family::Astra,
    Family::Terra,
    Family::Carbon,
    Family::Helium,
    Family::AntigravityOpus,
    Family::AntigravitySonnet,
    Family::Glm,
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
    if let Target::Connection(client) = choice.target {
        return choice.connection_id().map_or_else(
            || "Connection".into(),
            |id| format!("{} · {id}", client.name()),
        );
    }
    if let Some(id) = &choice.openrouter_model {
        return id.as_str().into();
    }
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
            Self::Target(Target::Connection(client)) => client.name().into(),
            Self::Target(Target::Model(family)) => family.name().into(),
            Self::Effort(Effort::Ultra) => "Ultra".into(),
            Self::Effort(effort) => effort.name().into(),
            Self::Folder(path) => last(path).into(),
            Self::Folders => "folder".into(),
            Self::File(path) => path.clone(),
            Self::Command(command) => command.name().into(),
        }
    }

    /// The same as it is typed, such as `@sol @xhigh` or `/clear`.
    pub(crate) fn typed(&self) -> String {
        match self {
            Self::Again(choice) => {
                let mut parts = vec![if let Some(id) = &choice.openrouter_model {
                    format!("@{}", id.as_str().to_lowercase())
                } else {
                    Self::Target(choice.target).typed()
                }];
                if let Some(effort) = choice.effort {
                    parts.push(format!("@{}", effort.name()));
                }
                if choice.ultra {
                    parts.push("@ultra".into());
                }
                parts.join(" ")
            }
            Self::Target(Target::Model(Family::Grok)) => "@grok".into(),
            Self::Target(Target::Model(Family::AntigravityOpus)) => "@agy-opus".into(),
            Self::Target(Target::Model(Family::AntigravitySonnet)) => "@agy-sonnet".into(),
            Self::Folder(path) => format!("@{}", last(path)),
            Self::File(path) => format!("@{path}"),
            Self::Command(command) => format!("/{}", command.name()),
            _ => format!("@{}", self.text().to_lowercase()),
        }
    }

    /// These letters are the whole name.
    pub(crate) fn is(&self, letters: &str) -> bool {
        let letters = letters.to_lowercase();
        self.theirs().contains(&letters.as_str()) || self.text().to_lowercase() == letters
    }

    /// A name begins with these letters, which are lowercase.
    fn begins(&self, letters: &str) -> bool {
        let name = self.text().to_lowercase();
        name.starts_with(letters) || self.theirs().iter().any(|n| n.starts_with(letters))
    }

    /// Extra typed names people use for a choice.
    fn theirs(&self) -> &'static [&'static str] {
        match self {
            Self::Effort(Effort::Ultra) => &["ultracode"],
            Self::Target(Target::Model(Family::AntigravityOpus)) => &["agy-opus", "claude-opus"],
            Self::Target(Target::Model(Family::AntigravitySonnet)) => {
                &["agy-sonnet", "claude-sonnet"]
            }
            _ => &[],
        }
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
        .chain(Some(Family::OpenRouter).filter(offered).map(model))
        .chain(EFFORTS.into_iter().filter(level).map(Word::Effort))
        .chain(Some(Family::Local).filter(offered).map(model))
        .chain(clients)
        .chain(folders)
        .chain([Word::Folders])
        .filter(move |word| {
            (!restricted(home) && !home.models.is_empty())
                || (has_connections(home) && matches!(word, Word::Folder(_) | Word::Folders))
        })
}

/// What stands behind this command, in whatever case somebody wrote it.
fn behind<'a>(command: &str, word: &'a str) -> Option<&'a str> {
    let (start, behind) = word.split_at_checked(command.len())?;
    start.eq_ignore_ascii_case(command).then_some(behind)
}

/// The letters of a typed name, after its sign or its command.
pub(crate) fn letters(word: &str) -> &str {
    let name = behind(MODEL, word).or_else(|| behind(EFFORT, word));
    name.or_else(|| word.get(1..)).unwrap_or_default()
}

/// The names that a word at the cursor may stand for, the best one first. An `@` alone stands
/// for the last choice.
pub(crate) fn matches(word: &str, home: &Home) -> Vec<Word> {
    let letters = letters(word);
    let start = letters.to_lowercase();
    let model = |w: &Word| matches!(w, Word::Client(_) | Word::Target(Target::Model(_)));
    let mut found: Vec<Word> = if behind(MODEL, word).is_some() {
        known(home).filter(model).collect()
    } else if behind(EFFORT, word).is_some() {
        let level = |w: &Word| matches!(w, Word::Effort(_));
        known(home).filter(level).collect()
    } else if word.starts_with('/') {
        let ready = |command: &Command| {
            (!restricted(home) && !home.models.is_empty())
                || (has_connections(home)
                    && !matches!(
                        command,
                        Command::Mission | Command::Effort | Command::Default
                    ))
        };
        let commands = COMMANDS.into_iter().filter(ready);
        commands.map(Word::Command).collect()
    } else {
        let again = recent(home).into_iter().map(Word::Again);
        let again = again.filter(|_| start.is_empty());
        again.chain(known(home)).collect()
    };
    found.retain(|w| start.is_empty() || w.begins(&start));
    // A whole name comes before a longer one that begins with it.
    found.sort_by_key(|w| !w.is(letters));
    found
}

/// These letters begin a part of the path, such as the name of the file. They may also stand
/// anywhere in it, and then it is most likely not what the person means.
pub(crate) fn begin_a_part(letters: &str, file: &Found) -> bool {
    let (Some(first), false) = (file.marks.first(), letters.ends_with('/')) else {
        return false;
    };
    let together = file.marks.windows(2).all(|two| two[0].end == two[1].start);
    let before = file.path[..first.start].chars().next_back();
    together && before.is_none_or(|c| !c.is_alphanumeric())
}

/// What a whole word such as `@sol` stands for.
fn exact(word: &str, home: &Home) -> Option<Word> {
    let name = word.strip_prefix('@')?;
    known(home).find(|w| *w != Word::Folders && w.is(name))
}

/// The two commands that a name may follow.
const MODEL: &str = "/model ";
const EFFORT: &str = "/effort ";

/// The name that the person is typing, from its sign to the cursor. A command is the first word
/// of the prompt, and `/model` and `/effort` take the name after them.
pub(crate) fn typing(field: &Field) -> Option<Range<usize>> {
    let (before, after) = field.text().split_at(field.at());
    if after.chars().next().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let command = before.trim_start();
    let word = if command.starts_with('/') && !letters(command).contains(char::is_whitespace) {
        command
    } else {
        let word = before.rsplit(char::is_whitespace).next()?;
        word.starts_with('@').then_some(word)?
    };
    let start = before.len() - word.len();
    // A long paste shows as a label, so nobody can see a name in it.
    (!field.folded(start)).then_some(start..before.len())
}

/// `/model` or `/effort` at the start of the prompt with the name after it, wherever the cursor
/// is. Gives their place, and the command as [`matches`] reads it.
pub(crate) fn asked(field: &Field) -> Option<(Range<usize>, String)> {
    let text = field.text();
    let start = text.len() - text.trim_start().len();
    let (command, after) = [MODEL, EFFORT].into_iter().find_map(|command| {
        let after = behind(command.trim_end(), &text[start..])?;
        let apart = after.starts_with(char::is_whitespace);
        apart.then_some((command, after.trim_start()))
    })?;
    let name = after.split(char::is_whitespace).next()?;
    if name.is_empty() || field.folded(start) {
        return None;
    }
    let end = text.len() - after.len() + name.len();
    // Quotes and a comma belong to the sentence. Nobody can see a name in a folded paste.
    let name = name.trim_matches(|c: char| c.is_ascii_punctuation());
    let name = if field.folded(end - 1) { "" } else { name };
    Some((start..end, format!("{command}{name}")))
}

/// The same, unless Esc made it ordinary text.
pub(crate) fn untaken(field: &Field) -> Option<(Range<usize>, String)> {
    let (at, command) = asked(field)?;
    let verb = command.find(' ').unwrap_or(command.len());
    let text = |(part, name): (&Range<usize>, &str)| {
        // Esc on the command alone counts for each name after it.
        let after = command.strip_prefix(name);
        *part == (at.start..at.start + verb)
            && after.is_some_and(|after| after.is_empty() || after.starts_with(' '))
    };
    (!field.kept().any(text)).then_some((at, command))
}

/// The name that begins here is ordinary text, for as long as its first word stands here.
pub(crate) fn keep(field: &mut Field, name: Range<usize>) {
    let typed = field.text()[name.clone()].trim_end();
    let word = typed.find(char::is_whitespace).unwrap_or(typed.len());
    let command = spelled(field, &name);
    field.keep(name.start..name.start + word, command);
}

/// Whether Esc made the name that somebody types here ordinary text. A command that is no longer
/// about the name from then, or about the start of it, is a new one.
pub(crate) fn is_text(field: &Field, name: &Range<usize>) -> bool {
    let mut here = field.kept().filter(|(at, _)| at.start == name.start);
    here.any(|(_, kept)| !kept.contains(' ') || spelled(field, name).starts_with(kept))
}

/// The name that begins here, as [`matches`] reads it.
fn spelled(field: &Field, name: &Range<usize>) -> String {
    let asked = asked(field).filter(|(at, _)| at.start == name.start);
    let typed = || field.text()[name.clone()].trim_end().to_lowercase();
    asked.map_or_else(typed, |(_, command)| command)
}

/// What the name in [`asked`] stands for, if anybody has it.
pub(crate) fn taken(command: &str, home: &Home) -> Option<Word> {
    let letters = letters(command);
    matches(command, home)
        .into_iter()
        .find(|word| word.is(letters))
}

/// Takes a name out of the text. The cursor stays at its letter.
pub(crate) fn leave_out(field: &mut Field, mut name: Range<usize>) {
    // The space that set it apart goes too, unless a folded paste holds it.
    if field.text()[name.end..].starts_with(' ') && !field.folded(name.end) {
        name.end += 1;
    }
    field.mend(name, Cut::default());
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
    fn grok_names_the_family_without_promising_a_release() {
        for name in ["@grok5", "@grok-5-beta", "@grok-4.7"] {
            assert!(matches(name, &crate::sample::grok()).is_empty());
        }
        for name in ["@grok", "@Grok"] {
            assert_eq!(
                matches(name, &crate::sample::grok())[0],
                Word::Target(Target::Model(Family::Grok))
            );
            assert!(matches(name, &crate::sample::quiet()).is_empty());
        }
    }

    #[test]
    fn a_letter_always_means_the_same_name() {
        let home = sample();
        let first = |letters: &str| {
            let found = matches(&format!("@{letters}"), &home);
            found.first().map(Word::text)
        };
        for (letters, name) in [
            ("a", "Astra"),
            ("c", "Carbon"),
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
        assert_eq!(first("deepseek"), None);
        assert_eq!(first("z"), None);
        assert_eq!(first(""), Some("Sol xhigh".into()), "the last choice");
        // Antigravity serves a Hydrogen too, but nobody can pick it.
        assert!(!matches("@hy", &home).iter().any(|w| w.is("hydrogen")));
        for word in ["@", "/", "/model ", "/effort "] {
            assert!(matches(word, &Home::empty()).is_empty(), "{word}");
        }
    }

    #[test]
    fn a_whole_name_wins_over_a_longer_one() {
        let mut home = sample();
        home.choices.folders = vec!["/a/site-old".into(), "/a/site".into()];
        assert_eq!(matches("@site", &home)[0], Word::Folder("/a/site".into()));
        assert_eq!(
            matches("@sit", &home)[0],
            Word::Folder("/a/site-old".into()),
            "the newest one first"
        );
    }

    #[test]
    fn a_command_is_the_first_word_and_two_of_them_take_a_name() {
        let home = sample();
        let typed = |text: &str| {
            let mut field = Field::default();
            field.paste(text);
            let word = typing(&field)?;
            let word = &field.text()[word];
            let found = matches(word, &home);
            let found: Vec<_> = found.iter().take(3).map(Word::typed).collect();
            Some(format!("{word}: {}", found.join(", ")))
        };
        for (text, want) in [
            ("/", Some("/: /model, /effort, /mission")),
            ("/m", Some("/m: /model, /mission")),
            ("  /cl", Some("/cl: /clear")),
            ("/review", Some("/review: ")),
            ("/clear the cache", None),
            ("Say /cl", None),
            ("/model s", Some("/model s: @sol, @sonnet")),
            ("/model co", Some("/model co: @codex")),
            ("/effort ", Some("/effort : @low, @medium, @high")),
            ("/effort h", Some("/effort h: @high")),
            ("/effort high and", None),
            ("Ask @ter", Some("@ter: @terra")),
        ] {
            assert_eq!(typed(text).as_deref(), want, "{text}");
        }
        let again = Word::Again(Choice {
            openrouter_model: None,
            target: Target::Model(Family::Opus),
            effort: Some(Effort::Max),
            ultra: true,
            folder: None,
            login: None,
        });
        assert_eq!(again.typed(), "@opus @max @ultra");
    }

    #[test]
    fn letters_from_the_middle_of_a_path_offer_nothing_to_enter() {
        let found = |path: &str, at: &[usize]| Found {
            path: path.into(),
            marks: at.iter().map(|i| *i..i + 1).collect(),
        };
        let sure = |letters, path, at: &[usize]| begin_a_part(letters, &found(path, at));
        assert!(sure("ma", "src/main.rs", &[4, 5]));
        assert!(sure("sr", "src/main.rs", &[0, 1]));
        assert!(sure("bar", "src/prompt_bar.rs", &[11, 12, 13]));
        assert!(!sure("bob", "src/about/blob.rs", &[5, 12, 13]));
        assert!(!sure("ain", "src/main.rs", &[5, 6, 7]));
        assert!(!sure("src/", "src/main.rs", &[0, 1, 2, 3]), "it is whole");
        assert!(!sure("", "src/main.rs", &[]));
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

    #[test]
    fn a_name_after_a_command_counts_only_at_the_start() {
        for (text, found) in [
            (
                "/model sonet Fix it",
                Some(("/model sonet", "/model sonet")),
            ),
            (" /effort \thigh", Some(("/effort \thigh", "/effort high"))),
            ("/model\nopus", Some(("/model\nopus", "/model opus"))),
            ("/model opus, go", Some(("/model opus,", "/model opus"))),
            ("/model \"opus\"", Some(("/model \"opus\"", "/model opus"))),
            (
                "/model gpt-6.3!",
                Some(("/model gpt-6.3!", "/model gpt-6.3")),
            ),
            ("/model - go", Some(("/model -", "/model "))),
            ("/model", None),
            ("/model ", None),
            ("/models are here", None),
            ("/effortless work", None),
            ("see /model opus", None),
            ("@model opus", None),
            ("", None),
        ] {
            let mut field = Field::default();
            assert!(text.is_empty() || field.paste(text));
            let seen = asked(&field).map(|(at, command)| (text[at].to_owned(), command));
            let found = found.map(|(at, command)| (at.to_owned(), command.to_owned()));
            assert_eq!(seen, found, "{text:?}");
        }
    }
}
