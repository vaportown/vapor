// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Infer a possible checkout from a fresh draft. The caller decides which
//! checkouts are trusted and whether this draft permits a change of folder.

use std::collections::{HashMap, HashSet};
use std::fmt;

// Never decide from a prefix. The rest could name a second project.
const PROMPT_BYTES: usize = 8192;
const NAMES: usize = 4096;
const TERMS: usize = 65_536;
const HISTORY: usize = 100;

#[derive(Default, Clone)]
pub struct Index {
    names: Vec<String>,
    by_name: HashMap<String, Owner>,
    paths: HashMap<String, Owner>,
    history: HashMap<String, Owner>,
    // Adjacent terms from a single source. A word in one file and a
    // second word in an unrelated file are weak evidence, even if unique.
    path_pairs: HashSet<String>,
    history_pairs: HashSet<String>,
    requests: usize,
    incomplete: bool,
}

// Do not include a person's search terms, paths, or project names.
impl fmt::Debug for Index {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Index")
            .field("projects", &self.names.len())
            .field("requests", &self.requests)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Owner {
    One(usize),
    Shared,
}

impl Index {
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        let mut index = Self::default();
        for (id, name) in names.into_iter().enumerate() {
            if id >= NAMES {
                return Self::default();
            }
            if name.len() > 128
                || !name.starts_with(|c: char| c.is_ascii_alphabetic())
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            {
                continue;
            }
            index
                .by_name
                .entry(name.to_ascii_lowercase())
                .and_modify(|owner| *owner = Owner::Shared)
                .or_insert(Owner::One(index.names.len()));
            index.names.push(name);
        }
        index
    }

    fn project(&self, name: &str) -> Option<usize> {
        // Short names require an explicit repository label. They can
        // disprove the uniqueness of a path but never win on context.
        if name.len() < 4 {
            return None;
        }
        match self.by_name.get(&name.to_ascii_lowercase())? {
            Owner::One(id) => Some(*id),
            Owner::Shared => None,
        }
    }

