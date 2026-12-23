// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session keeps its model, effort, and ultracode through every move and restore, also
//! when the person changed them inside the client. The client's own record says what they
//! are, and each later launch of that client gets them as options.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_core::strength;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Client, Effort, Family};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::claude_running::{Aside, Running};
use vapor_providers::model_cache::{self, Lists};
use vapor_providers::{codex_running, manager_turn};

/// How much of a record one look reads while the client runs. A record can be hundreds
/// of megabytes, and the terminal must not wait for it.
pub(super) const STEP: u64 = 4 << 20;
/// How long between two looks.
const PAUSE: Duration = Duration::from_millis(500);

/// The effort of a client that chooses its own: the person typed `/effort auto`, and no
/// launch names a level after that.
const AUTO: &str = "auto";

/// Whether a line of a Claude record is the output of a command that left the effort to
/// the client, or set a level. The reader of the record knows the levels alone.
fn effort_auto(line: &str) -> Option<bool> {
    if !line.contains("<local-command-stdout>") {
        return None;
    }
    let row: serde_json::Value = serde_json::from_str(line).ok()?;
    let content = row["message"]["content"]
        .as_str()
        .or_else(|| row["content"].as_str())?;
    let said = content
        .trim_start()
        .strip_prefix("<local-command-stdout>")?;
    if row["isSidechain"] == true {
        return None;
    }
    let auto = [
        "Effort level set to auto",
        "Effort set to auto",
        "Cleared effort from settings",
    ];
    if auto.iter().any(|words| said.starts_with(words)) {
        Some(true)
    } else {
        said.contains("Set effort level to ").then_some(false)
    }
}

/// What a client last ran with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    model: Option<String>,
    effort: Option<String>,
    ultracode: Option<bool>,
    /// What runs in their place on a login that lacks the release or the level. The session
    /// has its own again on the next login that offers them.
    older: Option<String>,
    lower: Option<String>,
    /// What Vapor gave a client for the switch when nobody turned it on or off in there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switch: Option<bool>,
}

/// Reads one conversation's record as the client adds to it.
pub(super) struct Follower {
    login: AccountId,
    id: String,
    at: u64,
    /// Where the record ended at the first look. What stands before is history: it fills
    /// in what Vapor doesn't know, and what Vapor started the client with stays.
    history: Option<u64>,
    old: Running,
    found: Running,
    aside: Aside,
    /// The last word on the effort was `/effort auto`.
    auto: bool,
    looked: Instant,
}

impl Follower {
    pub(super) fn new(login: &AccountId, id: &str) -> Self {
        Self {
            login: login.clone(),
            id: id.to_owned(),
            at: 0,
            history: None,
            old: Running::default(),
            found: Running::default(),
            aside: Aside::default(),
            auto: false,
            looked: Instant::now(),
        }
    }

    pub(super) fn follows(&self, login: &AccountId, id: &str) -> bool {
        &self.login == login && self.id == id
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        now.duration_since(self.looked) >= PAUSE
    }

    /// Reads about `budget` bytes of whole lines that are new. Answers once it has read
    /// to the end, since an older part of the record would name older settings.
    pub(super) fn read(
        &mut self,
        login: &AccountRecord,
        home: &Path,
        cwd: &str,
        budget: u64,
    ) -> Option<(Running, Running)> {
        self.looked = Instant::now();
        let note: fn(&mut Running, &str) = match login.provider {
            ProviderKind::Claude => Running::note,
            ProviderKind::Codex => codex_running::note,
            // Antigravity names its level in the model, and its record names neither.
            ProviderKind::Antigravity => return None,
        };
        let path = manager_turn::transcript(login, home, cwd, &self.id)?;
        let mut file = vapor_os::private_file::open_regular(&path).ok()?;
        let length = file.metadata().ok()?.len();
        if length < self.at {
            self.at = 0;
        }
        let history = *self.history.get_or_insert(length);
        file.seek(SeekFrom::Start(self.at)).ok()?;
        let mut input = BufReader::with_capacity(1 << 16, file);
        let mut line = Vec::new();
        let end = self.at.saturating_add(budget);
        while self.at < end {
            line.clear();
            let read = input.read_until(b'\n', &mut line).ok()?;
            // The client is still writing its last line.
            if line.last() != Some(&b'\n') {
                return Some(self.news());
            }
            let into = match self.at < history {
                true => &mut self.old,
                false => &mut self.found,
            };
            self.at += read as u64;
            if let Ok(text) = std::str::from_utf8(&line) {
                std::mem::swap(&mut into.aside, &mut self.aside);
                note(into, text);
                std::mem::swap(&mut into.aside, &mut self.aside);
                if login.provider == ProviderKind::Claude {
                    self.auto = effort_auto(text).unwrap_or(self.auto);
                }
            }
        }
        None
    }

