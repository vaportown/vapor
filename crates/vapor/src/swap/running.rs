// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A session keeps its model, effort, and ultracode through every move and restore, also
//! when the person changed them inside the client. The client's own record says what they
//! are, and each later launch of that client gets them as options.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_core::{choice, strength};
use vapor_proto::dispatch::Started;
use vapor_proto::home::Effort;
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::claude_running::{Aside, Running};
use vapor_providers::model_cache::{self, Lists};
use vapor_providers::{agy_running, codex_running, manager_turn};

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
    /// The person wants this very release. Otherwise a newer one takes its place.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    exact: bool,
    /// A rule at launch that only this login could enforce. Retain the
    /// decision across a wrapper upgrade without keeping any rule text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) login_bound: bool,
    effort: Option<String>,
    /// The level from before `ultra` or `persistent`, which Codex writes in the level's place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step: Option<String>,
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
            ProviderKind::Grok => return None,
            ProviderKind::Antigravity => agy_running::note,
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

/// The level with this name.
fn level(word: &str) -> Option<Effort> {
    Effort::ALL.into_iter().find(|level| level.name() == word)
}

/// Antigravity serves each level as a model of its own, such as `gemini-4-neon-high`.
fn without_level(kind: ProviderKind, model: &str) -> (&str, Option<Effort>) {
    let parts = model
        .rsplit_once('-')
        .filter(|_| kind == ProviderKind::Antigravity);
    let parts = parts.and_then(|(model, end)| Some((model, Some(level(end)?))));
    parts.unwrap_or((model, None))
}

/// Codex keeps Ultra, persistent, and the numeric levels in the same setting.
/// Picking any one replaces the others.
fn pick(wish: &mut Started, kind: ProviderKind, level: Effort) {
    match level {
        Effort::Ultra => {
            wish.effort.get_or_insert(Effort::Max);
            (wish.ultra, wish.persistent) = (Some(true), false);
        }
        Effort::Persistent => (wish.ultra, wish.persistent) = (Some(false), true),
        step => {
            (wish.effort, wish.persistent) = (Some(step), false);
            if kind == ProviderKind::Codex {
                wish.ultra = Some(false);
            }
        }
    }
}

