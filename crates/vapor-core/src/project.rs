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
    requests: usize,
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
            // Keep short names as conflicts, never as destinations or labels.
            if name.len() < 4 {
                index
                    .by_name
                    .insert(name.to_ascii_lowercase(), Owner::Shared);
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
        match self.by_name.get(&name.to_ascii_lowercase())? {
            Owner::One(id) => Some(*id),
            Owner::Shared => None,
        }
    }

    /// Discard prior requests but keep the checkout catalog and tracked paths.
    pub fn clear_history(&mut self) {
        self.history.clear();
        self.requests = 0;
    }

    /// A label comes from the work done, never the frequency of starts in a folder.
    pub fn add_history(&mut self, name: &str, prompt: &str) {
        let Some(id) = self.project(name) else { return };
        if self.requests >= HISTORY || prompt.len() > PROMPT_BYTES {
            return;
        }
        let text = prompt.to_ascii_lowercase();
        let Some((target, words)) = self.parse(&text) else {
            return;
        };
        if target.is_some_and(|other| other != id) {
            return;
        }
        self.requests += 1;
        for term in terms(words.into_iter()) {
            record(&mut self.history, term, id);
        }
    }

    pub fn add_path(&mut self, name: &str, path: &str) {
        if path.len() > 512 || path.starts_with('/') {
            return;
        }
        let id = self.project(name);
        // File names often join the same words that appear separately in prose.
        let mut text = String::with_capacity(path.len());
        let mut lower = false;
        for c in path.chars() {
            if lower && c.is_ascii_uppercase() {
                text.push(' ');
            }
            text.push(c.to_ascii_lowercase());
            lower = c.is_ascii_lowercase();
        }
        for term in terms(std::iter::once(text.as_str())) {
            if let Some(id) = id {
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
        let (target, _) = self.parse(&prompt.to_ascii_lowercase())?;
        Some(&self.names[target?])
    }

    /// A direct name wins. Otherwise a project needs two distinct words
    /// unique to its tracked paths, one also unique to its earlier requests.
    pub fn find(&self, prompt: &str) -> Option<&str> {
        if self.names.is_empty() || prompt.len() > PROMPT_BYTES {
            return None;
        }
        let text = prompt.to_ascii_lowercase();
        let (target, words) = self.parse(&text)?;
        if let Some(id) = target {
            return Some(&self.names[id]);
        }
        // An incomplete vocabulary could hide a second match.
        if self.history.is_empty()
            || self.paths.is_empty()
            || self.history.len() >= TERMS
            || self.paths.len() >= TERMS
        {
            return None;
        }
        let mut seen = HashSet::new();
        let mut candidates = HashMap::<usize, (usize, bool)>::new();
        for word in terms(words.into_iter()) {
            let Some(&Owner::One(id)) = self.paths.get(word) else {
                continue;
            };
            if seen.insert(word) {
                let (count, known) = candidates.entry(id).or_default();
                *count += 1;
                *known |= self.history.get(word) == Some(&Owner::One(id));
            }
        }
        let mut choices = candidates
            .into_iter()
            .filter(|(_, (n, known))| *n >= 2 && *known);
        let (winner, _) = choices.next()?;
        choices
            .next()
            .is_none()
            .then(|| self.names[winner].as_str())
    }

    /// None rejects both the explicit and contextual paths, even when
    /// another part of the prompt would have made a strong match.
    fn parse<'a>(&self, text: &'a str) -> Option<(Option<usize>, Vec<&'a str>)> {
        let mut words: Vec<&str> = Vec::new();
        let mut target: Option<usize> = None;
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
                if (matches!(prev, "this" | "current")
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
                    && (target.is_none()
                        || word != "project"
                        || prev == "current"
                        || words.ends_with(&["in", "this"])))
                    || (word == "here" && matches!(prev, "stay" | "work" | "remain"))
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
                // A compound name may also be written as two words. Do not
                // choose its first word when both checkouts exist.
                if target.is_some_and(|id| self.names[id].eq_ignore_ascii_case(prev))
                    && self.by_name.contains_key(&format!("{prev}-{name}"))
                {
                    return None;
                }
                if let Some(owner) = self.by_name.get(name) {
                    if (name.len() < 4 || COMMON.contains(&name)) && !repository(prev) {
                        if competing_destination(&words) {
                            return None;
                        }
                    } else {
                        let Owner::One(id) = *owner else { return None };
                        if target.is_some_and(|old| old != id) {
                            return None;
                        }
                        target = Some(id);
                    }
                }
                words.push(name);
            }
        }
        if let Some(id) = target {
            let mut intended = false;
            for (i, &word) in words.iter().enumerate() {
                if !word.eq_ignore_ascii_case(&self.names[id]) {
                    continue;
                }
                let before = &words[..i];
                let next = words.get(i + 1).copied().unwrap_or_default();
                // Include "do not make any changes to" without making an
                // unrelated negative earlier in a long request decisive.
                let window = if before.ends_with(&["changes", "to"]) {
                    6
                } else {
                    4
                };
                if before
                    .iter()
                    .rev()
                    .take(window)
                    .any(|w| NEGATION.contains(w))
                    || matches!(next, "vs" | "versus" | "alone")
                {
                    return None;
                }
                intended |= direct(word, before, next);
            }
            if !intended {
                return None;
            }
        } else if words
            .iter()
            .any(|w| REFERENCE.contains(w) || NEGATION.contains(w) || *w == "here")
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
];
const REFERENCE: &[&str] = &[
    "leave",
    "compare",
    "vs",
    "versus",
    "unlike",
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
];
const COMMON: &[&str] = &[
    "test", "tests", "docs", "news", "build", "server", "client", "home", "tools", "browser",
    "code", "work", "website", "site", "data", "local", "main", "model", "script", "images",
    "files",
];
const ACTION: &[&str] = &[
    "fix", "update", "edit", "check", "open", "change", "repair", "improve", "review", "restore",
];

fn repository(word: &str) -> bool {
    matches!(word, "repo" | "repository" | "project")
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

fn direct(name: &str, before: &[&str], next: &str) -> bool {
    let last = before.last().copied().unwrap_or_default();
    let action = before
        .strip_suffix(&["the"])
        .unwrap_or(before)
        .last()
        .copied();
    if before.iter().rev().take(4).any(|w| REFERENCE.contains(w))
        || matches!(action, Some("like" | "of" | "as" | "than"))
        || matches!(next, "link" | "links" | "reference")
    {
        return false;
    }
    if repository(last) {
        return true;
    }
    before.is_empty()
        || name.contains(['.', '-', '_'])
        || matches!(last, "in" | "on" | "at")
        || matches!(next, "should" | "needs" | "must")
        || action.is_some_and(|w| ACTION.contains(&w))
        || (before.len() < 16
            && (matches!(last, "for" | "make" | "does" | "is" | "the" | "think")
                || matches!(next, "is" | "has" | "does" | "was" | "had")))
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