    /// What the history says and what is new since the last answer. Each is told once, so
    /// that an old row never takes back what was learned in another way since.
    fn news(&mut self) -> (Running, Running) {
        let mut old = std::mem::take(&mut self.old);
        let mut new = std::mem::take(&mut self.found);
        if self.auto {
            old.effort = None;
            new.effort = Some(AUTO.into());
        }
        (old, new)
    }
}

impl Kept {
    /// What a launch of `kind` with these arguments runs with.
    pub(super) fn of(kind: ProviderKind, args: &[String]) -> Self {
        let mut kept = Self::default();
        for (start, words, is_model) in settings(kind, args) {
            let word = &args[start + words - 1];
            let value = match words {
                1 => word.split_once('=').map_or("", |(_, value)| value),
                _ => word,
            };
            // Codex spells its level `model_reasoning_effort="high"`.
            let value = value.rsplit('=').next().unwrap_or(value).trim_matches('"');
            match is_model {
                true => kept.model = Some(value.to_owned()),
                false => kept.effort = Some(value.to_owned()),
            }
        }
        if kind == ProviderKind::Claude {
            if kept.effort.as_deref() == Some("ultracode") {
                (kept.effort, kept.ultracode) = (None, Some(true));
            }
            let set = args.windows(2).rev().find_map(|pair| {
                let settings = serde_json::from_str::<serde_json::Value>(&pair[1]).ok();
                settings.filter(|_| pair[0] == "--settings")?["ultracode"].as_bool()
            });
            kept.ultracode = set.or(kept.ultracode);
        }
        kept
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.older.as_deref().or(self.model.as_deref())
    }

    pub(crate) fn effort(&self) -> Option<&str> {
        self.lower.as_deref().or(self.effort.as_deref())
    }

    /// Takes what is newer over what was known. What it doesn't say stays.
    pub(super) fn over(&mut self, newer: &Self) {
        self.model = newer.model().map(str::to_owned).or(self.model.take());
        self.effort = newer.effort().map(str::to_owned).or(self.effort.take());
    }

    /// Fills in from a record what isn't known otherwise. What Vapor gave the client is known.
    pub(super) fn fill(&mut self, found: &Running) {
        if self.older.is_none() {
            self.model = self.model.take().or_else(|| found.model.clone());
        }
        if self.lower.is_none() {
            self.effort = self.effort.take().or_else(|| found.effort.clone());
        }
        if self.switch.is_none() {
            self.ultracode = self.ultracode.or(found.ultracode);
        }
    }

    /// The client runs with ultracode, as its launch or its screen says.
    pub(super) fn ultracode_is_on(&mut self) {
        if self.switch != Some(true) {
            self.ultracode = Some(true);
        }
    }

    pub(super) fn has_ultracode(&self) -> bool {
        self.ultracode.or(self.switch) == Some(true)
    }

    /// Claude Code gets the switch as a setting, unless the person changed it since the start.
    /// Off is named too, because a login can have it on in its own settings.
    pub(super) fn switch_on(kept: Option<&Self>, started: &Started, args: &mut Vec<String>) {
        let said = kept.and_then(|kept| kept.ultracode).or(started.ultra);
        if let Some(on) = said.filter(|_| started.family.client() == Client::Claude) {
            ultracode(args, on);
        }
    }