    /// Discard prior requests but keep the checkout catalog and tracked paths.
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.history_pairs.clear();
        self.requests = 0;
    }

    /// A label comes from the work done, never the frequency of starts in a folder.
    pub fn add_history(&mut self, name: &str, prompt: &str) {
        let Some(id) = self.project(name) else { return };
        if self.requests >= HISTORY || prompt.len() > PROMPT_BYTES {
            return;
        }
        let Some(text) = self.normalize(prompt) else {
            return;
        };
        let Some((target, words)) = self.parse(&text) else {
            return;
        };
        if target.is_some_and(|other| other != id) {
            return;
        }
        self.requests += 1;
        let mut previous = None;
        for term in terms(words.into_iter()) {
            record(&mut self.history, term, id);
            record_pair(&mut self.history_pairs, previous, term);
            previous = Some(term);
        }
    }

    pub fn add_path(&mut self, name: &str, path: &str) {
        if path.len() > 4096 || path.starts_with('/') {
            self.incomplete = true;
            return;
        }
        let id = self.project(name);
        // File names often join the same words that appear separately in prose.
        let mut text = String::with_capacity(path.len());
        split_case(path, &mut text);
        let mut previous = None;
        for term in terms(std::iter::once(text.as_str())) {
            if let Some(id) = id {
                record_pair(&mut self.path_pairs, previous, term);
                previous = Some(term);
                record(&mut self.paths, term, id);
            } else if self.paths.len() < TERMS {
                // A short or duplicate basename cannot win, but it can rule out uniqueness.
                self.paths.insert(term.into(), Owner::Shared);
            }
        }
    }

    /// An explicit mention suitable for labeling an earlier request.
    pub fn named(&self, prompt: &str) -> Option<&str> {
        if prompt.len() > PROMPT_BYTES {
            return None;
        }
        let (target, _) = self.parse(&self.normalize(prompt)?)?;
        Some(&self.names[target?])
    }

    /// A contextual match needs two words unique to the project's paths
    /// and adjacent in a path or named request. One must also be unique
    /// to the project's history.
    pub fn find(&self, prompt: &str) -> Option<&str> {
        if self.names.is_empty() || prompt.len() > PROMPT_BYTES {
            return None;
        }
        let text = self.normalize(prompt)?;
        let (target, _) = self.parse(&text)?;
        if let Some(id) = target {
            return Some(&self.names[id]);
        }
        // An incomplete vocabulary could hide a second match.
        if self.incomplete
            || self.history.is_empty()
            || self.paths.is_empty()
            || self.history.len() >= TERMS
            || self.paths.len() >= TERMS
            || self.history_pairs.len() >= TERMS
            || self.path_pairs.len() >= TERMS
        {
            return None;
        }
        // Keep CamelCase file names useful without making a component
        // of an identifier an explicit project mention.
        let mut expanded = String::with_capacity(prompt.len());
        for token in prompt.split_whitespace().filter_map(mention) {
            expanded.push(' ');
            split_case(token, &mut expanded);
        }
        let mut recent = std::collections::VecDeque::new();
        let mut winner = None;
        for word in terms(std::iter::once(expanded.as_str())) {
            let Some(&Owner::One(id)) = self.paths.get(word) else {
                continue;
            };
            let known = self.history.get(word) == Some(&Owner::One(id));
            for &(other, owner, seen) in &recent {
                if owner == id && other != word && (known || seen) {
                    let key = pair(other, word);
                    if self.path_pairs.contains(&key) || self.history_pairs.contains(&key) {
                        if winner.is_some_and(|owner| owner != id) {
                            return None;
                        }
                        winner = Some(id);
                    }
                }
            }
            // Limit work per word even on a long list of file names.
            if recent.len() == 4 {
                recent.pop_front();
            }
            recent.push_back((word, id, known));
        }
        Some(&self.names[winner?])
    }

    // Accept "Silver Grove" for silver-grove or silver_grove only with
    // two capitalized words. A competing spelling or standalone name
    // makes the whole request ambiguous. Never join across punctuation.
    fn normalize(&self, prompt: &str) -> Option<String> {
        let mut text = prompt.to_ascii_lowercase();
        let mut start = 0;
        let mut previous = None;
        let mut joined = false;
        for chunk in prompt.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            let capital = word.starts_with(|c: char| c.is_ascii_uppercase());
            let mut joins = false;
            if let Some(left) = previous
                && capital
            {
                let right = word.trim_end_matches(['.', ',', ':', '?']);
                let right = right
                    .strip_suffix("'s")
                    .or_else(|| right.strip_suffix("’s"))
                    .unwrap_or(right);
                let first = &text[left..start - 1];
                let second = &text[start..start + right.len()];
                // Never select a prefix of a longer title.
                if joined && !repository(second) {
                    return None;
                }
                let mut matches = ["-", "_"]
                    .into_iter()
                    .filter(|sep| self.by_name.contains_key(&format!("{first}{sep}{second}")));
                if let Some(sep) = matches.next() {
                    if matches.next().is_some()
                        || self.by_name.contains_key(first)
                        || self.by_name.contains_key(second)
                    {
                        return None;
                    }
                    joins = true;
                    text.replace_range(start - 1..start, sep);
                } else if left == 0
                    && self.by_name.contains_key(first)
                    && !ordinary(first)
                    && !repository(second)
                    && !self.by_name.contains_key(second)
                {
                    // A longer product name may start with a known name.
                    return None;
                }
            }
            joined = joins;
            previous = (capital && chunk.ends_with(' ')).then_some(start);
            start += chunk.len();
        }
        Some(text)
    }

    /// None rejects both the explicit and contextual paths, even when
    /// another part of the prompt would have made a strong match.
    fn parse<'a>(&self, text: &'a str) -> Option<(Option<usize>, Vec<&'a str>)> {
        let mut words: Vec<&str> = Vec::new();
        let mut header = false;
        let mut sentence = 0;
        let mut starts = Vec::new();
        let mut mentioned = None;
        if text.contains(invisible) {
            return None;
        }
        for line in text.lines() {
            let line = line.trim();
            if pasted(line) {
                return None;
            }
            for raw in line.split(|c: char| c.is_whitespace() || ",;!()[]{}<>".contains(c)) {
                let word = raw.trim_end_matches(['.', ':', '?']);
                if word.is_empty() {
                    continue;
                }
                if word.starts_with(['"', '\'', '`', '“', '‘']) {
                    return None;
                }
                let word = word
                    .strip_suffix("'s")
                    .or_else(|| word.strip_suffix("’s"))
                    .unwrap_or(word);
                let prev = words.last().copied().unwrap_or_default();
                if (matches!(prev, "this" | "current" | "same")
                    && (repository(word)
                        || matches!(
                            word,
                            "folder"
                                | "directory"
                                | "app"
                                | "application"
                                | "site"
                                | "workspace"
                                | "checkout"
                        ))
                    && (word != "project"
                        || prev != "this"
                        || mentioned.is_none()
                        || words.ends_with(&["in", "this"])))
                    || (word == "here"
                        && (matches!(prev, "stay" | "work" | "remain" | "edit" | "change")
                            || (mentioned
                                .is_some_and(|at| at >= sentence && words.len() - at <= 6)
                                && !words[sentence..].contains(&"show"))))
                {
                    return None;
                }
                // A local basename cannot verify the owner in a forge URL.
                if word
                    .trim_start_matches("https://")
                    .trim_start_matches("http://")
                    .starts_with("github.com/")
                {
                    return None;
                }
                let Some(name) = mention(word) else { continue };
                if self.by_name.contains_key(name) {
                    mentioned = Some(words.len());
                }
                header |= raw.ends_with(':') && words.is_empty();
                starts.push(sentence);
                words.push(name);
                if raw.ends_with(['.', '?']) && !word.contains('.') {
                    sentence = words.len();
                }
            }
        }

        let mut target = None;
        let mut intended = false;
        let mut competing = false;
        for (i, &word) in words.iter().enumerate() {
            let Some(owner) = self.by_name.get(word) else {
                continue;
            };
            let before = &words[..i];
            let after = &words[i + 1..];
            let prev = before.last().copied().unwrap_or_default();
            let next = after.first().copied().unwrap_or_default();
            let labeled = (repository(prev)
                && !matches!(before, [.., name, _] if self.by_name.contains_key(*name)))
                || matches!(before, [.., "cd", "into" | "to"])
                || (!ordinary(word)
                    && matches!(
                        before,
                        [.., "jump" | "hop" | "go" | "switch", "into" | "to"]
                    ))
                // "Please review project changes" is a request to review.
                // "In the review project" names a checkout.
                || (repository(next) && (!ACTION.contains(&word)
                    || matches!(prev, "the" | "in" | "on" | "into")
                    || ACTION.contains(&prev)))
                || matches!(
                    before,
                    [.., "project" | "repo" | "directory", "named" | "called"]
                );
            let heading = header && i == 0 && word.len() >= 3;
            // A repository label following a name is part of that name,
            // even if there is also a checkout called "repo".
            if repository(word) && self.by_name.contains_key(prev) {
                continue;
            }
            // An ordinary noun or imperative such as "review" has to be
            // identified as a checkout. It may be another destination.
            if !labeled && (ordinary(word) || (word.len() < 4 && !heading)) {
                // A verb at the start of the request or a noun like
                // "the cache" need not veto a specific project elsewhere.
                if !ACTION.contains(&word) && !REFERENCE.contains(&word) && word != "work" {
                    competing |= competing_destination(before);
                }
                competing |=
                    matches!(prev, "&" | "+") || (matches!(prev, "and" | "or") && after.is_empty());
                continue;
            }
            let Owner::One(id) = *owner else { return None };
            if target.is_some_and(|old| old != id) {
                return None;
            }
            // "orchard ios" can mean a different checkout than "orchard".
            if !next.is_empty()
                && (self.by_name.contains_key(&format!("{word}-{next}"))
                    || self.by_name.contains_key(&format!("{word}_{next}")))
            {
                return None;
            }
            target = Some(id);
            let clause = &words[starts[i]..i];
            intended |= direct(clause, after, labeled);
        }
        if competing
            || words.windows(2).any(|w| {
                matches!(
                    w,
                    ["cancel", "that"] | ["never", "mind"] | ["as", "reference"]
                )
            })
        {
            return None;
        }
        if let Some(id) = target {
            // Once we know the destination, check every mention for
            // corrections. "Leave docs alone" can cancel "in the docs
            // repo" even though bare "docs" cannot select the checkout.
            let cancelled = words.iter().enumerate().any(|(i, word)| {
                word.eq_ignore_ascii_case(&self.names[id])
                    && (matches!(
                        words.get(i + 1),
                        Some(&("vs" | "versus" | "alone" | "unchanged" | "untouched"))
                    ) || words[starts[i]..i]
                        .iter()
                        .rev()
                        .take(10)
                        .any(|w| NEGATION.contains(w)))
            });
            return (intended && !cancelled).then_some((target, words));
        }
        if words
            .iter()
            .any(|w| REFERENCE.contains(w) || NEGATION.contains(w) || *w == "here")
            || words.windows(2).any(comparison)
        {
            return None;
        }
        Some((target, words))
    }
}