impl Kept {
    /// What the person typed for a client of `kind`.
    pub(super) fn typed(kind: ProviderKind, args: &[String]) -> Self {
        let mut kept = Self::of(kind, args);
        kept.exact = kept.model.as_deref().is_some_and(choice::is_exact);
        kept
    }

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
            // Seen in 2.1.357: this is the switch, and the level that goes with it.
            if kept.effort.as_deref() == Some("ultracode") {
                (kept.effort, kept.ultracode) = (Some("xhigh".into()), Some(true));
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

    /// Leave Grok family options out of the command until the selected
    /// login has answered. Raw flags and explicit pins stay exact.
    pub(super) fn follows_catalog(&self, kind: ProviderKind) -> bool {
        kind == ProviderKind::Grok && !self.exact
    }

    pub(super) fn preferred_effort(&self) -> Option<Effort> {
        self.effort
            .as_deref()
            .or(self.lower.as_deref())
            .and_then(level)
    }

    /// Grok has no later model report. Keep the requested release and
    /// effort for comparison, and report what the live check selected.
    pub(super) fn grok_launched(&mut self, actual: &Self) {
        use vapor_core::mission_routing::GrokRelease;

        let wanted = self.model.as_deref().and_then(GrokRelease::parse);
        let ran = actual.model.as_deref().and_then(GrokRelease::parse);
        if wanted.zip(ran).is_some_and(|(want, got)| got < want) {
            self.older.clone_from(&actual.model);
        } else {
            self.model.clone_from(&actual.model);
            self.older = None;
        }
        self.lower = actual
            .effort
            .clone()
            .filter(|word| self.effort.as_ref() != Some(word));
    }

    /// Takes what is newer over what was known. What it doesn't say stays.
    pub(super) fn over(&mut self, newer: &Self) {
        self.model = newer.model().map(str::to_owned).or(self.model.take());
        self.effort = newer.effort().map(str::to_owned).or(self.effort.take());
    }

    /// Fills in from a record what isn't known otherwise. What Vapor gave the client is known.
    pub(super) fn fill(&mut self, found: &Running) {
        if self.older.is_none() && self.model.is_none() {
            self.model.clone_from(&found.model);
            self.exact = found.typed == Some(true);
        }
        if self.lower.is_none() {
            self.effort = self.effort.take().or_else(|| found.effort.clone());
        }
        if self.switch.is_none() {
            self.ultracode = self.ultracode.or(found.ultracode);
        }
    }

    pub(super) fn named(model: &str) -> Self {
        Self {
            model: Some(model.to_owned()),
            ..Self::default()
        }
    }

    /// The level that this client shows while it runs.
    pub(super) fn level(&self, kind: ProviderKind) -> Option<Effort> {
        let end = || without_level(kind, self.model()?).1;
        self.effort().map_or_else(end, level)
    }

    /// The person told Codex to keep its turn open.
    pub(super) fn stays_open(&self) -> bool {
        self.effort.as_deref() == Some(Effort::Persistent.name())
    }

    pub(super) fn has_ultracode(&self) -> bool {
        self.ultracode.or(self.switch) == Some(true)
    }

    /// Takes what a record says over what was known. What it doesn't say stays. What runs
    /// only because the login has no more is nobody's choice.
    pub(super) fn take_in(&mut self, found: &Running) {
        // A login answers a family's name with its newest release.
        if let (None, Some(name), Some(ran)) = (&self.model, &self.older, &found.model)
            && ran.split('-').any(|word| word == name)
        {
            self.older = Some(ran.clone());
        }
        if let Some(model) = &found.model {
            let known = |own: &Option<String>| {
                let own = own.as_deref();
                own.is_some_and(|own| choice::same_release(own, model))
            };
            // Who types an exact release means it, also when it runs already.
            let exact = found.typed == Some(true);
            if exact || !known(&self.model) && !known(&self.older) {
                (self.model, self.older) = (Some(model.clone()), None);
                self.exact = exact;
            }
            self.exact &= found.typed != Some(false);
        }
        if let Some(effort) = &found.effort
            && found.effort != self.effort
            && found.effort != self.lower
        {
            let before = self.effort.replace(effort.clone());
            self.lower = None;
            let is_switch = |word: &String| level(word).is_some_and(|level| !level.is_step());
            let step = self.step.take().or(before.filter(|word| !is_switch(word)));
            self.step = step.filter(|_| is_switch(effort));
        }
        if found.ultracode.is_some() && found.ultracode != self.switch {
            (self.ultracode, self.switch) = (found.ultracode, None);
        }
    }

    /// Whether this names no other model than the exact one that was asked for.
    fn is_still(&self, asked: Option<&str>) -> bool {
        let model = self.model.as_deref();
        model.is_none_or(|model| asked.is_some_and(|asked| choice::same_release(model, asked)))
    }

    /// Takes the older settings where these say nothing.
    pub(super) fn or(self, older: Self) -> Self {
        let still = self.is_still(older.model.as_deref());
        Self {
            exact: self.exact || older.exact && still,
            model: self.model.or(older.model),
            step: self.step.or(older.step.filter(|_| self.effort.is_none())),
            effort: self.effort.or(older.effort),
            ultracode: self.ultracode.or(older.ultracode),
            ..Self::default()
        }
    }

    /// What a session is that ran with these settings in this client. A model that Vapor
    /// doesn't know counts as the client's first one, so its level still goes along.
    pub(super) fn wish(&self, kind: ProviderKind) -> Option<Started> {
        self.started(kind).or_else(|| {
            let known = self.effort.is_some() || self.model.is_some() || self.ultracode.is_some();
            let first = strength::models(model_cache::client(kind)).first();
            let first = Self {
                model: Some(first.filter(|_| known)?.name().to_owned()),
                ..self.clone()
            };
            let own = (self.model.as_deref()).map(|own| without_level(kind, own));
            let wish = first.started(kind)?;
            Some(Started {
                release: own.map(|(model, _)| model.to_owned()),
                // A start puts it back into the name.
                effort: wish.effort.or(own.and_then(|(_, level)| level)),
                ..wish
            })
        })
    }

    /// The same for a session that was started with `start`. What nobody changed is as it was.
    pub(super) fn wish_since(&self, kind: ProviderKind, start: &Started) -> Started {
        let model = self.model.clone();
        let named = Self {
            model: model.or_else(|| Some(start.family.name().to_owned())),
            ..self.clone()
        };
        let Some(mut wish) = named.wish(kind) else {
            return start.clone();
        };
        // Claude Code may record a release without ever writing the level.
        if self.effort.is_none() {
            (wish.effort, wish.persistent) = (start.effort, start.persistent);
        }
        if self.is_still(start.release.as_deref()) {
            wish.release.clone_from(&start.release);
        }
        wish.ultra = wish.ultra.or(start.ultra);
        wish
    }

    /// What this client says for the first time, and `was` didn't know, is nobody's choice. It
    /// runs here in place of what the person chose elsewhere.
    pub(super) fn news_stand_in(&mut self, was: &Self) {
        if was.model().is_none() {
            self.older = self.model.take();
        }
        if was.effort().is_none() {
            self.lower = self.effort.take();
        }
        if was.ultracode.or(was.switch).is_none() {
            self.switch = self.ultracode.take();
        }
    }

    /// What the session's choice is after the person changed something in this client, and
    /// whether that was the model. `was` is what the client ran with until then, and `wish`
    /// is the choice until then.
    pub(super) fn changed(
        &mut self,
        was: &Self,
        kind: ProviderKind,
        mut wish: Started,
    ) -> Option<(Started, bool)> {
        let model = self.model != was.model;
        let effort = self.effort != was.effort;
        let switch = self.ultracode != was.ultracode;
        if effort && let Some(word) = &self.effort {
            match level(word) {
                Some(level) => pick(&mut wish, kind, level),
                None if word == AUTO => (wish.effort, wish.persistent) = (None, false),
                // Nobody else has a level that Vapor doesn't know.
                None => {}
            }
        }
        if switch {
            wish.ultra = self.ultracode;
            // Claude Code thinks this hard when the switch is all that it was told.
            if self.ultracode == Some(true) {
                wish.persistent = false;
                wish.effort.get_or_insert(Effort::Xhigh);
            }
        }
        if model {
            let own = self.wish(kind)?;
            (wish.family, wish.release) = (own.family, own.release);
            let runs = self.effort().map(str::to_owned);
            self.set(&wish);
            // The level that a login lowered comes back on the next one.
            self.lower = runs.filter(|runs| self.effort.as_ref() != Some(runs));
        }
        (model || effort || switch).then_some((wish, model))
    }

    /// Takes the level and Ultra of a choice, in the words of the client that has its model.
    pub(super) fn set(&mut self, wish: &Started) {
        let word = wish.word();
        self.effort = Some(word.map_or(AUTO, Effort::name).to_owned());
        let before = wish.effort.filter(|_| word != wish.effort);
        self.step = before.map(|level| level.name().to_owned());
        (self.ultracode, self.lower, self.switch) = (wish.ultra, None, None);
    }

    /// Whoever takes an older release from a list that has a newer one wants that very one.
    pub(super) fn chose_from(&mut self, was: &Self, login: &AccountId, lists: &Lists) {
        let model = self.model.as_deref().filter(|_| self.model != was.model);
        self.exact |= model.is_some_and(|model| lists.newer(login, model));
    }

    /// The first level that a client names is what the login made of the one that it was
    /// given. When that is less, nobody chose it.
    pub(super) fn lowered(&mut self, runs: &Running) {
        let steps = runs.effort.as_deref().zip(self.effort());
        let steps = steps.and_then(|(runs, given)| level(runs).zip(level(given)));
        if steps.is_some_and(|(runs, given)| runs < given) {
            self.lower.clone_from(&runs.effort);
        }
    }

    /// Notes what this login runs in place of the session's own model. It's nobody's choice in
    /// here, so the client's record doesn't make it one. What the person picked in here before
    /// stays, as far as the login has it.
    pub(super) fn stand_for(
        &mut self,
        kind: ProviderKind,
        login: &AccountId,
        runs: &Started,
        lists: &Lists,
    ) {
        let Some(args) = lists.args(login, runs) else {
            return;
        };
        let mut given = Self::of(kind, &args);
        // When nobody chose Ultra it's off, whatever the login has in its own settings.
        given.ultracode = (kind == ProviderKind::Claude).then_some(runs.ultra == Some(true));
        self.switch = given.ultracode.filter(|_| self.ultracode.is_none());
        let own = self.started(kind).map(|own| own.family);
        let mut runs = match own.is_some_and(|own| lists.offer(login, own).is_none()) {
            true => given,
            false => self.clone().or(given),
        };
        runs.fit(kind, login, lists);
        let less = |runs: Option<&str>, own: &Option<String>| {
            runs.filter(|runs| own.as_deref() != Some(*runs))
                .map(str::to_owned)
        };
        self.older = less(runs.model(), &self.model);
        self.lower = less(runs.effort(), &self.effort);
    }

    /// The model and effort that a lease has to have room for, when the client is
    /// `kind` and its model is of a family that Vapor knows.
    pub(super) fn started(&self, kind: ProviderKind) -> Option<Started> {
        let (model, end) = without_level(kind, self.model.as_deref()?);
        let client = model_cache::client(kind);
        let family = choice::family_for(client, model)?;
        let mut started = Started {
            effort: self.step.as_deref().and_then(level),
            ultra: self.ultracode,
            release: self.exact.then(|| model.to_owned()),
            ..Started::new(family, None)
        };
        if let Some(level) = self.effort.as_deref().map_or(end, level) {
            pick(&mut started, kind, level);
        }
        Some(started)
    }

    /// An exact release from the conversation takes precedence over a newer release
    /// that would lower the effort.
    pub(super) fn fits(&self, login: &AccountId, lists: &Lists, wanted: &Started) -> bool {
        self.model.as_deref().is_some_and(|model| {
            vapor_core::choice::release(model).is_some()
                && !lists.lacks(login, model)
                && wanted.word().is_none_or(|level| {
                    lists
                        .for_start(login, wanted)
                        .is_some_and(|o| o.efforts.contains(&level))
                })
        })
    }

    /// Completes these settings with the session's choice, in the words of the client that has
    /// its model. So what a login has less of is known before the client says what it runs.
    pub(super) fn complete(
        &mut self,
        kind: ProviderKind,
        login: &AccountId,
        wish: &Started,
        lists: &Lists,
    ) {
        let newest = lists.newest(wish.family).cloned();
        let newest = newest.or_else(|| lists.offer(login, wish.family));
        let mut all = newest.map_or_else(Self::default, |mut offer| {
            if let Some(exact) = &wish.release {
                offer.release.clone_from(exact);
            }
            Self::of(kind, &offer.args(wish))
        });
        // Antigravity's models name a level also when nobody chose one.
        let level = all.effort.take().filter(|_| self.model.is_none());
        all.set(wish);
        if wish.word().is_none() {
            all.effort = level;
        }
        all.exact = wish.release.is_some();
        *self = std::mem::take(self).or(all);
    }

    pub(super) fn fallback(&self) -> Option<String> {
        match (self.older.as_deref(), self.lower.as_deref()) {
            (Some(model), Some(level)) => Some(format!("{model} at {level} effort")),
            (Some(model), None) => Some(model.to_owned()),
            (None, Some(level)) => Some(format!("{level} effort")),
            (None, None) => None,
        }
    }

    /// Looks up what this login has in place of a release or a level that it lacks. A newer
    /// release takes the place of the one that ran, unless the person wants that very one.
    pub(super) fn fit(&mut self, kind: ProviderKind, login: &AccountId, lists: &Lists) {
        (self.older, self.lower) = (None, None);
        let (Some(mut own), Some(model)) = (self.started(kind), &self.model) else {
            return;
        };
        let (ran, end) = without_level(kind, model);
        // Antigravity also takes a name such as `Gemini 4 Neon`, which stays as it is.
        if kind == ProviderKind::Antigravity && end.is_none() {
            return;
        }
        let newer = !self.exact && lists.newer(login, ran);
        // A family choice may follow the selected Grok login in either direction.
        // The model it ran last is a pin only if the person selected that release.
        if kind != ProviderKind::Grok {
            own.release = (!newer).then(|| ran.to_owned());
        }
        let Some(args) = lists.args(login, &own) else {
            return;
        };
        let has = Self::of(kind, &args);
        if newer {
            self.model = has.model;
        } else if has.model != self.model {
            self.older = has.model;
        }
        let word = own.word().map(Effort::name);
        if word.is_some() && has.effort.as_deref() != word {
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

    /// Puts these settings in `args`, in place of any that are there. One that says the same
    /// already stays as the person typed it.
    pub(super) fn apply(&self, kind: ProviderKind, args: &mut Vec<String>) {
        let there = Self::of(kind, args);
        let model = self.model().filter(|model| there.model() != Some(*model));
        let effort = self.effort().filter(|word| there.effort() != Some(*word));
        // A word from the record goes on a command line only if the client has that level.
        let effort = effort.filter(|word| match kind {
            ProviderKind::Claude => {
                [AUTO, "low", "medium", "high", "xhigh", "max", "ultracode"].contains(word)
            }
            _ => *word == AUTO || Effort::ALL.iter().any(|level| level.name() == *word),
        });
        for (start, words, is_model) in settings(kind, args).into_iter().rev() {
            let replaced = if is_model {
                model.is_some()
            } else {
                effort.is_some()
            };
            if replaced {
                args.drain(start..start + words);
            }
        }
        let mut new = Vec::new();
        if let Some(model) = model {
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
        let there = Self::of(kind, args).ultracode;
        let switch = self
            .ultracode
            .or(self.switch)
            .filter(|_| kind == ProviderKind::Claude);
        if let Some(on) = switch.filter(|on| there != Some(*on)) {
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

/// Turns ultracode on or off by a setting, which stands beside the effort level. Off is named
/// too, because a login can have it on in its own settings.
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
            (_, "--model") | (ProviderKind::Codex | ProviderKind::Grok, "-m") => true,
            (ProviderKind::Claude | ProviderKind::Antigravity, "--effort")
            | (ProviderKind::Grok, "--effort" | "--reasoning-effort") => false,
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
    use vapor_proto::home::Family;

    // [prompt.newest] If access changes after the picker, name what
    // launched, even when the requested effort stays the same.
    #[test]
    fn grok_reports_an_older_live_release_until_the_login_has_the_new_one_again() {
        let release = |id: &str| Kept {
            model: Some(id.to_owned()),
            effort: Some("high".into()),
            ..Kept::default()
        };
        let mut family = release("grok-5-beta");
        family.grok_launched(&release("grok-4.7"));
        assert_eq!(family.model(), Some("grok-4.7"));
        assert_eq!(family.fallback().as_deref(), Some("grok-4.7"));
        family.grok_launched(&release("grok-5-beta"));
        assert_eq!(family.model(), Some("grok-5-beta"));
        assert_eq!(family.fallback(), None);
    }

    // [prompt.newest] The other login's newer release is never proof of access here.
    #[test]
    fn a_grok_family_choice_follows_one_login_at_a_time_and_a_pin_never_moves() {
        let kind = ProviderKind::Grok;
        let answer = |login: &str, release: &str, efforts: &[&str]| {
            serde_json::json!({
                "folder": "", "program": "", "asked": 1, "read": 1, "offers": [
                    {"login": login, "family": "grok", "release": release, "efforts": efforts}
                ]
            })
        };
        let old = AccountId("grok:old".into());
        let new = AccountId("grok:new".into());
        let lists: Lists = serde_json::from_value(serde_json::json!({
            "grok:old": answer(&old.0, "grok-4.7", &["medium"]),
            "grok:new": answer(&new.0, "grok-5-beta", &["low","medium","high","max"]),
        }))
        .unwrap();
        let wish = Started::new(Family::Grok, Some(Effort::High));
        let launch = |kept: &mut Kept, login: &AccountId| {
            kept.complete(kind, login, &wish, &lists);
            kept.fit(kind, login, &lists);
            let mut args = Vec::new();
            kept.apply(kind, &mut args);
            args.join(" ")
        };
        let mut family = Kept::default();
        let four = "--model grok-4.7 --effort medium";
        let five = "--model grok-5-beta --effort high";
        assert_eq!(launch(&mut family, &old), four);
        family.grok_launched(&Kept::of(kind, &words(four)));
        assert_eq!(
            family.fallback().as_deref(),
            Some("grok-4.7 at medium effort")
        );
        assert_eq!(launch(&mut family, &new), five);
        family.grok_launched(&Kept::of(kind, &words(five)));
        assert_eq!(family.fallback(), None);
        assert_eq!(launch(&mut family, &old), four);
        assert_eq!(launch(&mut family, &new), five);
        let mut pinned = Kept::typed(kind, &words(five));
        pinned.fit(kind, &old, &lists);
        assert_eq!(pinned.model(), Some("grok-5-beta"));
        assert!(lists.args(&old, &pinned.started(kind).unwrap()).is_none());
        let mut pinned = Kept::typed(kind, &words("--model grok-4.7 --effort xhigh"));
        let choice = pinned.started(kind).unwrap();
        assert!(pinned.fits(&new, &lists, &choice));
        pinned.fit(kind, &new, &lists);
        assert_eq!(pinned.model(), Some("grok-4.7"));
        assert_eq!(pinned.effort(), Some("xhigh"));
    }

    #[test]
    fn grok_effort_survives_a_move_and_prompt_words_cannot_override_it() {
        let kind = ProviderKind::Grok;
        let args = [
            "-m",
            "grok-5-beta",
            "--reasoning-effort=high",
            "--",
            "--effort",
            "low",
        ]
        .map(str::to_owned);
        let start = Kept::typed(kind, &args);
        assert_eq!(start.effort(), Some("high"));
        assert_eq!(start.model(), Some("grok-5-beta"));
        let mut next = ["--effort", "medium"].map(str::to_owned).to_vec();
        start.apply(kind, &mut next);
        assert_eq!(next, ["--model", "grok-5-beta", "--effort", "high"]);
    }

    fn kept(model: &str, effort: &str) -> Kept {
        Kept {
            model: Some(model.into()),
            effort: Some(effort.into()),
            ..Kept::default()
        }
    }

    #[test]
    fn codex_modes_replace_each_other_even_after_a_restart() {
        let start = |effort| Started::new(Family::Astra, Some(effort));
        let chosen = |before, word| {
            kept("gpt-6.3-astra", word).wish_since(ProviderKind::Codex, &start(before))
        };
        let open = chosen(Effort::Ultra, "persistent");
        assert_eq!(open.word(), Some(Effort::Persistent));
        assert_eq!(open.ultra, Some(false));
        let split = chosen(Effort::Persistent, "ultra");
        assert_eq!(split.word(), Some(Effort::Ultra));
        assert!(!split.persistent);
        // Turning on the equivalent switch in Claude Code counts too.
        let previous = kept("claude-opus-5-6", "max");
        let mut changed = previous.clone();
        changed.ultracode = Some(true);
        let (back, _) = changed
            .changed(&previous, ProviderKind::Claude, open)
            .unwrap();
        assert_eq!(back.word(), Some(Effort::Ultra));
    }

    #[test]
    fn an_unknown_model_in_antigravity_names_its_level_once() {
        let own = kept("gemini-4-hydrogen-high", "high");
        let typed = Kept::named("gemini-4-hydrogen-high");
        for own in [own, typed] {
            let wish = own.wish(ProviderKind::Antigravity).unwrap();
            assert_eq!(wish.release.as_deref(), Some("gemini-4-hydrogen"));
            assert_eq!(wish.effort, Some(Effort::High));
        }
        let opus = Kept::typed(
            ProviderKind::Antigravity,
            &["--model".into(), "claude-opus-5-5-high".into()],
        )
        .wish(ProviderKind::Antigravity)
        .unwrap();
        assert_eq!(opus.family, Family::AntigravityOpus);
        assert_eq!(opus.release.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(opus.effort, Some(Effort::High));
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
        let (lists, login) = (Lists::default(), AccountId("claude:one".into()));
        let mut opus = Started::new(Family::Opus, Some(Effort::Max));
        opus.ultra = Some(true);
        let mut own = Kept::default();
        own.complete(ProviderKind::Claude, &login, &opus, &lists);
        let launch = |kept: &Kept, line: &str| {
            let mut args = words(line);
            kept.apply(ProviderKind::Claude, &mut args);
            args.join(" ")
        };
        assert_eq!(
            launch(&own, "--verbose"),
            r#"--verbose --model opus --effort max --settings {"ultracode":true}"#
        );
        // Claude Code reads one of them, so the person's own settings take it in.
        assert_eq!(
            launch(&own, r#"--settings {"theme":"dark"} -- hi"#),
            r#"--settings {"theme":"dark","ultracode":true} --model opus --effort max -- hi"#
        );
        own.take_in(&says(Some(false)));
        own.complete(ProviderKind::Claude, &login, &opus, &lists);
        assert_eq!(
            launch(&own, "--effort low"),
            r#"--model opus --effort max --settings {"ultracode":false}"#
        );
        // Nobody chose it, so the login's own settings decide.
        opus.ultra = None;
        let mut own = Kept::default();
        own.complete(ProviderKind::Claude, &login, &opus, &lists);
        assert_eq!(launch(&own, "-v"), "-v --model opus --effort max");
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
        // The same words are a choice when the person comes back to them. A name means the
        // newest release, and only an ID that somebody typed means that very one.
        for (typed, expected) in [
            (Some(false), "--model claude-opus-5-6 --effort high"),
            (Some(true), less),
        ] {
            launch(&mut own, "claude:less");
            own.take_in(&says("claude-fable-5-5", "low"));
            own.take_in(&Running {
                typed,
                ..says("claude-opus-5-5", "high")
            });
            assert_eq!(launch(&mut own, "claude:all"), expected);
        }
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