    /// Takes what a record says over what was known. What it doesn't say stays. What runs
    /// only because the login has no more is nobody's choice.
    pub(super) fn take_in(&mut self, found: &Running) {
        let take = |found: &Option<String>, own: &mut Option<String>, less: &mut Option<String>| {
            if found.is_some() && *found != *own && *found != *less {
                own.clone_from(found);
                *less = None;
            }
        };
        // A login answers a family's name with its newest release.
        if let (None, Some(name), Some(ran)) = (&self.model, &self.older, &found.model)
            && ran.split('-').any(|word| word == name)
        {
            self.older = Some(ran.clone());
        }
        take(&found.model, &mut self.model, &mut self.older);
        take(&found.effort, &mut self.effort, &mut self.lower);
        if found.ultracode.is_some() && found.ultracode != self.switch {
            (self.ultracode, self.switch) = (found.ultracode, None);
        }
    }

    /// Takes the older settings where these say nothing.
    pub(super) fn or(self, older: Self) -> Self {
        Self {
            model: self.model.or(older.model),
            effort: self.effort.or(older.effort),
            ultracode: self.ultracode.or(older.ultracode),
            ..Self::default()
        }
    }

    /// What a session is that ran with these settings in this client. A model that Vapor
    /// doesn't know counts as the client's first one, so its level still goes along.
    pub(super) fn wish(&self, provider: ProviderKind) -> Option<Started> {
        let first = || {
            let first = strength::models(model_cache::client(provider)).first()?;
            Some(first.name().to_owned())
        };
        let known = self.effort.is_some() || self.model.is_some() || self.ultracode.is_some();
        self.started(provider).or_else(|| {
            let model = first().filter(|_| known);
            Self {
                model,
                ..self.clone()
            }
            .started(provider)
        })
    }

    /// Notes what this client gets for a session that comes from another one. It's nobody's
    /// choice in here, so the client's record doesn't make it one. What the person picked in
    /// here before stays, as far as the login has it.
    pub(super) fn stand_for(
        &mut self,
        given: Self,
        kind: ProviderKind,
        login: &AccountId,
        lists: &Lists,
    ) {
        self.switch = given.ultracode.filter(|_| self.ultracode.is_none());
        let mut runs = self.clone().or(given);
        runs.fit(kind, login, lists);
        let less = |runs: Option<&str>, own: &Option<String>| {
            runs.filter(|runs| own.as_deref() != Some(*runs))
                .map(str::to_owned)
        };
        self.older = less(runs.model(), &self.model);
        self.lower = less(runs.effort(), &self.effort);
    }