fn invisible(c: char) -> bool {
    c.is_control() && !matches!(c, '\t' | '\r' | '\n')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
}

fn pasted(line: &str) -> bool {
    line.starts_with(['>', '$', '#', '{', '['])
        || matches!(
            line.split_whitespace().next(),
            Some(
                "git"
                    | "npm"
                    | "pnpm"
                    | "yarn"
                    | "cargo"
                    | "brew"
                    | "curl"
                    | "wget"
                    | "traceback"
                    | "error:"
                    | "warning:"
                    | "fatal:"
                    | "info:"
                    | "debug:"
            )
        )
        || (line.starts_with(|c: char| c.is_ascii_digit())
            && line
                .split_whitespace()
                .take(2)
                .any(|word| word.contains(':')))
}

fn mention(word: &str) -> Option<&str> {
    // Ignore attachment paths, email addresses, and URL tails.
    let rest = word
        .strip_prefix("https://")
        .or_else(|| word.strip_prefix("http://"))
        .unwrap_or(word);
    if let Some((host, _)) = rest.split_once(['/', '?', '#']) {
        return host.contains('.').then_some(host);
    }
    (!rest.contains(['@', '/', '\\', ':', '='])).then_some(rest)
}

// A mention used as an example, a source, or a tool should not move the draft.
const NEGATION: &[&str] = &[
    "not", "never", "don't", "don’t", "dont", "avoid", "without", "except", "instead", "ignore",
    "skip", "leave", "exclude",
];
const REFERENCE: &[&str] = &[
    "leave",
    "compare",
    "vs",
    "versus",
    "unlike",
    "reminds",
    "run",
    "install",
    "using",
    "use",
    "via",
    "from",
    "match",
    "copy",
    "about",
    "link",
    "links",
    "linking",
    "linked",
    "pointing",
    "call",
    "calls",
    "calling",
    "redirect",
    "reference",
    "example",
    "examples",
    "e.g",
    "mirror",
    "dependency",
    "dependencies",
    "compatible",
    "upgrade",
    "bump",
    "mention",
    "point",
    "support",
    "shortcut",
    "bindings",
    "screenshot",
    "url",
    "task",
    "badge",
    "see",
];
const COMMON: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "devtools",
    "screenshots",
    "workers",
    "plan",
    "sync",
    "journal",
    "rust",
    "swift",
    "python",
    "java",
    "kotlin",
    "ruby",
    "typescript",
    "javascript",
    "golang",
    "test",
    "tests",
    "docs",
    "news",
    "build",
    "server",
    "client",
    "home",
    "tools",
    "browser",
    "code",
    "work",
    "website",
    "site",
    "data",
    "local",
    "main",
    "model",
    "script",
    "images",
    "files",
    "api",
    "web",
    "app",
    "db",
    "log",
    "logs",
    "check",
    "help",
    "review",
    "install",
    "release",
    "search",
    "store",
    "archive",
    "cache",
    "dashboard",
    "agent",
    "session",
    "stack",
    "readme",
    "canvas",
    "shell",
    "cloud",
    "mobile",
    "repo",
    "notes",
    "apps",
    "project",
    "version",
    "update",
    "debug",
    "run",
    "config",
    "settings",
    "editor",
    "terminal",
    "design",
    "support",
    "example",
    "link",
    "cli",
    "ui",
    "dev",
];
const ACTION: &[&str] = &[
    "fix",
    "update",
    "edit",
    "check",
    "open",
    "change",
    "repair",
    "improve",
    "review",
    "restore",
    "debug",
    "ship",
    "refactor",
    "rebuild",
    "rename",
    "investigate",
    "maintain",
    "patch",
    "redesign",
    "package",
    "build",
    "tackle",
];

