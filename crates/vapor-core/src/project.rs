// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Infer a possible checkout from a fresh draft. The caller decides which
//! checkouts are trusted and whether this draft permits a change of folder.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::LazyLock;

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

    #[inline(never)]
    fn owner(&self, word: &str) -> Option<Owner> {
        self.by_name.get(word).copied()
    }

    // A spaced name with two different spellings is ambiguous.
    #[inline(never)]
    fn compound(&self, first: &str, second: &str) -> Result<Option<&'static str>, ()> {
        let mut names = ["-", "_"]
            .into_iter()
            .filter(|sep| self.owner(&format!("{first}{sep}{second}")).is_some());
        let sep = names.next();
        if names.next().is_some() {
            Err(())
        } else {
            Ok(sep)
        }
    }

    fn project(&self, name: &str) -> Option<usize> {
        // Short names require an explicit repository label. They can
        // disprove the uniqueness of a path but never win on context.
        if name.len() < 4 {
            return None;
        }
        match self.owner(&name.to_ascii_lowercase())? {
            Owner::One(id) => Some(id),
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
        if let Some(id) = self.project(name) {
            self.learn(Some(id), prompt);
        }
    }

    /// Parse a prior request once when the draft itself supplies its label.
    pub fn learn_named(&mut self, prompt: &str) {
        self.learn(None, prompt);
    }

    fn learn(&mut self, label: Option<usize>, prompt: &str) {
        if self.requests >= HISTORY || prompt.len() > PROMPT_BYTES {
            return;
        }
        let Some(text) = self.normalize(prompt) else {
            return;
        };
        let Some((target, words)) = self.parse(&text) else {
            return;
        };
        let Some(id) = label.or(target) else { return };
        if self.names[id].len() < 4 || target.is_some_and(|other| other != id) {
            return;
        }
        self.requests += 1;
        let mut previous = None;
        for term in words.into_iter().flat_map(terms) {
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
        for term in terms(&text) {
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
        let mut recent = [None; 4];
        let mut winner = None;
        for word in terms(&expanded) {
            let Some(&Owner::One(id)) = self.paths.get(word) else {
                continue;
            };
            let known = self.history.get(word) == Some(&Owner::One(id));
            for &(other, owner, seen) in recent.iter().flatten() {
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
            recent.rotate_right(1);
            recent[0] = Some((word, id, known));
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
                if let Some(sep) = self.compound(first, second).ok()? {
                    if self.owner(first).is_some() || self.owner(second).is_some() {
                        return None;
                    }
                    joins = true;
                    text.replace_range(start - 1..start, sep);
                } else if left == 0
                    && self.owner(first).is_some()
                    && !ordinary(first)
                    && !repository(second)
                    && self.owner(second).is_none()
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
        let mut code_span = None;
        if text.contains(invisible) {
            return None;
        }
        for line in text.lines() {
            let line = line.trim();
            if pasted(line) || describes_task(&words) {
                return None;
            }
            for raw in line.split(|c: char| c.is_whitespace() || ",;!()[]{}<>".contains(c)) {
                let word = raw.trim_end_matches(['.', ':', '?']);
                if word.is_empty() {
                    continue;
                }
                // A single code span in a folder instruction may name a
                // checkout. Never interpret a quoted instruction as a request.
                let word = if let Some(rest) = word.strip_prefix('`') {
                    let name = rest.strip_suffix('`')?;
                    let before = words.strip_suffix(&["the"]).unwrap_or(&words);
                    if !matches!(before.last(), Some(&"in" | &"into" | &"on"))
                        || self.owner(name).is_none()
                        || describes_task(&words)
                    {
                        return None;
                    }
                    if code_span.replace(words.len()).is_some() {
                        return None;
                    }
                    name
                } else if word.starts_with(['"', '\'', '“', '‘']) {
                    return None;
                } else {
                    word
                };
                let word = word
                    .strip_suffix("'s")
                    .or_else(|| word.strip_suffix("’s"))
                    .unwrap_or(word);
                let prev = words.last().copied().unwrap_or_default();
                if overrides(&words, word, sentence, mentioned) {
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
                if self.owner(name).is_some() {
                    if name != word && (prev == "open" || words.ends_with(&["go", "to"])) {
                        return None;
                    }
                    mentioned = Some(words.len());
                }
                header |= raw.ends_with(':') && words.is_empty();
                starts.push(sentence);
                words.push(name);
                // A pasted task may start on this line or the next one.
                if raw.ends_with(':') && describes_task(&words) {
                    return None;
                }
                if raw.ends_with(['.', '?']) && !word.contains('.') {
                    sentence = words.len();
                }
            }
        }

        // A request for directions names the folder without choosing it.
        if directions(&words) {
            return None;
        }
        let mut target = None;
        let mut intended = false;
        let mut competing = false;
        for (i, &word) in words.iter().enumerate() {
            let Some(owner) = self.owner(word) else {
                continue;
            };
            let before = &words[..i];
            let after = &words[i + 1..];
            let prev = before.last().copied().unwrap_or_default();
            let next = after.first().copied().unwrap_or_default();
            let labeled = (repository(prev)
                && !matches!(before, [.., name, _] if self.owner(name).is_some()))
                || matches!(before, [.., "cd", "into" | "to"])
                || (!ordinary(word)
                    && matches!(
                        before,
                        [.., "jump" | "hop" | "go" | "switch", "into" | "to"]
                    ))
                // "Please review project changes" is a request to review.
                // "In the review project" names a checkout.
                || (repository(next) && (!has(ACTION, word)
                    || has("the in on into", prev)
                    || has(ACTION, prev)))
                || matches!(
                    before,
                    [.., "project" | "repo" | "directory", "named" | "called"]
                );
            // A code span may name a symbol in the current project.
            if code_span == Some(i)
                && !labeled
                && !matches!(before, [.., "work" | "working", "in" | "on"])
            {
                return None;
            }
            let heading = header && i == 0 && word.len() >= 3;
            // A repository label following a name is part of that name,
            // even if there is also a checkout called "repo".
            if repository(word) && self.owner(prev).is_some() {
                continue;
            }
            // An ordinary noun or imperative such as "review" has to be
            // identified as a checkout. It may be another destination.
            if !labeled && (ordinary(word) || (word.len() < 4 && !heading)) {
                // A verb at the start of the request or a noun like
                // "the cache" need not veto a specific project elsewhere.
                if !has(ACTION, word) && !has(REFERENCE, word) && word != "work" {
                    competing |= competing_destination(before);
                }
                competing |=
                    matches!(prev, "&" | "+") || (matches!(prev, "and" | "or") && after.is_empty());
                continue;
            }
            let Owner::One(id) = owner else { return None };
            if target.is_some_and(|old| old != id) {
                return None;
            }
            // "orchard ios" can mean a different checkout than "orchard".
            if !next.is_empty() && self.compound(word, next).ok()?.is_some() {
                return None;
            }
            target = Some(id);
            let clause = &words[starts[i]..i];
            intended |= direct(
                clause,
                after,
                labeled || heading,
                word.contains(['.', '-', '_']),
            );
        }
        if competing
            || (words.contains(&"either") && words.contains(&"or"))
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
                    && (words
                        .get(i + 1)
                        .is_some_and(|next| has("vs versus alone unchanged untouched", next))
                        || words[starts[i]..i]
                            .iter()
                            .rev()
                            .take(10)
                            .any(|w| has(NEGATION, w)))
            });
            return (intended && !cancelled).then_some((target, words));
        }
        if words
            .iter()
            .any(|w| has(REFERENCE, w) || has(NEGATION, w) || *w == "here")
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

// An instruction to edit a quotation or pasted task can contain a complete
// folder instruction of its own. The outer request takes precedence.
fn describes_task(before: &[&str]) -> bool {
    before.iter().rev().take(12).any(|w| {
        has(
            "prompt quote message example tutorial translate checklist rewrite",
            w,
        )
    })
}

fn directions(words: &[&str]) -> bool {
    // A command inside a request for an alias or instructions is an example.
    if words.contains(&"cd") && !matches!(words, ["cd", ..] | ["please", "cd", ..]) {
        return true;
    }
    words.windows(2).any(|w| {
        matches!(
            w,
            ["which", "directory" | "folder"] | ["path", "of" | "to"] | ["how", "to"]
        )
    }) || ((words.contains(&"where") || words.windows(2).any(|w| w == ["get", "to"]))
        && words
            .iter()
            .any(|w| repository(w) || has("path directory folder finder", w)))
}

// Check the entire request before either name or history wins. A new
// checkout can have the same name as one the person already trusts.
fn overrides(words: &[&str], word: &str, sentence: usize, mentioned: Option<usize>) -> bool {
    let prev = words.last().copied().unwrap_or_default();
    let clause = &words[sentence..];
    if word == "here" {
        // "Inspect the manifest here" binds the work to this folder,
        // even if the previous sentence described a different project.
        return has("stay work working remain edit change it look", prev)
            || matches!(clause, [.., verb, "the" | "our" | "this", _] | [.., verb, _]
                if has(ACTION, verb) || *verb == "inspect")
            || (mentioned.is_none()
                && clause.iter().rev().take(3).any(|w| has("the this our", w)))
            || (mentioned.is_some_and(|at| at >= sentence && words.len() - at <= 6)
                && !clause.contains(&"show"));
    }
    if repository(word)
        && clause.iter().rev().take(6).any(|w| {
            has(
                "new brand-new create initialize which next naming sibling",
                w,
            )
        })
    {
        return true;
    }
    if matches!(prev, "this" | "current" | "same")
        && (repository(word) || has("folder directory app application site workspace", word))
    {
        return word != "project"
            || prev != "this"
            || mentioned.is_none()
            || words.ends_with(&["in", "this"]);
    }
    (word == "browser" && clause.contains(&"open"))
        || (word == "switching" && prev == "before")
        || (word == "reference" && !has("api code command", prev))
        || (has("folders directories projects repos", word)
            && has("switch change", prev)
            && clause.iter().rev().take(4).any(|w| has(NEGATION, w)))
}

fn pasted(line: &str) -> bool {
    let command = line.split_whitespace().next().is_some_and(|first| {
        has(
            "git npm pnpm yarn cargo brew curl wget traceback error: warning: fatal: info: debug:",
            first,
        )
    });
    command
        || line.starts_with(['>', '$', '#', '{', '['])
        || line.starts_with("- ")
        || line.starts_with("fix(")
        || line.starts_with("feat(")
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

// One string per list avoids a pointer and a relocation per word in the
// release image. All separators are ordinary spaces.
#[inline(never)]
fn has(list: &str, word: &str) -> bool {
    list.as_bytes()
        .split(|b| *b == b' ')
        .any(|entry| entry == word.as_bytes())
}

// A mention used as an example, a source, or a tool should not move the draft.
const NEGATION: &str =
    "not never don't don’t dont avoid without except instead ignore skip leave exclude";
const REFERENCE: &str = "leave compare vs versus unlike reminds run install using use via from match copy about \
    link links linking linked pointing call calls calling redirect reference example \
    examples e.g mirror dependency dependencies compatible upgrade bump mention point \
    support shortcut bindings screenshot url task badge see";
const COMMON: &str = "monday tuesday wednesday thursday friday saturday sunday devtools screenshots workers \
    chrome safari firefox xcode figma blender sketch logic brew docker git npm cargo record \
    plan sync journal rust swift python java kotlin ruby typescript javascript golang test \
    tests docs news build server client home tools browser code work website site data \
    local main model script images files api web app db log logs check help review install \
    release search store archive cache dashboard agent session stack readme canvas shell \
    cloud mobile repo notes apps project version update debug run config settings editor \
    terminal design support example link cli ui dev";
const ACTION: &str = "fix update edit check open change repair improve review restore debug ship refactor \
    rebuild rename investigate maintain patch redesign package build tackle";

fn repository(word: &str) -> bool {
    has("repo repository project checkout", word)
}

// "In docs" identifies a possible checkout. "Run the test suite" does not.
fn competing_destination(before: &[&str]) -> bool {
    before.is_empty()
        || before.last().is_some_and(|word| has(ACTION, word))
        || matches!(
            before.strip_suffix(&["the"]).unwrap_or(before).last(),
            Some(word) if has("in into on at to for from and or", word)
        )
}

fn ordinary(word: &str) -> bool {
    // Every term of every tracked path passes through here.
    static WORDS: LazyLock<HashSet<String>> = LazyLock::new(|| {
        let mut words = HashSet::new();
        for list in [STOP, ACTION, COMMON] {
            for term in list.split(' ') {
                words.insert(term.to_owned());
            }
        }
        words
    });
    WORDS.contains(word)
}

fn comparison(pair: &[&str]) -> bool {
    matches!(pair, [verb, "like"] if has("look work looks works", verb))
        || matches!(pair, ["like", item] if has("the how that those this our their", item))
}

// A preposition alone can introduce a language, a tool, or an example.
// Look for a change or a symptom in the same clause as the name.
fn work(words: &[&str]) -> bool {
    const CHANGE: &str = "work working implement add adjust move remove replace make finish switch show \
        broken error crashes fails hangs freezes bug regression";
    words
        .iter()
        .take(24)
        .any(|w| has(ACTION, w) || has(CHANGE, w))
}

fn direct(before: &[&str], after: &[&str], labeled: bool, identifier: bool) -> bool {
    let last = before.last().copied().unwrap_or_default();
    let next = after.first().copied().unwrap_or_default();
    let action = before
        .strip_suffix(&["the"])
        .unwrap_or(before)
        .last()
        .copied()
        .unwrap_or_default();
    let wish = before.ends_with(&["i'd", "like"]) || before.ends_with(&["i’d", "like"]);
    let references = before.strip_suffix(&["see", "why"]).unwrap_or(before);
    if references.iter().rev().take(12).any(|w| has(REFERENCE, w))
        || before
            .windows(2)
            .rev()
            .take(10)
            .any(|w| comparison(w) || w == ["used", "to"])
        || matches!(before, [.., "what" | "where", "does" | "is"])
        || (last == "the" && (next == "of" || after.starts_with(&["on", "this"])))
        || (last == "for"
            && before
                .iter()
                .rev()
                .take(4)
                .any(|word| has("docs documentation integration client plugin", word)))
        || has(
            "in about sent said asked wrote suggested reported told mentioned",
            next,
        )
        || (!wish && has("like of as than with against", action))
        || has(
            "link links reference example url integration dependency android ios macos windows adapter importer plugin",
            next,
        )
        || after.starts_with(&["as", "a", "reference"])
    {
        return false;
    }
    let location = has("in on at inside within", action)
        && (work(before)
            || work(after)
            || matches!(before, ["in" | "on"])
            || before.ends_with(&["look", "at"])
            || before.ends_with(&["look", "at", "the"])
            || after.starts_with(&["is", "too"])
            || matches!(
                after,
                [
                    "i",
                    "can't" | "can’t" | "don't" | "don’t",
                    "see" | "find",
                    ..
                ]
            ));
    labeled
        || (before == ["for"] && work(after))
        || wish
        || (before.is_empty()
            && !next.is_empty()
            && (identifier
                || has(
                    "crashes fails hangs freezes stopped shows keeps won't won’t doesn't doesn’t isn't isn’t bug regression panel menu",
                    next,
                )))
        || location
        || before.ends_with(&["check", "out"])
        || (last == "need" && next == "to")
        || has("should must", next)
        || (next == "needs" && !matches!(after.get(1), Some(&"a" | &"an")))
        || has(ACTION, action)
        || (last == "to"
            && before
                .iter()
                .rev()
                .take(7)
                .any(|w| has("add back switch return move", w)))
        || (before.len() < 16
            && (has("make think how why", last)
                || (before.ends_with(&["why", "does"])
                    && has("crash hang fail freeze exit stop restart", next))
                || (before.is_empty() && has("has does is", next))))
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

const STOP: &str = "this that from with them they here what when only need want please make file project \
    readme html source page";

fn terms(word: &str) -> impl Iterator<Item = &str> {
    word.split(|c: char| !c.is_alphabetic())
        .filter(|w| (4..=32).contains(&w.len()) && !ordinary(w))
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