    /// The model and effort that a lease has to have room for, when the client is
    /// `provider` and its model is of a family that Vapor knows.
    pub(super) fn started(&self, provider: ProviderKind) -> Option<Started> {
        let model = self.model.as_deref()?;
        let client = model_cache::client(provider);
        let family = Family::ALL.into_iter().find(|family| {
            family.client() == client
                && model
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case(family.name()))
        })?;
        let effort = Effort::ALL
            .into_iter()
            .find(|effort| Some(effort.name()) == self.effort.as_deref());
        let ultra = match provider {
            ProviderKind::Claude => self.ultracode,
            // Codex has the switch among its levels.
            ProviderKind::Codex => effort.map(|level| level == Effort::Ultra),
            ProviderKind::Antigravity => None,
        };
        Some(Started {
            ultra,
            ..Started::new(family, effort)
        })
    }

    /// An exact release from the conversation takes precedence over a newer release
    /// that would lower the effort.
    pub(super) fn fits(&self, login: &AccountId, lists: &Lists, wanted: &Started) -> bool {
        self.model.as_deref().is_some_and(|model| {
            vapor_core::choice::release(model).is_some()
                && !lists.lacks(login, model)
                && wanted.word().is_none_or(|level| {
                    lists
                        .offer(login, wanted.family)
                        .is_some_and(|o| o.efforts.contains(&level))
                })
        })
    }

    /// Remember a shortfall even before the first reply, which will name only what ran.
    pub(super) fn first_fallback(
        wanted: &Started,
        login: &AccountRecord,
        lists: &Lists,
    ) -> Option<Self> {
        // Antigravity encodes effort in the model ID and has no record to follow.
        if login.provider == ProviderKind::Antigravity {
            return None;
        }
        let mut first = Self {
            model: Some(lists.newest(wanted.family)?.release.clone()),
            effort: wanted.word().map(|level| level.name().to_owned()),
            ..Self::default()
        };
        first.fit(login.provider, &login.id, lists);
        (first.older.is_some() || first.lower.is_some()).then_some(first)
    }

    pub(super) fn fallback(&self) -> Option<String> {
        match (self.older.as_deref(), self.lower.as_deref()) {
            (Some(model), Some(level)) => Some(format!("{model} at {level} effort")),
            (Some(model), None) => Some(model.to_owned()),
            (None, Some(level)) => Some(format!("{level} effort")),
            (None, None) => None,
        }
    }

    /// Looks up what this login has in place of a release or a level that it lacks.
    pub(super) fn fit(&mut self, kind: ProviderKind, login: &AccountId, lists: &Lists) {
        (self.older, self.lower) = (None, None);
        let Some(own) = self.started(kind) else {
            return;
        };
        let Some(offer) = lists.offer(login, own.family) else {
            return;
        };
        let has = Self::of(kind, &offer.args(&own));
        if let Some(model) = &self.model
            && lists.lacks(login, model)
        {
            self.older = has.model;
        }
        if own.word().is_some() && has.effort != self.effort {
            self.lower = Some(has.effort.unwrap_or_else(|| AUTO.into()));
        }
    }

    /// Leaves out what the person's own options already set.
    pub(super) fn unless_set_by(mut self, kind: ProviderKind, args: &[String]) -> Self {
        for (_, _, is_model) in settings(kind, args) {
            match is_model {
                true => (self.model, self.older) = (None, None),
                false => (self.effort, self.lower, self.ultracode) = (None, None, None),
            }
        }
        if Self::of(kind, args).ultracode.is_some() {
            (self.ultracode, self.switch) = (None, None);
        }
        self
    }

    /// Puts these settings in `args`, in place of any that are there.
    pub(super) fn apply(&self, kind: ProviderKind, args: &mut Vec<String>) {
        // A word from the record goes on a command line only if the client has that level.
        let effort = self.effort().filter(|word| match kind {
            ProviderKind::Claude => {
                [AUTO, "low", "medium", "high", "xhigh", "max", "ultracode"].contains(word)
            }
            _ => *word == AUTO || Effort::ALL.iter().any(|level| level.name() == *word),
        });
        for (start, words, is_model) in settings(kind, args).into_iter().rev() {
            let kept = if is_model {
                self.model().is_some()
            } else {
                effort.is_some()
            };
            if kept {
                args.drain(start..start + words);
            }
        }
        let mut new = Vec::new();
        if let Some(model) = self.model() {
            new.extend(["--model".to_owned(), model.to_owned()]);
        }
        if let Some(effort) = effort.filter(|word| *word != AUTO) {
            match kind {
                ProviderKind::Codex => new.extend([
                    "-c".to_owned(),
                    format!("model_reasoning_effort=\"{effort}\""),
                ]),
                _ => new.extend(["--effort".to_owned(), effort.to_owned()]),
            }
        }
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(end..end, new);
        let switch = self.ultracode.or(self.switch);
        if let Some(on) = switch.filter(|_| kind == ProviderKind::Claude) {
            ultracode(args, on);
        }
    }
}

/// Whether Claude's screen says that ultracode is on: the word stands alone in the rule
/// directly above its prompt. Its absence proves nothing, since a narrow pane, a menu, or
/// the session's name hides it, and a record can lack every row about it.
pub(super) fn border_says_ultracode(lines: &[String]) -> bool {
    let Some(prompt) = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with('\u{276f}'))
    else {
        return false;
    };
    lines[..prompt].last().is_some_and(|rule| {
        rule.starts_with('\u{2500}') && rule.trim_matches(['\u{2500}', ' ']) == "ultracode"
    })
}