fn repository(word: &str) -> bool {
    matches!(word, "repo" | "repository" | "project" | "checkout")
}

// "In docs" identifies a possible checkout. "Run the test suite" does not.
fn competing_destination(before: &[&str]) -> bool {
    before.is_empty()
        || before.last().is_some_and(|word| ACTION.contains(word))
        || matches!(
            before.strip_suffix(&["the"]).unwrap_or(before).last(),
            Some(&("in" | "into" | "on" | "at" | "to" | "for" | "from" | "and" | "or"))
        )
}

fn ordinary(word: &str) -> bool {
    COMMON.contains(&word) || ACTION.contains(&word) || STOP.contains(&word)
}

fn comparison(pair: &[&str]) -> bool {
    matches!(
        pair,
        ["look" | "work" | "looks" | "works", "like"]
            | [
                "like",
                "the" | "how" | "that" | "those" | "this" | "our" | "their"
            ]
    )
}

fn direct(before: &[&str], after: &[&str], labeled: bool) -> bool {
    let last = before.last().copied().unwrap_or_default();
    let next = after.first().copied().unwrap_or_default();
    let action = before
        .strip_suffix(&["the"])
        .unwrap_or(before)
        .last()
        .copied();
    let wish = before.ends_with(&["i'd", "like"]) || before.ends_with(&["i’d", "like"]);
    let references = before.strip_suffix(&["see", "why"]).unwrap_or(before);
    if references
        .iter()
        .rev()
        .take(12)
        .any(|w| REFERENCE.contains(w))
        || before.windows(2).rev().take(10).any(comparison)
        || before.ends_with(&["how", "to", "open"])
        || (last == "for"
            && before.iter().rev().take(4).any(|word| {
                matches!(
                    *word,
                    "docs" | "documentation" | "integration" | "client" | "plugin"
                )
            }))
        || matches!(
            next,
            "in" | "about"
                | "sent"
                | "said"
                | "asked"
                | "wrote"
                | "suggested"
                | "reported"
                | "told"
        )
        || (!wish
            && matches!(
                action,
                Some("like" | "of" | "as" | "than" | "with" | "against")
            ))
        || matches!(
            next,
            "link"
                | "links"
                | "reference"
                | "example"
                | "url"
                | "integration"
                | "dependency"
                | "android"
                | "ios"
                | "macos"
                | "windows"
                | "adapter"
                | "importer"
                | "plugin"
        )
        || after.starts_with(&["as", "a", "reference"])
    {
        return false;
    }
    labeled
        || wish
        || (before.is_empty() && !matches!(next, "" | "a" | "the" | "our" | "this" | "that"))
        || matches!(action, Some("in" | "on" | "at" | "inside"))
        || before.ends_with(&["check", "out"])
        || (last == "need" && next == "to")
        || matches!(next, "should" | "needs" | "must")
        || action.is_some_and(|w| ACTION.contains(&w))
        || (last == "to"
            && before
                .iter()
                .rev()
                .take(7)
                .any(|w| matches!(*w, "add" | "back" | "switch" | "return" | "move")))
        || (before.len() < 16
            && (matches!(
                last,
                "for" | "make" | "does" | "is" | "think" | "how" | "why"
            ) || matches!(next, "is" | "has" | "does" | "was" | "had")))
}

