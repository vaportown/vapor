// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A session keeps its model, effort, and ultracode through every move and restore, also
//! when the person changed them inside the client. The client's own record says what they
//! are, and each later launch of that client gets them as options.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};
use vapor_proto::dispatch::Started;
use vapor_proto::home::{Effort, Family};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::claude_running::Running;
use vapor_providers::{codex_running, manager_turn, model_cache};

/// How much of a record one look reads while the client runs. A record can be hundreds
/// of megabytes, and the terminal must not wait for it.
pub(super) const STEP: u64 = 4 << 20;
/// How long between two looks.
const PAUSE: Duration = Duration::from_millis(500);

/// What a client last ran with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Kept {
    model: Option<String>,
    effort: Option<String>,
    ultracode: Option<bool>,
}

/// Reads one conversation's record as the client adds to it.
pub(super) struct Follower {
    login: AccountId,
    id: String,
    at: u64,
    found: Running,
    looked: Instant,
}

impl Follower {
    pub(super) fn new(login: &AccountId, id: &str) -> Self {
        Self {
            login: login.clone(),
            id: id.to_owned(),
            at: 0,
            found: Running::default(),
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
    ) -> Option<&Running> {
        self.looked = Instant::now();
        let note: fn(&mut Running, &str) = match login.provider {
            ProviderKind::Claude => Running::note,
            ProviderKind::Codex => codex_running::note,
            // Antigravity names its level in the model, and its record names neither.
            ProviderKind::Antigravity => return None,
        };
        let path = manager_turn::transcript(login, home, cwd, &self.id)?;
        let mut file = vapor_os::private_file::open_regular(&path).ok()?;
        if file.metadata().ok()?.len() < self.at {
            self.at = 0;
        }
        file.seek(SeekFrom::Start(self.at)).ok()?;
        let mut input = BufReader::with_capacity(1 << 16, file);
        let mut line = Vec::new();
        let end = self.at.saturating_add(budget);
        while self.at < end {
            line.clear();
            let read = input.read_until(b'\n', &mut line).ok()?;
            // The client is still writing its last line.
            if line.last() != Some(&b'\n') {
                return Some(&self.found);
            }
            self.at += read as u64;
            if let Ok(text) = std::str::from_utf8(&line) {
                note(&mut self.found, text);
            }
        }
        None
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
        kept
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    pub(crate) fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    /// Takes what is newer over what was known. What it doesn't say stays.
    pub(super) fn over(&mut self, newer: &Self) {
        self.model = newer.model.clone().or(self.model.take());
        self.effort = newer.effort.clone().or(self.effort.take());
    }

    /// Takes what a record says over what was known. What it doesn't say stays.
    pub(super) fn take_in(&mut self, found: &Running) {
        self.model = found.model.clone().or(self.model.take());
        self.effort = found.effort.clone().or(self.effort.take());
        self.ultracode = found.ultracode.or(self.ultracode);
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
        Some(Started { family, effort })
    }

    /// Leaves out what the person's own options already set.
    pub(super) fn unless_set_by(mut self, kind: ProviderKind, args: &[String]) -> Self {
        for (_, _, is_model) in settings(kind, args) {
            match is_model {
                true => self.model = None,
                false => (self.effort, self.ultracode) = (None, None),
            }
        }
        self
    }

    /// Puts these settings in `args`, in place of any that are there.
    pub(super) fn apply(&self, kind: ProviderKind, args: &mut Vec<String>) {
        for (start, words, is_model) in settings(kind, args).into_iter().rev() {
            let kept = if is_model { &self.model } else { &self.effort };
            if kept.is_some() {
                args.drain(start..start + words);
            }
        }
        let mut new = Vec::new();
        if let Some(model) = &self.model {
            new.extend(["--model".to_owned(), model.clone()]);
        }
        if let Some(effort) = &self.effort {
            match kind {
                ProviderKind::Codex => new.extend([
                    "-c".to_owned(),
                    format!("model_reasoning_effort=\"{effort}\""),
                ]),
                _ => new.extend(["--effort".to_owned(), effort.clone()]),
            }
        }
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        args.splice(end..end, new);
        if kind == ProviderKind::Claude && self.ultracode == Some(true) {
            ultracode(args);
        }
    }
}

/// Turns ultracode on by a setting, which stands beside the effort level.
fn ultracode(args: &mut Vec<String>) {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let Some(at) = args[..end].iter().rposition(|a| a == "--settings") else {
        let new = ["--settings".to_owned(), r#"{"ultracode":true}"#.to_owned()];
        args.splice(end..end, new);
        return;
    };
    let own = args.get(at + 1).and_then(|raw| {
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok()
    });
    match own {
        Some(mut settings) => {
            settings.insert("ultracode".into(), true.into());
            args[at + 1] = serde_json::Value::Object(settings).to_string();
        }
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
            ultracode: None,
        }
    }

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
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
                model: None,
                effort: Some("high".into()),
                ultracode: None
            }
        );
        assert_eq!(
            kept("claude-fable-5-5", "max").started(ProviderKind::Claude),
            Some(Started {
                family: Family::Fable,
                effort: Some(Effort::Max)
            })
        );
    }
}