/// Turns ultracode on or off by a setting, which stands beside the effort level.
fn ultracode(args: &mut Vec<String>, on: bool) {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let Some(at) = args[..end].iter().rposition(|a| a == "--settings") else {
        let new = ["--settings".to_owned(), format!(r#"{{"ultracode":{on}}}"#)];
        args.splice(end..end, new);
        return;
    };
    let own = args.get(at + 1).and_then(|raw| {
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok()
    });
    match own {
        Some(mut settings) => {
            settings.insert("ultracode".into(), on.into());
            args[at + 1] = serde_json::Value::Object(settings).to_string();
        }
        None if !on => {}
        // The person's settings are a file, and Claude reads one `--settings` alone.
        None => {
            for (start, words, is_model) in settings(ProviderKind::Claude, args).into_iter().rev() {
                if !is_model {
                    args.drain(start..start + words);
                }
            }
            let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
            args.splice(end..end, ["--effort".to_owned(), "ultracode".to_owned()]);
        }
    }
}

pub(super) fn choice_args(kind: ProviderKind, args: &[String]) -> Vec<String> {
    settings(kind, args)
        .into_iter()
        .flat_map(|(start, words, _)| &args[start..start + words])
        .cloned()
        .collect()
}

/// Leave a single flag for each choice, even when the record names only one of them.
pub(super) fn omit_set_choices(kind: ProviderKind, defaults: &mut Vec<String>, args: &[String]) {
    let set = settings(kind, args);
    for (start, words, model) in settings(kind, defaults).into_iter().rev() {
        if set.iter().any(|&(_, _, other)| model == other) {
            defaults.drain(start..start + words);
        }
    }
}

/// Where `args` set the model or the effort: the first word, how many words, and whether
/// it is the model.
fn settings(kind: ProviderKind, args: &[String]) -> Vec<(usize, usize, bool)> {
    let mut found = Vec::new();
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    for (i, arg) in args[..end].iter().enumerate() {
        let (name, joined) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let words = if joined.is_some() { 1 } else { 2 };
        let value = joined.or_else(|| args.get(i + 1).map(String::as_str));
        let is_model = match (kind, name) {
            (_, "--model") | (ProviderKind::Codex, "-m") => true,
            (ProviderKind::Claude | ProviderKind::Antigravity, "--effort") => false,
            (ProviderKind::Codex, "-c" | "--config")
                if value.is_some_and(|v| v.starts_with("model_reasoning_effort=")) =>
            {
                false
            }
            _ => continue,
        };
        found.push((i, words.min(end - i), is_model));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(model: &str, effort: &str) -> Kept {
        Kept {
            model: Some(model.into()),
            effort: Some(effort.into()),
            ..Kept::default()
        }
    }

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    // Recorded from Claude Code 2.1.357 at 60 columns, with ultracode on.
    const BORDER: &str = "──────────────────────────────────────────────── ultracode ─";
    const RULE: &str = "────────────────────────────────────────────────────────────";

    fn screen(rule: &str) -> Vec<String> {
        let prompt = "❯ Try \"refactor lib.rs\"";
        [rule, prompt, RULE, "  ◈ max · ultracode · /effort"]
            .map(str::to_owned)
            .to_vec()
    }

    #[test]
    fn a_start_with_ultra_keeps_it_until_the_person_turns_it_off() {
        let mut opus = Started::new(Family::Opus, Some(Effort::Max));
        opus.ultra = Some(true);
        let args = |kept: Option<bool>, start: &Started, line: &str| {
            let kept = kept.map(|on| Kept {
                ultracode: Some(on),
                ..Kept::default()
            });
            let mut args = words(line);
            Kept::switch_on(kept.as_ref(), start, &mut args);
            args.join(" ")
        };
        assert_eq!(
            args(None, &opus, "--effort max"),
            r#"--effort max --settings {"ultracode":true}"#
        );
        // Claude Code reads one of them, so the person's own settings take it in.
        assert_eq!(
            args(None, &opus, r#"--settings {"theme":"dark"} -- hi"#),
            r#"--settings {"theme":"dark","ultracode":true} -- hi"#
        );
        assert_eq!(
            args(Some(false), &opus, "--effort max"),
            r#"--effort max --settings {"ultracode":false}"#
        );
        opus.ultra = None;
        assert_eq!(args(None, &opus, "--effort max"), "--effort max");
        // Codex has a level for it, which stands among the model's own arguments.
        let mut astra = Started::new(Family::Astra, Some(Effort::Max));
        astra.ultra = Some(true);
        assert_eq!(args(None, &astra, "-c x"), "-c x");
    }

    fn says(ultracode: Option<bool>) -> Running {
        Running {
            ultracode,
            ..Running::default()
        }
    }

    #[test]
    fn what_the_record_says_about_ultracode_wins() {
        let mut kept = Kept::of(ProviderKind::Claude, &words("--effort ultracode"));
        assert!(kept.has_ultracode());
        kept.take_in(&says(Some(false)));
        assert!(!kept.has_ultracode());
    }

    #[test]
    fn a_silent_record_keeps_what_the_client_was_started_with_through_several_moves() {
        let mut kept = Kept::of(
            ProviderKind::Claude,
            &words("--effort max --settings {\"ultracode\":true}"),
        );
        for _ in 0..3 {
            kept.fill(&says(Some(false)));
            kept.take_in(&says(None));
            let mut args = Vec::new();
            kept.apply(ProviderKind::Claude, &mut args);
            assert_eq!(args, words("--effort max --settings {\"ultracode\":true}"));
            kept = Kept::of(ProviderKind::Claude, &args);
        }
    }

    // [prompt.newest]
    #[test]
    fn a_login_that_has_less_changes_nothing_for_the_next_one() {
        let answer = |release: &str, efforts: &[&str]| {
            serde_json::json!({
                "folder": "", "program": "", "asked": 1, "read": 1, "offers": [
                    {"login": "", "family": "opus", "release": release, "efforts": efforts}
                ]
            })
        };
        let lists: Lists = serde_json::from_value(serde_json::json!({
            "claude:less": answer("claude-opus-5-5", &["low", "high"]),
            "claude:fixed": answer("claude-opus-5-6", &[]),
            "claude:all": answer("claude-opus-5-6", &["low", "high", "max"]),
        }))
        .unwrap();
        let launch = |kept: &mut Kept, login: &str| {
            let mut args = Vec::new();
            kept.fit(ProviderKind::Claude, &AccountId(login.into()), &lists);
            kept.apply(ProviderKind::Claude, &mut args);
            args.join(" ")
        };
        let says = |model: &str, effort: &str| Running {
            model: Some(model.into()),
            effort: Some(effort.into()),
            ..Running::default()
        };
        let (all, less) = (
            "--model claude-opus-5-6 --effort max",
            "--model claude-opus-5-5 --effort high",
        );
        let mut own = kept("claude-opus-5-6", "max");
        assert_eq!(launch(&mut own, "claude:fixed"), "--model claude-opus-5-6");
        assert_eq!(launch(&mut own, "claude:all"), all);
        for _ in 0..2 {
            assert_eq!(launch(&mut own, "claude:less"), less);
            own.take_in(&says("claude-opus-5-5", "high"));
            assert_eq!(launch(&mut own, "claude:all"), all);
        }
        // The same words are a choice when the person comes back to them.
        launch(&mut own, "claude:less");
        own.take_in(&says("claude-fable-5-5", "low"));
        own.take_in(&says("claude-opus-5-5", "high"));
        assert_eq!(launch(&mut own, "claude:all"), less);
        // Claude chooses the level after `/effort auto`, on every login.
        let mut auto = kept("claude-opus-5-6", AUTO);
        assert_eq!(launch(&mut auto, "claude:less"), "--model claude-opus-5-5");
    }

    #[test]
    fn the_rule_above_the_prompt_says_that_ultracode_is_on() {
        assert!(border_says_ultracode(&screen(BORDER)));
        // A narrow pane or a menu hides the word, and words elsewhere are no rule.
        assert!(!border_says_ultracode(&screen(RULE)));
        assert!(!border_says_ultracode(&screen(
            "I turned ultracode on for you"
        )));
        assert!(!border_says_ultracode(&[BORDER.to_owned()]));
    }

    /// The name of a session stands in the same place.
    #[test]
    fn a_name_with_the_word_does_not_turn_ultracode_on() {
        let named = BORDER.replace("ultracode", "nightly ultracode run");
        assert!(!border_says_ultracode(&screen(&named)));
    }

    #[test]
    fn what_the_client_ran_with_replaces_what_it_was_started_with() {
        let mut args = words("--model opus --verbose --effort=low -- --model x");
        kept("claude-fable-5-5", "ultracode").apply(ProviderKind::Claude, &mut args);
        assert_eq!(
            args,
            words("--verbose --model claude-fable-5-5 --effort ultracode -- --model x")
        );
        let mut both = kept("claude-opus-5-6", "max");
        both.ultracode = Some(true);
        let mut args = words("--verbose");
        both.apply(ProviderKind::Claude, &mut args);
        assert_eq!(
            args,
            words("--verbose --model claude-opus-5-6 --effort max --settings {\"ultracode\":true}")
        );
        let mut args = words("--settings {\"a\":1}");
        both.apply(ProviderKind::Claude, &mut args);
        assert_eq!(args[1], "{\"a\":1,\"ultracode\":true}");
        let mut args = words("--settings mine.json");
        both.apply(ProviderKind::Claude, &mut args);
        assert_eq!(
            args,
            words("--settings mine.json --model claude-opus-5-6 --effort ultracode")
        );

        let used = words("--model claude-fable-5-5 --effort=high");
        assert_eq!(
            Kept::of(ProviderKind::Claude, &used),
            kept("claude-fable-5-5", "high")
        );
        let used = words("--model gpt-6-sol -c model_reasoning_effort=\"low\"");
        assert_eq!(
            Kept::of(ProviderKind::Codex, &used),
            kept("gpt-6-sol", "low")
        );
        // After `/effort auto` no level is named, and a word that no client has is dropped.
        let mut args = words("--model opus --effort high");
        kept("claude-opus-5-6", "auto").apply(ProviderKind::Claude, &mut args);
        assert_eq!(args, words("--model claude-opus-5-6"));
        let mut args = words("--effort high");
        kept("claude-opus-5-6", "enormous").apply(ProviderKind::Claude, &mut args);
        assert_eq!(args, words("--effort high --model claude-opus-5-6"));
        let said = |text: &str| {
            effort_auto(&format!(
                "{{\"type\":\"user\",\"message\":{{\"content\":\"<local-command-stdout>{text}\"}}}}"
            ))
        };
        assert_eq!(said("Effort level set to auto"), Some(true));
        assert_eq!(
            said("Set effort level to high (this session only)"),
            Some(false)
        );
        assert_eq!(said("Effort level: auto (currently high)"), None);
        let mut args = words("-m old -c model_reasoning_effort=low -c other=1");
        kept("gpt-6-sol", "high").apply(ProviderKind::Codex, &mut args);
        assert_eq!(
            args,
            words("-c other=1 --model gpt-6-sol -c model_reasoning_effort=\"high\"")
        );
        assert_eq!(
            kept("claude-fable-5-5", "high")
                .unless_set_by(ProviderKind::Claude, &words("--model opus")),
            Kept {
                effort: Some("high".into()),
                ..Kept::default()
            }
        );
        assert_eq!(
            kept("claude-fable-5-5", "max").started(ProviderKind::Claude),
            Some(Started::new(Family::Fable, Some(Effort::Max)))
        );
    }
}