fn split_case(text: &str, result: &mut String) {
    let mut lower = false;
    for c in text.chars() {
        if lower && c.is_ascii_uppercase() {
            result.push(' ');
        }
        result.push(c.to_ascii_lowercase());
        lower = c.is_ascii_lowercase();
    }
}

fn pair(a: &str, b: &str) -> String {
    if a < b {
        format!("{a} {b}")
    } else {
        format!("{b} {a}")
    }
}

fn record_pair(pairs: &mut HashSet<String>, previous: Option<&str>, term: &str) {
    if let Some(prev) = previous
        && prev != term
        && pairs.len() < TERMS
    {
        pairs.insert(pair(prev, term));
    }
}

const STOP: &[&str] = &[
    "this", "that", "from", "with", "them", "they", "here", "what", "when", "only", "need", "want",
    "please", "make", "file", "project", "readme", "html", "source", "page",
];

fn terms<'a>(words: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    words
        .flat_map(|word| word.split(|c: char| !c.is_alphabetic()))
        .filter(|w| {
            (4..=32).contains(&w.len())
                && !STOP.contains(w)
                && !COMMON.contains(w)
                && !ACTION.contains(w)
        })
}

fn record(map: &mut HashMap<String, Owner>, word: &str, id: usize) {
    if let Some(owner) = map.get_mut(word) {
        if *owner != Owner::One(id) {
            *owner = Owner::Shared;
        }
    } else if map.len() < TERMS {
        map.insert(word.into(), Owner::One(id));
    }
}

#[cfg(test)]
mod tests;
